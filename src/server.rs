//! HTTP server: receives Game State Integration POSTs and serves the overlays
//! (OBS browser sources) and a control page for the operator.

mod console;
mod corrections;
mod scenes;
use crate::dota::broadcast::{Lang, Show, Style, Talent};
use corrections::Corrections;
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::OnceLock;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{Form, Query, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Json, Redirect, Response};
use axum::routing::{get, post};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures::stream::{self, Stream, StreamExt};
use maud::{Markup, html};
use serde::Deserialize;
use serde_json::Value;
use subtle::ConstantTimeEq;
use tokio::sync::{RwLock, broadcast};
use tokio_stream::wrappers::BroadcastStream;

use crate::dota::gsi;
use crate::dota::overlay::{self, MatchInfo, TeamInfo, View};
use crate::dota::players::{self, HeroStats, OpenDota};
use crate::record::Recorder;

const SAMPLE_DRAFT: &str = include_str!("../data/dota/sample_draft.json");
/// OpenDota stats of the sample's players for its drafted heroes (2026-10-30).
const SAMPLE_PLAYER_HEROES: &str = include_str!("../data/dota/sample_player_heroes.json");

/// A failed lookup is retried after this long.
const RETRY_AFTER: Duration = Duration::from_secs(60);
/// Histories kept in memory; far more than the players of one event.
const MAX_PLAYERS: usize = 500;
/// Lookups running or queued: the players of two matches.
const MAX_PENDING: usize = 20;

enum Lookup {
    Pending,
    Found(Arc<HeroStats>),
    Failed { retry_at: Instant, delay: Duration },
}

type Stats = HashMap<u64, Lookup>;

fn found(stats: &Stats) -> impl Fn(u64) -> Option<Arc<HeroStats>> + '_ {
    |id| match stats.get(&id) {
        Some(Lookup::Found(s)) => Some(s.clone()),
        _ => None,
    }
}

fn sample_stats() -> Stats {
    let all: HashMap<String, Value> =
        serde_json::from_str(SAMPLE_PLAYER_HEROES).expect("sample stats are valid JSON");
    all.into_iter()
        .map(|(id, rows)| {
            let s = players::parse_hero_stats(&rows.to_string()).expect("sample stats parse");
            (id.parse().expect("account id"), Lookup::Found(Arc::new(s)))
        })
        .collect()
}

pub struct App {
    /// Required in `auth.token` of every GSI POST when set.
    token: Option<String>,
    live: RwLock<Live>,
    changed: broadcast::Sender<()>,
    recorder: Option<Recorder>,
    /// `None` = player lookups are off.
    opendota: Option<OpenDota>,
    /// Hero history per account id, kept for the life of the server.
    stats: Mutex<Stats>,
}

// Three missed 10-second GSI heartbeats.
const STALE: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Live {
    show: Show,
    corrections: Corrections,
    cached_frame: OnceLock<(Option<gsi::Draft>, MatchInfo)>,
    payload: Option<Value>,
    received: Option<Instant>,
    packets: u64,
    rejected: u64,
    /// Team names typed on /control; `None` = take them from the match data.
    radiant_name: Option<String>,
    dire_name: Option<String>,
}

impl Live {
    fn stale(&self) -> bool {
        self.received.is_some_and(|at| at.elapsed() >= STALE)
    }

