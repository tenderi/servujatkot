//! HTTP server: receives Game State Integration POSTs and serves the overlays
//! (OBS browser sources) and a control page for the operator.

mod corrections;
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
        let team = |manual: &Option<String>,
                    side: Option<&gsi::LeagueTeam>,
                    fallback: &str,
                    picked_by: Vec<Option<players::PickedBy>>| {
            let name = manual
                .clone()
                .or_else(|| side.map(|t| t.name.clone()).filter(|n| !n.is_empty()))
                .unwrap_or_else(|| fallback.to_string());
            TeamInfo {
                name,
                // A tag only makes sense with the league's own name.
                tag: match (manual, side) {
                    (None, Some(t)) => t.tag.clone(),
                    _ => String::new(),
                },
                wins: side.map_or(0, |t| t.series_wins),
                picked_by,
            }
        };
        let info = MatchInfo {
            radiant: team(
                &self.radiant_name,
                league.as_ref().map(|l| &l.radiant),
                "Radiant",
                picked_by(gsi::Side::Radiant),
            ),
            dire: team(
                &self.dire_name,
                league.as_ref().map(|l| &l.dire),
                "Dire",
                picked_by(gsi::Side::Dire),
            ),
            event: league
                .as_ref()
                .map(|l| l.name.clone())
                .filter(|n| !n.is_empty()),
            wins_needed: league.as_ref().and_then(gsi::League::wins_needed),
        };
        (draft, info)
    }
}

