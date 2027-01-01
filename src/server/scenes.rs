use super::*;
use crate::dota::broadcast::{self, Lang, Scene, Style, Theme, Winner};

#[derive(Deserialize, Clone, Copy, Default)]
pub(super) struct Options {
    theme: Option<Theme>,
    lang: Option<Lang>,
    still: Option<u8>,
}

impl Options {
    fn style(self, base: Style) -> Style {
        Style {
            theme: self.theme.unwrap_or(base.theme),
            lang: self.lang.unwrap_or(base.lang),
        }
    }
    fn events(self, source: Option<Scene>) -> String {
        let mut parts = Vec::new();
        if source != Some(Scene::Bar) {
            parts.push(format!("view={}", source.map_or("program", Scene::code)));
        }
        if self.still == Some(1) {
            parts.push("still=1".into())
        }
        if let Some(theme) = self.theme {
            parts.push(format!("theme={}", theme.code()))
        }
        if let Some(lang) = self.lang {
            parts.push(format!("lang={}", lang.code()))
        }
        let mut url = "/dota/draft/events".to_owned();
        if !parts.is_empty() {
            url.push('?');
            url.push_str(&parts.join("&"))
        }
        url
    }
}

fn display(live: &Live, stats: &Mutex<Stats>, source: Option<Scene>, options: Options) -> Markup {
    let (draft, info) = live
        .cached_frame
        .get_or_init(|| live.frame(&stats.lock().expect("stats lock")));
    let style = options.style(live.show.style);
    let scene = source.unwrap_or(live.show.scene);
    let draft = if live.stale() { None } else { draft.as_ref() };
    let content = match scene {
        Scene::Game => html! {},
        Scene::Bar => View::Bar.render(draft, info, style.lang),
        Scene::Full => View::Full {
            still: options.still == Some(1),
        }
        .render(draft, info, style.lang),
        _ => broadcast::poster(scene, &live.show, info, style),
    };
    html! {
        div.broadcast.(style.theme.code()) lang=(style.lang.code()) data-scene=(scene.code()){
            (content)
        }
    }
}

async fn page(app: Arc<App>, source: Option<Scene>, options: Options, demo: bool) -> Markup {
    let live = app.live.read().await;
    let lang = options.style(live.show.style).lang;
    let title = source.map_or(lang.t("Program", "Lähetys"), |s| s.label(lang));
    let events = (!demo).then(|| options.events(source));
    let body = if demo {
        let mut sample = Live {
            payload: Some(serde_json::from_str(SAMPLE_DRAFT).expect("sample draft")),
            radiant_name: live.radiant_name.clone(),
            dire_name: live.dire_name.clone(),
            ..Live::default()
        };
        sample.show.style = live.show.style;
        sample.show.scene = live.show.scene;
        sample.show.player = live.show.player;
        sample.show.series.radiant = Some(if source == Some(Scene::Victory) { 2 } else { 1 });
        sample.show.series.winner = Winner::Radiant;
        display(&sample, &Mutex::new(sample_stats()), source, options)
    } else {
        display(&live, &app.stats, source, options)
    };
    overlay::page(title, lang, events.as_deref(), body)
}

pub(super) fn routes() -> Router<Arc<App>> {
    let mut routes = Router::new().route("/dota/draft/events", get(events));
    for source in Scene::SOURCES.into_iter().map(Some).chain([None]) {
        let path = source.map_or("program", Scene::path);
        for demo in [false, true] {
            let url = format!("/dota/{path}{}", if demo { "/demo" } else { "" });
            routes = routes.route(
                &url,
                get(
                    move |State(app): State<Arc<App>>, Query(q): Query<Options>| {
                        page(app, source, q, demo)
                    },
                ),
            );
        }
    }
    routes
        .route(
            "/static/fonts/OFL.txt",
            get(|| async { include_str!("../../static/fonts/OFL.txt") }),
        )
        .route(
            "/static/broadcast.css",
            get(|| static_file("text/css", include_str!("../../static/broadcast.css"))),
        )
        .route(
            "/static/kippis.svg",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "image/svg+xml")],
                    include_bytes!("../../static/kippis.svg").as_slice(),
                )
            }),
        )
        .route(
            "/static/einonpirtti.webp",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "image/webp")],
                    include_bytes!("../../static/einonpirtti.webp").as_slice(),
                )
            }),
        )
        .route(
            "/static/barlow-700.woff2",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "font/woff2")],
                    include_bytes!("../../static/fonts/barlow-condensed-latin-700-normal.woff2")
                        .as_slice(),
                )
            }),
        )
        .route(
            "/static/barlow-900.woff2",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "font/woff2")],
                    include_bytes!("../../static/fonts/barlow-condensed-latin-900-normal.woff2")
                        .as_slice(),
                )
            }),
        )
}

async fn events(
    State(app): State<Arc<App>>,
    Query(q): Query<Options>,
    Query(fields): Query<HashMap<String, String>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let source = match fields.get("view") {
        Some(v) if v == "program" => None,
        Some(v) => Scene::SOURCES
            .into_iter()
            .find(|s| s.code() == v)
            .or(Some(Scene::Bar)),
        None => Some(Scene::Bar),
    };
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
        async move {
            let live = app.live.read().await;
            display(&live, &app.stats, source, q).into_string()
        }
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