    fn frame(&self, stats: &Stats) -> (Option<gsi::Draft>, MatchInfo) {
        let league = self.payload.as_ref().and_then(gsi::parse_league);
        let mut draft = self.payload.as_ref().and_then(gsi::parse_draft);
        self.corrections.apply(&mut draft);
        let roster = self
            .payload
            .as_ref()
            .and_then(players::parse_roster)
            .unwrap_or_default();
        let picked_by = |side: gsi::Side| {
            let Some(d) = &draft else { return Vec::new() };
            let (team, picks, overrides) = match side {
                gsi::Side::Radiant => (&roster.radiant, &d.radiant, &self.corrections.radiant),
                gsi::Side::Dire => (&roster.dire, &d.dire, &self.corrections.dire),
            };
            overrides.assign(team, picks, |players, draft| {
                players::picked_by(players, draft, &found(stats))
            })
        };
        let series = &self.show.series;
        let team = |players: Vec<Talent>,
                    score: Option<u8>,
                    manual: &Option<String>,
                    side: Option<&gsi::LeagueTeam>,
                    fallback: &str,
                    picked_by: Vec<Option<players::PickedBy>>| {
            let name = manual
                .clone()
                .or_else(|| side.map(|t| t.name.clone()).filter(|n| !n.is_empty()))
                .unwrap_or_else(|| fallback.to_string());
            TeamInfo {
                players,
                name,
                // A tag only makes sense with the league's own name.
                tag: match (manual, side) {
                    (None, Some(t)) => t.tag.clone(),
                    _ => String::new(),
                },
                wins: score
                    .map(i64::from)
                    .unwrap_or_else(|| side.map_or(0, |t| t.series_wins)),
                picked_by,
            }
        };
        let winner = match self
            .payload
            .as_ref()
            .and_then(|p| p.pointer("/map/win_team"))
            .and_then(Value::as_str)
        {
            Some("radiant") => Some(gsi::Side::Radiant),
            Some("dire") => Some(gsi::Side::Dire),
            _ => None,
        };
        let info = MatchInfo {
            winner,
            radiant: team(
                Talent::lineup(&series.radiant_players, &roster.radiant, found(stats)),
                series.radiant,
                &self.radiant_name,
                league.as_ref().map(|l| &l.radiant),
                "Radiant",
                picked_by(gsi::Side::Radiant),
            ),
            dire: team(
                Talent::lineup(&series.dire_players, &roster.dire, found(stats)),
                series.dire,
                &self.dire_name,
                league.as_ref().map(|l| &l.dire),
                "Dire",
                picked_by(gsi::Side::Dire),
            ),
            event: if !series.event.trim().is_empty() {
                Some(series.event.clone())
            } else {
                league
                    .as_ref()
                    .map(|l| l.name.clone())
                    .filter(|n| !n.is_empty())
            },
            wins_needed: series
                .best_of
                .map(|n| i64::from(n / 2 + 1))
                .or_else(|| league.as_ref().and_then(gsi::League::wins_needed)),
        };
        (draft, info)
    }
}

impl App {
    pub async fn set_style(&self, style: Style) {
        self.live.write().await.show.style = style;
        let _ = self.changed.send(());
    }
    pub fn new(
        token: Option<String>,
        recorder: Option<Recorder>,
        opendota: Option<OpenDota>,
    ) -> Arc<Self> {
        Arc::new(App {
            token,
            recorder,
            opendota,
            stats: Mutex::new(HashMap::new()),
            live: RwLock::new(Live::default()),
            changed: broadcast::channel(16).0,
        })
    }

    /// Starts a background lookup for every player in `payload` we know
    /// nothing about yet (or whose last lookup failed a while ago). Each
    /// result re-renders the overlays.
    fn look_up_players(self: &Arc<Self>, payload: &Value) {
        let Some(od) = &self.opendota else { return };
        let Some(roster) = players::parse_roster(payload) else {
            return;
        };
        let due = claim_lookups(&mut self.stats.lock().expect("stats lock"), &roster);
        for (p, delay) in due {
            let (app, od, id, name) = (self.clone(), od.clone(), p.account_id, p.name.clone());
            tokio::spawn(async move {
                let result = match od.hero_stats(id).await {
                    Ok(s) => {
                        tracing::info!("{name}: {} heroes in public history", s.len());
                        Lookup::Found(Arc::new(s))
                    }
                    Err(e) => {
                        tracing::warn!("looking up {name} ({id}) on OpenDota: {e:#}");
                        Lookup::Failed {
                            retry_at: Instant::now() + delay,
                            delay,
                        }
                    }
                };
                let mut live = app.live.write().await;
                app.stats.lock().expect("stats lock").insert(id, result);
                live.cached_frame.take();
                let _ = app.changed.send(());
            });
        }
    }
}