impl App {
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
        let mut stats = self.stats.lock().expect("stats lock");
        for p in roster.all().filter(|p| p.account_id != 0) {
            let delay = match stats.get(&p.account_id) {
                None => RETRY_AFTER,
                Some(Lookup::Failed { retry_at, delay }) if Instant::now() >= *retry_at => {
                    (*delay * 2).min(Duration::from_secs(900))
                }
                _ => continue,
            };
            stats.insert(p.account_id, Lookup::Pending);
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
        .route("/dota/draft", get(|s| draft_page(s, View::Bar)))
        .route("/dota/draft/demo", get(|s| draft_demo(s, View::Bar)))
        .route(
            "/dota/draft/full",
            get(|s, Query(q): Query<FullQuery>| draft_page(s, q.view())),
        )
        .route(
            "/dota/draft/full/demo",
            get(|s, Query(q): Query<FullQuery>| draft_demo(s, q.view())),
        )
        .route("/dota/draft/events", get(draft_events))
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

#[derive(Deserialize, Default)]
struct FullQuery {
    /// Any value: PNG stills instead of animated hero renders.
    still: Option<String>,
}

impl FullQuery {
    fn view(&self) -> View {
        View::Full {
            still: self.still.is_some(),
        }
    }
}

#[derive(Deserialize, Default)]
struct EventsQuery {
    view: Option<String>,
    still: Option<String>,
}

impl EventsQuery {
    fn view(&self) -> View {
        match self.view.as_deref() {
            Some("full") => FullQuery {
                still: self.still.clone(),
            }
            .view(),
            _ => View::Bar,
        }
    }
}

fn events_url(view: View) -> &'static str {
    match view {
        View::Bar => "/dota/draft/events",
        View::Full { still: false } => "/dota/draft/events?view=full",
        View::Full { still: true } => "/dota/draft/events?view=full&still=1",
    }
}

async fn render_draft(app: &App, view: View) -> Markup {
    let live = app.live.read().await;
    let (draft, info) = live
        .cached_frame
        .get_or_init(|| live.frame(&app.stats.lock().expect("stats lock")));
    view.render(if live.stale() { None } else { draft.as_ref() }, info)
}

async fn draft_page(State(app): State<Arc<App>>, view: View) -> Markup {
    overlay::page(
        "Draft",
        view,
        Some(events_url(view)),
        render_draft(&app, view).await,
    )
}

/// The draft overlay filled from the bundled sample, for lining up OBS
/// without a live game. Team names typed on /control still apply. Player
/// stats come from the bundled snapshot, so the demo works offline.
async fn draft_demo(State(app): State<Arc<App>>, view: View) -> Markup {
    let payload: Value = serde_json::from_str(SAMPLE_DRAFT).expect("sample draft is valid JSON");
    let live = app.live.read().await;
    let demo = Live {
        payload: Some(payload),
        radiant_name: live.radiant_name.clone(),
        dire_name: live.dire_name.clone(),
        ..Live::default()
    };
    let (draft, info) = demo.frame(&sample_stats());
    overlay::page(
        "Draft (demo)",
        view,
        None,
        view.render(draft.as_ref(), &info),
    )
}

async fn draft_events(
    State(app): State<Arc<App>>,
    Query(q): Query<EventsQuery>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let view = q.view();
    // Render once on connect, then on every change. A lagged receiver only
    // means we skipped intermediate states; rendering the latest is enough.
    // GSI posts several times a second; most change nothing visible, so a
    // fragment identical to the last one sent is dropped.
    let changes = BroadcastStream::new(app.changed.subscribe()).map(|_| ());
    // Wake even when GSI stops entirely so the last timer cannot freeze on air.
    let clock =
        tokio_stream::wrappers::IntervalStream::new(tokio::time::interval(Duration::from_secs(1)))
            .map(|_| ());
    let ticks = stream::select(clock, changes);
    let rendered = ticks.then(move |()| {
        let app = app.clone();
        async move { render_draft(&app, view).await.into_string() }
    });
    let events = rendered
        .scan(String::new(), |last, html| {
            let fresh = *last != html;
            if fresh {
                last.clone_from(&html);
            }
            futures::future::ready(Some(fresh.then_some(html)))
        })
        .filter_map(|html| async move { html.map(|h| Ok(Event::default().data(h))) });
    Sse::new(events).keep_alive(KeepAlive::default())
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
    *app.live.write().await = Live::default();
    let _ = app.changed.send(());
    Redirect::to("/control")
}

async fn correct(
    State(app): State<Arc<App>>,
    Form(fields): Form<HashMap<String, String>>,
) -> Result<Redirect, (StatusCode, String)> {
    let corrections = Corrections::parse(&fields).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let mut live = app.live.write().await;
    live.corrections = corrections;
    live.cached_frame.take();
    let _ = app.changed.send(());
    Ok(Redirect::to("/control"))
}

async fn control(State(app): State<Arc<App>>) -> Markup {
    let live = app.live.read().await;
    let age = live.received.map(|t| t.elapsed());
    let state = live
        .payload
        .as_ref()
        .and_then(gsi::game_state)
        .unwrap_or("-");
    let has_draft = live.payload.as_ref().and_then(gsi::parse_draft).is_some();
    let league = live.payload.as_ref().and_then(gsi::parse_league);
    let roster = live.payload.as_ref().and_then(players::parse_roster);
    let stats = app.stats.lock().expect("stats lock");
    let player_status = |id: u64| -> (String, bool) {
        if app.opendota.is_none() {
            return ("lookups off".into(), false);
        }
        match stats.get(&id) {
            _ if id == 0 => ("no account".into(), true),
            None | Some(Lookup::Pending) => ("looking up…".into(), false),
            Some(Lookup::Found(s)) if s.is_empty() => ("no public match data".into(), true),
            Some(Lookup::Found(s)) => (format!("{} heroes played", s.len()), false),
            Some(Lookup::Failed { .. }) => ("lookup failed, retrying".into(), true),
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
            format!("{name} (from match data)")
        }
    };
    html! {
        (maud::DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                script src="/static/control.js" defer {}
                title { "servujatkot" }
                link rel="stylesheet" href="/static/overlay.css";
            }
            body.control {
                h1 { "servujatkot" }
                p.warn id="disconnected" hidden { "Control connection lost. Retrying…" }
                section id="feed" {
                    h2 { "Dota 2 feed" }
                    @if live.stale() {p.warn {"Feed stale. Draft hidden until a new packet arrives."}}
                    dl {
                        dt { "Last packet" } dd { (fmt_age(age)) }
                        dt { "Packets" } dd { (live.packets) }
                        @if live.rejected > 0 {
                            dt { "Rejected (bad token)" } dd.warn { (live.rejected) }
                        }
                        dt { "Game state" } dd { code { (state) } }
                        dt { "Draft data" } dd { @if has_draft { "yes" } @else { "no" } }
                    }
                }
                section {
                    h2 { "Teams" }
                    p { "Leave a name empty to use the one from the match data." }
                    form method="post" action="/control/teams" {
                        label { "Radiant " input name="radiant"
                            value=(live.radiant_name.as_deref().unwrap_or(""))
                            placeholder=(auto(|l| &l.radiant, "Radiant")); }
                        label { "Dire " input name="dire"
                            value=(live.dire_name.as_deref().unwrap_or(""))
                            placeholder=(auto(|l| &l.dire, "Dire")); }
                        button { "Save" }
                    }
                }
                (live.corrections.form())
                form method="post" action="/control/reset" {button { "Reset match" }}
                section id="players" {
                    h2 { "Players" }
                    @match &roster {
                        None => p { "None yet: they appear once you spectate a game." }
                        Some(r) => {
                            p { "The overlay guesses who plays each pick from these players' public history on OpenDota. "
                                "A player with no public data can turn on "
                                em { "Expose Public Match Data" } " in Dota's settings; it applies to games played after that." }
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
                    h2 { "Overlays" }
                    p { "Add as OBS browser sources at 1920×1080." }
                    ul {
                        li { a href="/dota/draft" { "/dota/draft" } " — draft bar over gameplay" }
                        li { a href="/dota/draft/full" { "/dota/draft/full" } " — fullscreen draft scene (add " code { "?still=1" } " for still hero art on slow machines)" }
                        li { "Sample data, for layout: "
                            a href="/dota/draft/demo" { "bar" } ", "
                            a href="/dota/draft/full/demo" { "fullscreen" } }
                        li { a href="/api/dota/state" { "/api/dota/state" } " — last GSI payload without auth" }
                    }
                }
            }
        }
    }
}

fn fmt_age(age: Option<Duration>) -> String {
    match age {
        None => "never: run `servujatkot dota install`, add -gamestateintegration to Dota's launch options, restart Dota, and spectate a game".into(),
        Some(a) => format!("{:.1} s ago", a.as_secs_f32()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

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
        for url in ["/control/teams", "/control/reset", "/control/draft"] {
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
        let html = render_draft(&app, View::Bar).await.into_string();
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
        assert!(
            render_draft(&app, View::Bar)
                .await
                .into_string()
                .contains("draft idle")
        );
        send(
            &app,
            Request::post("/control/reset").body(Body::empty()).unwrap(),
        )
        .await;
        assert!(app.live.read().await.payload.is_none());
        send(&app, post_gsi(SAMPLE_DRAFT)).await;
        assert!(
            render_draft(&app, View::Bar)
                .await
                .into_string()
                .contains("Earthshaker")
        );
    }
}
