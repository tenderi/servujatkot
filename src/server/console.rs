//! Operator-only broadcast controls. These routes share /control authentication.
use super::*;
use crate::dota::broadcast::{Scene, Series, Theme, Winner};

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/control/style", post(style))
        .route("/control/series", post(series))
        .route("/control/scene", post(scene))
        .route("/control/pause", post(pause))
}

async fn style(State(app): State<Arc<App>>, Form(style): Form<Style>) -> Redirect {
    app.set_style(style).await;
    Redirect::to("/control")
}

type Saved = Result<Redirect, (StatusCode, &'static str)>;

async fn series(State(app): State<Arc<App>>, Form(series): Form<Series>) -> Saved {
    let mut live = app.live.write().await;
    let lang = live.show.style.lang;
    if series.best_of.is_some_and(|n| !matches!(n, 1 | 3 | 5 | 7))
        || [series.radiant, series.dire]
            .into_iter()
            .flatten()
            .any(|n| n > 99)
        || series.event.chars().count() > 80
        || [&series.radiant_players, &series.dire_players]
            .iter()
            .any(|s| s.split(',').count() > 5 || s.chars().count() > 160)
    {
        return Err((
            StatusCode::BAD_REQUEST,
            lang.t(
                "Check the score and enter up to five players per side.",
                "Tarkista tulos ja syötä enintään viisi pelaajaa joukkuetta kohti.",
            ),
        ));
    }
    live.show.series = series;
    live.cached_frame.take();
    let _ = app.changed.send(());
    Ok(Redirect::to("/control"))
}

#[derive(Deserialize)]
struct Take {
    scene: Scene,
    player: Option<usize>,
}
async fn scene(State(app): State<Arc<App>>, Form(take): Form<Take>) -> Saved {
    let mut live = app.live.write().await;
    if let Some(player) = take.player {
        if player >= 10 {
            return Err((
                StatusCode::BAD_REQUEST,
                live.show
                    .style
                    .lang
                    .t("Invalid player", "Virheellinen pelaaja"),
            ));
        }
        live.show.player = player;
    }
    live.show.scene = take.scene;
    let _ = app.changed.send(());
    Ok(Redirect::to("/control"))
}

#[derive(Deserialize)]
struct Pause {
    note: String,
    minutes: u16,
}
async fn pause(State(app): State<Arc<App>>, Form(p): Form<Pause>) -> Saved {
    let mut live = app.live.write().await;
    if p.minutes > 180 || p.note.chars().count() > 100 {
        return Err((
            StatusCode::BAD_REQUEST,
            live.show.style.lang.t(
                "Limit 180 minutes and 100 characters",
                "Enintään 180 minuuttia ja 100 merkkiä",
            ),
        ));
    }
    live.show.note = p.note.trim().to_owned();
    live.show.deadline =
        (p.minutes > 0).then(|| Instant::now() + Duration::from_secs(u64::from(p.minutes) * 60));
    let _ = app.changed.send(());
    Ok(Redirect::to("/control"))
}

pub(super) fn desk(show: &Show, info: &MatchInfo) -> Markup {
    let l = show.style.lang;
    let series = &show.series;
    let beer = show.style.theme == Theme::NordicBeer;
    html! {
        header.desk-head {
            img src="/static/cheers.webp" alt="";
            h1 {"SERVUJATKOT"}
            form method="post" action="/control/style" {
                select name="theme" aria-label=(l.t("Theme","Teema")) {
                    option value="classic" selected[!beer] {(l.t("Classic","Klassinen"))}
                    option value="nordic-beer" selected[beer] {"Nordic Beer"}
                }
                select name="lang" aria-label=(l.t("Language","Kieli")){
                    option value="en" selected[l==Lang::En] {"English"}
                    option value="fi" selected[l==Lang::Fi] {"Suomi"}
                }
                button {(l.t("Apply","Käytä"))}
            }
        }
        section.desk {
            h2 {(l.t("On air","Lähetys"))}
            p {(l.t("One OBS browser source, 1920 × 1080. Select a scene to take it live.","Yksi OBS-selainlähde, 1920 × 1080. Valitse näkymä suoraan lähetykseen."))}
            a.program href="/dota/program" target="_blank" {"/dota/program"}
            span id="air" { (show.scene.label(l)) @if let Some(time)=show.remaining() {" · " (time)} }
            form.switcher method="post" action="/control/scene" {
                label {(l.t("Spotlight player","Esiteltävä pelaaja"))
                    select name="player" id="talent" {
                        @for i in 0..10 {
                            @let team=if i<5 {&info.radiant}else{&info.dire};
                            option value=(i) selected[show.player==i] {
                                (team.name) " · " (i%5+1) " " (team.players.get(i%5).map(|p|p.name.as_str()).unwrap_or("—"))
                            }
                        }
                    }
                }
                button name="scene" value="game" aria-pressed=(show.scene==Scene::Game) {
                    (Scene::Game.label(l))
                }
                div.tiles {
                    @for (i,scene) in Scene::SOURCES.iter().enumerate(){
                        div {
                            button value=(scene.code()) name="scene" aria-pressed=(if show.scene==*scene {"true"}else{"false"}){
                                small {(format!("{:02}",i+1))} (scene.label(l))
                            }
                            a href=(format!("/dota/{}/demo",scene.path())) target="_blank" {(l.t("Preview","Esikatsele"))}
                            a href=(format!("/dota/{}",scene.path())) target="_blank" {(l.t("Source","Lähde"))}
                        }
                    }
                }
            }
        }
        section {
            h2 {(l.t("Series & lineups","Ottelusarja ja kokoonpanot"))}
            p {(l.t("Leave fields empty for the feed. List up to five names per team, separated by commas.","Tyhjä kenttä käyttää pelin tietoja. Erottele enintään viisi nimeä pilkuilla."))}
            form.series-form method="post" action="/control/series" {
                label {(l.t("Event","Tapahtuma")) input name="event" maxlength="80" value=(series.event);}
                label {(l.t("Format","Pelimuoto"))
                    select name="best_of" {
                        option value="" {(l.t("Automatic","Automaattinen"))}
                        @for n in [1,3,5,7]{option value=(n) selected[series.best_of==Some(n)] {(l.series(i64::from(n)))}}
                    }
                }
                label {(l.t("Winner","Voittaja"))
                    select name="winner"{
                        option value="auto" {(l.t("Automatic","Automaattinen"))}
                        option value="radiant" selected[series.winner==Winner::Radiant] {"Radiant"}
                        option value="dire" selected[series.winner==Winner::Dire] {"Dire"}
                    }
                }
                @for (key,name,wins,players) in [("radiant","Radiant",series.radiant,&series.radiant_players),("dire","Dire",series.dire,&series.dire_players)] {
                    div {
                        label {(name) " · " (l.t("Wins","Voitot")) input type="number" min="0" max="99" name=(format!("{key}_wins")) value=[wins];}
                        label {(l.t("Players","Pelaajat")) input name=(format!("{key}_players")) maxlength="160" value=(players);}
                    }
                }
                button {(l.t("Save series","Tallenna sarja"))}
            }
        }
        section {
            h2 {(l.t("Starting soon & intermission","Aloitus ja tauko"))}
            form method="post" action="/control/pause" {
                label {(l.t("Message","Viesti")) input name="note" value=(show.note) maxlength="100";}
                label {(l.t("Minutes (0 disables timer)","Minuutit (0 poistaa ajastimen)")) input type="number" name="minutes" required min="0" max="180" value="0";}
                button {(l.t("Set message & timer","Aseta viesti ja ajastin"))}
            }
        }
    }
}