/// Marks the players in `roster` that need a lookup now as pending, and returns
/// each with the delay before a retry should it fail. Players left out because
/// too many lookups are pending get their turn on a later packet.
fn claim_lookups<'a>(
    stats: &mut Stats,
    roster: &'a players::Roster,
) -> Vec<(&'a players::Player, Duration)> {
    let mut pending = stats
        .values()
        .filter(|l| matches!(l, Lookup::Pending))
        .count();
    let mut due = Vec::new();
    for p in roster.all().filter(|p| p.account_id != 0) {
        if pending >= MAX_PENDING {
            break;
        }
        let delay = match stats.get(&p.account_id) {
            None => RETRY_AFTER,
            Some(Lookup::Failed { retry_at, delay }) if Instant::now() >= *retry_at => {
                (*delay * 2).min(Duration::from_secs(900))
            }
            _ => continue,
        };
        if stats.len() >= MAX_PLAYERS && !stats.contains_key(&p.account_id) {
            // Forget finished lookups of players who are not in this match.
            stats.retain(|id, l| {
                matches!(l, Lookup::Pending) || roster.all().any(|p| p.account_id == *id)
            });
        }
        stats.insert(p.account_id, Lookup::Pending);
        pending += 1;
        due.push((p, delay));
    }
    due
}

/// Browser Basic auth is independent of the GSI token. OBS URLs remain public.
pub fn operator_auth(
    ip: std::net::IpAddr,
    token: Option<&str>,
    password: Option<&str>,
) -> anyhow::Result<Option<String>> {
    anyhow::ensure!(
        token.is_none_or(|t| !t.trim().is_empty()),
        "empty GSI token"
    );
    anyhow::ensure!(
        password.is_none_or(|p| !p.trim().is_empty() && Some(p) != token),
        "choose a separate, nonempty control password"
    );
    anyhow::ensure!(
        ip.is_loopback() || (token.is_some() && password.is_some()),
        "LAN binds require SERVUJATKOT_CONTROL_PASSWORD and a separate GSI token (--token or SERVUJATKOT_TOKEN)"
    );
    Ok(password.map(|p| format!("Basic {}", STANDARD.encode(format!("operator:{p}")))))
}

async fn operator(
    State(auth): State<Option<String>>,
    req: axum::extract::Request,
    next: Next,
) -> Response {
    let headers = req.headers();
    if let Some(expected) = auth {
        let presented = headers
            .get(header::AUTHORIZATION)
            .map(|h| h.as_bytes())
            .unwrap_or_default();
        if !bool::from(expected.as_bytes().ct_eq(presented)) {
            return (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, r#"Basic realm="servujatkot""#)],
            )
                .into_response();
        }
    }
    if req.method() == axum::http::Method::POST
        && let Some(origin) = headers.get(header::ORIGIN)
    {
        let host = headers.get(header::HOST).and_then(|h| h.to_str().ok());
        if host.is_none() || origin.to_str().ok().and_then(|o| o.strip_prefix("http://")) != host {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    let mut res = next.run(req).await;
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    res
}

pub fn router(app: Arc<App>, auth: Option<String>) -> Router {
    let controls = Router::new()
        .merge(console::routes())
        .route("/control", get(control))
        .route("/control/teams", post(set_teams))
        .route("/control/reset", post(reset))
        .route("/control/draft", post(correct))
        .route("/api/dota/state", get(raw_state))
        .route_layer(middleware::from_fn_with_state(auth, operator));
    Router::new()
        .merge(controls)
        .route("/", get(|| async { Redirect::to("/control") }))
        .route("/gsi/dota", post(gsi_dota))
        .route("/assets/{kind}/{file}", get(crate::cache::asset))
        .merge(scenes::routes())
        .route(
            "/static/control.js",
            get(|| static_file("text/javascript", include_str!("../static/control.js"))),
        )
        .route(
            "/static/overlay.css",
            get(|| static_file("text/css", include_str!("../static/overlay.css"))),
        )
        .route(
            "/static/draft-full.css",
            get(|| static_file("text/css", include_str!("../static/draft-full.css"))),
        )
        .route(
            "/static/overlay.js",
            get(|| static_file("text/javascript", include_str!("../static/overlay.js"))),
        )
        .with_state(app)
}

async fn static_file(mime: &'static str, body: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}

async fn gsi_dota(State(app): State<Arc<App>>, Json(mut payload): Json<Value>) -> StatusCode {
    let mut live = app.live.write().await;
    if let Some(want) = &app.token
        && !bool::from(
            want.as_bytes()
                .ct_eq(gsi::auth_token(&payload).unwrap_or_default().as_bytes()),
        )
    {
        live.rejected += 1;
        return StatusCode::UNAUTHORIZED;
    }
    let Some(obj) = payload.as_object_mut() else {
        return StatusCode::BAD_REQUEST;
    };
    obj.remove("auth");
    if let Some(r) = &app.recorder {
        r.offer(&payload);
    }
    app.look_up_players(&payload);
    live.cached_frame.take();
    live.payload = Some(payload);
    live.received = Some(Instant::now());
    live.packets += 1;
    drop(live);
    // No receivers just means no overlay is open.
    let _ = app.changed.send(());
    StatusCode::OK
}

async fn raw_state(State(app): State<Arc<App>>) -> Json<Value> {
    Json(app.live.read().await.payload.clone().unwrap_or(Value::Null))
}

#[derive(Deserialize)]
struct Teams {
    radiant: String,
    dire: String,
}

async fn set_teams(State(app): State<Arc<App>>, Form(t): Form<Teams>) -> Redirect {
    let manual = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
    let mut live = app.live.write().await;
    live.cached_frame.take();
    live.radiant_name = manual(&t.radiant);
    live.dire_name = manual(&t.dire);
    drop(live);
    let _ = app.changed.send(());
    Redirect::to("/control")
}

async fn reset(State(app): State<Arc<App>>) -> Redirect {
    let mut live = app.live.write().await;
    let style = live.show.style;
    *live = Live::default();
    live.show.style = style;
    let _ = app.changed.send(());
    Redirect::to("/control")
}

async fn correct(
    State(app): State<Arc<App>>,
    Form(fields): Form<HashMap<String, String>>,
) -> Result<Redirect, (StatusCode, String)> {
    let mut live = app.live.write().await;
    let corrections = Corrections::parse(&fields, live.show.style.lang)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    live.corrections = corrections;
    live.cached_frame.take();
    let _ = app.changed.send(());
    Ok(Redirect::to("/control"))
}

async fn control(State(app): State<Arc<App>>) -> Markup {
    let live = app.live.read().await;
    let l = live.show.style.lang;
    let (_, info) = live
        .cached_frame
        .get_or_init(|| live.frame(&app.stats.lock().expect("stats lock")));
    let age = live.received.map(|t| t.elapsed());
    let state = live
        .payload
        .as_ref()
        .and_then(gsi::game_state)
        .unwrap_or("-");
    let state = if l == Lang::Fi {
        match state.strip_prefix("DOTA_GAMERULES_STATE_").unwrap_or(state) {
            "INIT" => "Alustus",
            "WAIT_FOR_PLAYERS_TO_LOAD" => "Odotetaan pelaajia",
            "HERO_SELECTION" => "Sankarivalinnat",
            "STRATEGY_TIME" => "Taktiikkavaihe",
            "TEAM_SHOWCASE" => "Joukkue-esittely",
            "PRE_GAME" => "Ennen peliä",
            "GAME_IN_PROGRESS" => "Peli käynnissä",
            "POST_GAME" => "Peli päättynyt",
            "DISCONNECT" => "Yhteys katkennut",
            _ => state,
        }
    } else {
        state
    };
    let has_draft = live.payload.as_ref().and_then(gsi::parse_draft).is_some();
    let league = live.payload.as_ref().and_then(gsi::parse_league);
    let roster = live.payload.as_ref().and_then(players::parse_roster);
    let stats = app.stats.lock().expect("stats lock");
    let player_status = |id: u64| -> (String, bool) {
        if app.opendota.is_none() {
            return (l.t("lookups off", "haut pois käytöstä").into(), false);
        }
        match stats.get(&id) {
            _ if id == 0 => (l.t("no account", "ei tilitietoa").into(), true),
            None | Some(Lookup::Pending) => (l.t("looking up…", "haetaan…").into(), false),
            Some(Lookup::Found(s)) if s.is_empty() => (
                l.t("no public match data", "ei julkista otteluhistoriaa")
                    .into(),
                true,
            ),
            Some(Lookup::Found(s)) => (
                format!("{} {}", s.len(), l.t("heroes played", "pelattua sankaria")),
                false,
            ),
            Some(Lookup::Failed { .. }) => (
                l.t(
                    "lookup failed, retrying",
                    "haku epäonnistui, yritetään uudelleen",
                )
                .into(),
                true,
            ),
        }
    };
    let auto = |side: fn(&gsi::League) -> &gsi::LeagueTeam, fallback: &str| {
        let name = league
            .as_ref()
            .map(|l| side(l).name.clone())
            .unwrap_or_default();
        if name.is_empty() {
            fallback.to_string()
        } else {
            format!("{name} ({})", l.t("from match data", "pelistä"))
        }
    };
    html! {
        (maud::DOCTYPE)
        html lang=(l.code()) {
            head {
                meta charset="utf-8";
                script src="/static/control.js" defer {}
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { "Servujatkot · " (l.t("Control","Ohjaamo")) }

                link rel="stylesheet" href="/static/overlay.css";
                link rel="stylesheet" href="/static/broadcast.css";
            }
            body.control {
                (console::desk(&live.show,info))
                p.warn id="disconnected" hidden { (l.t("Control connection lost. Retrying…","Yhteys katkesi. Yritetään uudelleen…")) }
                section id="feed" {
                    h2 { (l.t("Dota 2 feed","Dota 2 -syöte")) }
                    @if live.stale() {p.warn {(l.t("Feed stale. Draft hidden until a new packet arrives.","Yhteys peliin katkesi. Valinnat palaavat seuraavan paketin saapuessa."))}}
                    dl {
                        dt { (l.t("Last packet","Viimeisin paketti")) } dd { (fmt_age(age,l)) }
                        dt { (l.t("Packets","Paketteja")) } dd { (live.packets) }
                        @if live.rejected > 0 {
                            dt { (l.t("Rejected (bad token)","Hylätty (väärä tunnus)")) } dd.warn { (live.rejected) }
                        }
                        dt { (l.t("Game state","Pelin tila")) } dd { code { (state) } }
                        dt { (l.t("Draft data","Valintatiedot")) } dd { @if has_draft { (l.t("yes","kyllä")) } @else { (l.t("no","ei")) } }
                    }
                }
                section {
                    h2 { (l.t("Teams","Joukkueet")) }
                    p { (l.t("Leave a name empty to use the one from the match data.","Jätä nimi tyhjäksi, jos haluat käyttää pelin antamaa nimeä.")) }
                    form method="post" action="/control/teams" {
                        label { "Radiant " input name="radiant"
                            value=(live.radiant_name.as_deref().unwrap_or(""))
                            placeholder=(auto(|l| &l.radiant, "Radiant")); }
                        label { "Dire " input name="dire"
                            value=(live.dire_name.as_deref().unwrap_or(""))
                            placeholder=(auto(|l| &l.dire, "Dire")); }
                        button { (l.t("Save","Tallenna")) }
                    }
                }
                (live.corrections.form(l))
                form method="post" action="/control/reset" {button { (l.t("Reset match","Nollaa ottelu")) }}
                section id="players" {
                    h2 { (l.t("Players","Pelaajat")) }
                    @match &roster {
                        None => p { (l.t("None yet: they appear once you spectate a game.","Pelaajat näkyvät, kun seuraat ottelua.")) }
                        Some(r) => {
                            p { (l.t("Guesses use public OpenDota history. Enable Expose Public Match Data in Dota for future matches.","Arviot perustuvat OpenDotan julkiseen pelihistoriaan. Salli ottelutietojen jakaminen Dotan asetuksissa tulevia pelejä varten.")) }
                            div.players {
                                @for (side, team) in [("Radiant", &r.radiant), ("Dire", &r.dire)] {
                                    div {
                                        h3 { (side) }
                                        ul {
                                            @for pl in team {
                                                @let (status, warn) = player_status(pl.account_id);
                                                li {
                                                    (pl.name) " "
                                                    @if let Some(h) = pl.hero { "(" (h.name) ") " }
                                                    span.warn[warn].muted[!warn] { (status) }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                section {
                    p { (l.t("Append ?still=1 to the full draft or program URL for still images.","Lisää valintanäkymän tai lähetyksen osoitteen loppuun ?still=1, jos haluat käyttää still-kuvia.")) }
                    a href="/api/dota/state" {(l.t("Latest GSI packet without credentials","Viimeisin GSI-paketti ilman tunnuksia"))}
                }
            }
        }
    }
}

fn fmt_age(age: Option<Duration>, l: Lang) -> String {
    match age {
        None => l.t("No packets yet. Run `servujatkot dota install`, add -gamestateintegration to Dota's launch options, restart Dota, and spectate a game.","Ei paketteja. Aja servujatkot dota install, lisää käynnistysvalinta -gamestateintegration, käynnistä Dota uudelleen ja seuraa peliä.").into(),
        Some(a) => format!("{:.1} {}", a.as_secs_f32(),l.t("s ago","s sitten")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    async fn bar_html(app: &Arc<App>) -> String {
        send(
            app,
            Request::get("/dota/draft").body(Body::empty()).unwrap(),
        )
        .await
        .1
    }
    async fn send(app: &Arc<App>, req: Request<Body>) -> (StatusCode, String) {
        let res = router(app.clone(), None).oneshot(req).await.unwrap();
        let status = res.status();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    fn post_gsi(body: &str) -> Request<Body> {
        Request::post("/gsi/dota")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    fn roster(ids: impl Iterator<Item = u64>) -> players::Roster {
        players::Roster {
            radiant: ids
                .map(|account_id| players::Player {
                    account_id,
                    name: "p".into(),
                    hero: None,
                })
                .collect(),
            dire: Vec::new(),
        }
    }

    #[test]
    fn lookups_and_remembered_players_are_bounded() {
        let mut stats = Stats::new();
        let many = roster(1..100);
        assert_eq!(claim_lookups(&mut stats, &many).len(), MAX_PENDING);
        assert!(claim_lookups(&mut stats, &many).is_empty());
        assert_eq!(stats.len(), MAX_PENDING);

        for id in 0..10 * MAX_PLAYERS as u64 {
            let one = roster(std::iter::once(1000 + id));
            assert!(claim_lookups(&mut stats, &one).len() <= 1);
            for lookup in stats.values_mut() {
                *lookup = Lookup::Found(Arc::default());
            }
            assert!(stats.len() <= MAX_PLAYERS);
        }
    }

    #[tokio::test]
    async fn gsi_post_feeds_the_draft_overlay() {
        let app = App::new(Some("test-token".into()), None, None);
        let (s, page) = send(
            &app,
            Request::get("/dota/draft").body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(page.contains("draft idle"));

        let (s, _) = send(&app, post_gsi(SAMPLE_DRAFT)).await;
        assert_eq!(s, StatusCode::OK);
        let (_, page) = send(
            &app,
            Request::get("/dota/draft").body(Body::empty()).unwrap(),
        )
        .await;
        assert!(page.contains("Earthshaker"));
        assert!(page.contains(r#"data-events="/dota/draft/events""#));
        assert!(page.contains("PARIVISION"), "team name from league data");

        let (s, full) = send(
            &app,
            Request::get("/dota/draft/full?still=1")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(full.contains(r#"data-events="/dota/draft/events?view=full&amp;still=1""#));
        assert!(full.contains("renders/earthshaker.png"));
        assert!(full.contains("Best of 3"));
    }

    #[tokio::test]
    async fn wrong_token_is_rejected() {
        let app = App::new(Some("other".into()), None, None);
        let (s, _) = send(&app, post_gsi(SAMPLE_DRAFT)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        assert!(app.live.read().await.payload.is_none());
        assert_eq!(app.live.read().await.rejected, 1);
    }

    #[tokio::test]
    async fn team_names_show_on_overlay() {
        let app = App::new(None, None, None);
        send(&app, post_gsi(SAMPLE_DRAFT)).await;
        let req = Request::post("/control/teams")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from("radiant=Jallu+Esports&dire=Servu"))
            .unwrap();
        let (s, _) = send(&app, req).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (_, page) = send(
            &app,
            Request::get("/dota/draft").body(Body::empty()).unwrap(),
        )
        .await;
        assert!(page.contains("Jallu Esports"));
        assert!(page.contains("Servu pick"));

        // Clearing a name goes back to the match data.
        let req = Request::post("/control/teams")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from("radiant=&dire=Servu"))
            .unwrap();
        send(&app, req).await;
        let (_, page) = send(
            &app,
            Request::get("/dota/draft").body(Body::empty()).unwrap(),
        )
        .await;
        assert!(page.contains("PARIVISION"));
    }

    #[tokio::test]
    async fn operator_routes_are_private_and_gsi_credentials_are_discarded() {
        let ip = "192.0.2.1".parse().unwrap();
        assert!(operator_auth(ip, None, None).is_err());
        assert!(operator_auth(ip, Some("test-token"), None).is_err());
        assert!(operator_auth(ip, Some("test-token"), Some("test-token")).is_err());
        let auth = operator_auth(ip, Some("test-token"), Some("different"))
            .unwrap()
            .unwrap();
        let app = App::new(Some("test-token".into()), None, None);
        let routes = router(app.clone(), Some(auth.clone()));
        let get = |url| Request::get(url).body(Body::empty()).unwrap();
        for url in ["/control", "/api/dota/state"] {
            assert_eq!(
                routes.clone().oneshot(get(url)).await.unwrap().status(),
                401
            );
        }
        for url in [
            "/control/teams",
            "/control/reset",
            "/control/draft",
            "/control/style",
            "/control/scene",
            "/control/series",
            "/control/pause",
        ] {
            let req = Request::post(url).body(Body::empty()).unwrap();
            assert_eq!(routes.clone().oneshot(req).await.unwrap().status(), 401);
        }
        let cross_site = Request::post("/control/reset")
            .header("origin", "http://example.org")
            .header("host", "localhost")
            .header("authorization", &auth)
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            routes.clone().oneshot(cross_site).await.unwrap().status(),
            403
        );
        assert_eq!(
            routes
                .clone()
                .oneshot(post_gsi(SAMPLE_DRAFT))
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(
            routes
                .clone()
                .oneshot(get("/dota/draft"))
                .await
                .unwrap()
                .status(),
            200
        );
        let req = Request::get("/api/dota/state")
            .header("authorization", auth)
            .body(Body::empty())
            .unwrap();
        let res = routes.oneshot(req).await.unwrap();
        assert_eq!(res.status(), 200);
        let body = res.into_body().collect().await.unwrap().to_bytes();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert!(value.get("auth").is_none());
        assert!(value.get("draft").is_some());
    }

    #[tokio::test]
    async fn corrections_survive_packets_and_reset_clears_the_match() {
        let app = App::new(None, None, None);
        let edit = |body: &'static str| {
            Request::post("/control/draft")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap()
        };
        send(&app, post_gsi(SAMPLE_DRAFT)).await;
        assert_eq!(
            send(
                &app,
                edit("radiant_pick_0=Axe&radiant_player_0=Carry&dire_ban_0=-")
            )
            .await
            .0,
            303
        );
        assert_eq!(send(&app, edit("radiant_pick_0=UnknownHero")).await.0, 400);
        send(&app, post_gsi(SAMPLE_DRAFT)).await;
        let html = bar_html(&app).await;
        assert!(html.contains("Axe") && html.contains("Carry"));
        assert!(!html.contains("Earthshaker"));
        assert_eq!(html.matches("slot ban filled").count(), 9);
        let live = app.live.read().await;
        assert!(live.cached_frame.get().is_some());
        assert_eq!(
            live.payload.as_ref().unwrap()["draft"]["team2"]["pick0_id"],
            7
        );
        drop(live);
        app.live.write().await.received = Some(Instant::now() - STALE);
        assert!(bar_html(&app).await.contains("draft idle"));
        send(
            &app,
            Request::post("/control/reset").body(Body::empty()).unwrap(),
        )
        .await;
        assert!(app.live.read().await.payload.is_none());
        send(&app, post_gsi(SAMPLE_DRAFT)).await;
        assert!(bar_html(&app).await.contains("Earthshaker"));
    }

    fn form(url: &str, data: &'static str) -> Request<Body> {
        Request::post(url)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(data))
            .unwrap()
    }
    async fn page(app: &Arc<App>, url: &str) -> String {
        let (status, html) = send(app, Request::get(url).body(Body::empty()).unwrap()).await;
        assert_eq!(status, 200);
        html
    }

    #[tokio::test]
    async fn program_is_localized_and_reset_preserves_style() {
        let app = App::new(None, None, None);
        send(&app, form("/control/style", "theme=nordic-beer&lang=fi")).await;
        send(
            &app,
            form("/control/pause", "note=Sauna+on+valmis&minutes=5"),
        )
        .await;
        let intro = page(&app, "/dota/program").await;
        assert!(
            intro.contains("Kohta alkaa")
                && intro.contains("Sauna on valmis")
                && intro.contains("countdown")
        );
        send(&app, form("/control/scene", "scene=full")).await;
        send(&app, post_gsi(SAMPLE_DRAFT)).await;
        let full = page(&app, "/dota/program").await;
        assert!(full.contains("Paras kolmesta") && full.contains("Valinta 4 / 10"));
        assert!(full.contains("Bännit") && full.contains("Lisäaika"));
        let pinned = page(&app, "/dota/draft/full?theme=classic&lang=en&still=1").await;
        assert!(pinned.contains("Best of 3"));
        assert!(pinned.contains("view=full&amp;still=1&amp;theme=classic&amp;lang=en"));
        send(&app, form("/control/reset", "")).await;
        let reset = page(&app, "/dota/program").await;
        assert!(reset.contains("Kohta alkaa") && reset.contains("nordic-beer"));
        assert!(!reset.contains("Sauna on valmis"));
    }

    #[tokio::test]
    async fn lan_players_scores_and_winner_need_no_league() {
        let app = App::new(None, None, None);
        send(
            &app,
            post_gsi(r#"{"player":{"team2":{"player0":{"name":"Nakki"}}}}"#),
        )
        .await;
        assert!(page(&app, "/dota/spotlight").await.contains("Nakki"));
        assert!(page(&app, "/dota/victory").await.contains("Result pending"));
        send(&app, post_gsi(r#"{"map":{"win_team":"dire"}}"#)).await;
        assert!(page(&app, "/dota/victory").await.contains("<h1>Dire</h1>"));
        assert_eq!(
            send(&app, form("/control/series", "best_of=4")).await.0,
            400
        );
        assert_eq!(
            send(&app, form("/control/scene", "scene=spotlight&player=10"))
                .await
                .0,
            400
        );
        send(&app,form("/control/series","event=Sauna&radiant_wins=2&dire_wins=1&best_of=3&winner=radiant&dire_players=Olvi%2CKarhu")).await;
        send(&app, form("/control/scene", "scene=spotlight&player=6")).await;
        let card = page(&app, "/dota/program").await;
        assert!(card.contains("Karhu") && card.contains("No public stats"));
        let winner = page(&app, "/dota/victory").await;
        assert!(
            winner.contains("<h1>Radiant</h1>")
                && winner.contains("<b>2</b>")
                && winner.contains("Best of 3")
        );
    }
}
