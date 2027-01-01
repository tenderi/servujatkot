//! Checks applied to every request before it reaches a route.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{StatusCode, header, uri::Authority};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use tokio::sync::Semaphore;

/// Live overlay connections at once: room for every scene as its own source on
/// several machines.
const MAX_STREAMS: usize = 128;
/// Wrong operator passwords from one address in one `WINDOW`.
const MAX_FAILURES: u32 = 20;
const WINDOW: Duration = Duration::from_secs(60);
/// Addresses whose failures are remembered.
const MAX_ADDRESSES: usize = 1024;

/// The host names and addresses the server answers to.
pub struct Hosts {
    bind: IpAddr,
    extra: Vec<String>,
}

impl Hosts {
    /// `extra` are more names or addresses, without a port.
    pub fn new(bind: IpAddr, extra: &[String]) -> Result<Self> {
        let extra = extra
            .iter()
            .map(|name| name.trim())
            .filter(|name| !name.is_empty())
            .map(|name| {
                let name = normalize(name);
                anyhow::ensure!(
                    name.parse::<IpAddr>().is_ok()
                        || !name.contains([':', '/', '@', '[', ']', ' ']),
                    "allowed host {name:?} must be a name or an address, without scheme or port"
                );
                Ok(name)
            })
            .collect::<Result<_>>()?;
        Ok(Hosts { bind, extra })
    }

    /// Whether a `Host` header (`name[:port]`) is one of ours.
    fn allows(&self, authority: &str) -> bool {
        if authority.contains('@') {
            return false;
        }
        let Ok(authority) = authority.parse::<Authority>() else {
            return false;
        };
        let host = normalize(authority.host());
        if host == "localhost" || self.extra.contains(&host) {
            return true;
        }
        host.parse::<IpAddr>().is_ok_and(|ip| {
            ip == IpAddr::from([127, 0, 0, 1])
                || ip == IpAddr::from([0, 0, 0, 0, 0, 0, 0, 1])
                || ip == self.bind
                // Listening on every interface: any of this machine's
                // addresses, but still no names.
                || self.bind.is_unspecified()
        })
    }
}

/// Lower case, without brackets or a trailing dot; addresses in one spelling.
fn normalize(host: &str) -> String {
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    match host.parse::<IpAddr>() {
        Ok(ip) => ip.to_string(),
        Err(_) => host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase(),
    }
}

/// Wraps every route of `router`, including ones added to it before this call.
pub fn protect(router: Router, hosts: Hosts) -> Router {
    let streams = Arc::new(Semaphore::new(MAX_STREAMS));
    let attempts = Arc::new(Attempts::default());
    // The last layer runs first.
    router
        .layer(middleware::from_fn_with_state(streams, limit_streams))
        .layer(middleware::from_fn_with_state(attempts, limit_passwords))
        .layer(middleware::from_fn_with_state(Arc::new(hosts), check_host))
}

/// Per address: when the current window began and how many attempts failed in it.
#[derive(Default)]
struct Attempts(Mutex<HashMap<IpAddr, (Instant, u32)>>);

impl Attempts {
    /// Counts an attempt before it is checked, so that parallel ones cannot all
    /// slip through. `Err` is how long the address has to wait.
    fn begin(&self, ip: IpAddr, now: Instant) -> Result<(), Duration> {
        let mut map = self.0.lock().expect("attempts lock");
        if map.len() >= MAX_ADDRESSES && !map.contains_key(&ip) {
            map.retain(|_, (since, n)| *n > 0 && now.duration_since(*since) < WINDOW);
            if map.len() >= MAX_ADDRESSES {
                map.clear();
            }
        }
        let (since, n) = map.entry(ip).or_insert((now, 0));
        if now.duration_since(*since) >= WINDOW || *n == 0 {
            (*since, *n) = (now, 0);
        }
        if *n >= MAX_FAILURES {
            return Err(WINDOW - now.duration_since(*since));
        }
        *n += 1;
        Ok(())
    }

    /// The attempt counted by `begin` was not a wrong password.
    fn forgive(&self, ip: IpAddr) {
        if let Some((_, n)) = self.0.lock().expect("attempts lock").get_mut(&ip) {
            *n = n.saturating_sub(1);
        }
    }
}

async fn limit_passwords(
    State(attempts): State<Arc<Attempts>>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    let guarded = path.starts_with("/control") || path.starts_with("/api/");
    // A browser asks without a password first; that is not an attempt.
    if !guarded || !req.headers().contains_key(header::AUTHORIZATION) {
        return next.run(req).await;
    }
    let ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map_or(Ipv4Addr::UNSPECIFIED.into(), |peer| peer.0.ip());
    if let Err(wait) = attempts.begin(ip, Instant::now()) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, (wait.as_secs() + 1).to_string())],
            "Too many wrong passwords. Try again in a minute.\n",
        )
            .into_response();
    }
    let response = next.run(req).await;
    if response.status() != StatusCode::UNAUTHORIZED {
        attempts.forgive(ip);
    }
    response
}

/// Holds a slot for as long as an event stream stays open.
async fn limit_streams(
    State(streams): State<Arc<Semaphore>>,
    req: Request,
    next: Next,
) -> Response {
    let response = next.run(req).await;
    let is_stream = response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|t| t.as_bytes().starts_with(b"text/event-stream"));
    if !is_stream {
        return response;
    }
    let Ok(slot) = streams.try_acquire_owned() else {
        tracing::warn!("{MAX_STREAMS} overlay connections open; a new one has to wait");
        // An error status would stop the browser retrying for good.
        return (
            [(header::CONTENT_TYPE, "text/event-stream")],
            "retry: 5000\n\n",
        )
            .into_response();
    };
    response.map(|body| {
        Body::from_stream(body.into_data_stream().map(move |chunk| {
            let _held = &slot;
            chunk
        }))
    })
}

async fn check_host(State(hosts): State<Arc<Hosts>>, req: Request, next: Next) -> Response {
    let mut headers = req.headers().get_all(header::HOST).iter();
    let host = match (headers.next(), headers.next()) {
        (Some(host), None) => host.to_str().ok(),
        _ => None,
    };
    // A request line with a full URL names a host too.
    let target = req.uri().authority().map(Authority::as_str);
    if host.is_some_and(|h| hosts.allows(h)) && target.is_none_or(|t| hosts.allows(t)) {
        return next.run(req).await;
    }
    tracing::warn!(
        "refused a request for host {:?}; to use that name, start serve with --allow-host",
        host.unwrap_or_default()
    );
    (
        StatusCode::FORBIDDEN,
        "Unknown host name. Use the server's address, or start serve with --allow-host NAME.\n",
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn hosts(bind: &str, extra: &[&str]) -> Hosts {
        let extra: Vec<String> = extra.iter().map(|s| s.to_string()).collect();
        Hosts::new(bind.parse().unwrap(), &extra).unwrap()
    }

    #[test]
    fn loopback_names_the_bind_address_and_extra_names_only() {
        let h = hosts("192.0.2.10", &["Casting-PC.local", " "]);
        for ok in [
            "localhost",
            "LocalHost:3000",
            "127.0.0.1:3000",
            "[::1]:3000",
            "192.0.2.10:3000",
            "casting-pc.local.:3000",
        ] {
            assert!(h.allows(ok), "{ok}");
        }
        for bad in [
            "",
            "example.org",
            "example.org:3000",
            "localhost.example.org",
            "127.0.0.1.example.org:3000",
            "192.0.2.11:3000",
            "user@localhost",
        ] {
            assert!(!h.allows(bad), "{bad}");
        }
        let any = hosts("0.0.0.0", &[]);
        assert!(any.allows("192.0.2.11:3000") && any.allows("[2001:db8::1]:3000"));
        assert!(!any.allows("example.org:3000"));
        assert!(hosts("::1", &["[2001:db8::1]"]).allows("[2001:db8:0::1]"));
        for bad in ["pc.local:3000", "http://pc.local"] {
            assert!(Hosts::new([127, 0, 0, 1].into(), &[bad.into()]).is_err());
        }
    }

    #[tokio::test]
    async fn every_route_checks_the_host() {
        let app = server::App::new(None, None, None);
        let routes = protect(server::router(app, None), hosts("127.0.0.1", &[]));
        let status = |method: &str, path: &str, host: Option<&str>| {
            let mut req = Request::builder().method(method).uri(path);
            if let Some(host) = host {
                req = req.header("host", host);
            }
            let res = routes.clone().oneshot(req.body(Body::empty()).unwrap());
            async { res.await.unwrap().status() }
        };
        for (method, path) in [
            ("GET", "/"),
            ("GET", "/control"),
            ("POST", "/control/teams"),
            ("POST", "/control/reset"),
            ("POST", "/control/draft"),
            ("GET", "/api/dota/state"),
            ("POST", "/gsi/dota"),
            ("GET", "/dota/draft"),
            ("GET", "/dota/draft/full"),
            ("GET", "/dota/draft/events"),
            ("GET", "/dota/program"),
            ("GET", "/dota/scoreboard/demo"),
            ("GET", "/static/einonpirtti.webp"),
            ("POST", "/control/scene"),
            ("GET", "/static/broadcast.css"),
            ("GET", "/static/overlay.js"),
            ("GET", "/assets/heroes/axe.png"),
            ("GET", "/nothing-here"),
        ] {
            for host in [Some("example.org:3000"), None] {
                assert_eq!(status(method, path, host).await, 403, "{method} {path}");
            }
        }
        for path in ["/control", "/dota/draft", "/dota/draft/events"] {
            assert_eq!(status("GET", path, Some("127.0.0.1:3000")).await, 200);
        }
        assert_eq!(
            status("GET", "http://example.org/control", Some("localhost")).await,
            403
        );
    }

    #[tokio::test]
    async fn wrong_passwords_are_limited_per_address() {
        let auth = server::operator_auth([127, 0, 0, 1].into(), None, Some("right"))
            .unwrap()
            .unwrap();
        let app = server::App::new(None, None, None);
        let routes = protect(
            server::router(app, Some(auth.clone())),
            hosts("127.0.0.1", &[]),
        );
        let status = |ip: u8, auth: Option<&str>| {
            let mut req = Request::get("/control")
                .header("host", "localhost")
                .extension(ConnectInfo(SocketAddr::from(([192, 0, 2, ip], 1))));
            if let Some(auth) = auth {
                req = req.header("authorization", auth);
            }
            let res = routes.clone().oneshot(req.body(Body::empty()).unwrap());
            async { res.await.unwrap().status().as_u16() }
        };
        for _ in 0..3 * MAX_FAILURES {
            assert_eq!(status(1, None).await, 401);
            assert_eq!(status(1, Some(&auth)).await, 200);
        }
        for _ in 0..MAX_FAILURES {
            assert_eq!(status(1, Some("Basic wrong")).await, 401);
        }
        assert_eq!(status(1, Some("Basic wrong")).await, 429);
        assert_eq!(status(1, Some(&auth)).await, 429);
        assert_eq!(status(2, Some(&auth)).await, 200);
    }

    #[test]
    fn the_password_window_expires() {
        let (attempts, ip) = (Attempts::default(), IpAddr::from([192, 0, 2, 1]));
        let start = Instant::now();
        for _ in 0..MAX_FAILURES {
            attempts.begin(ip, start).unwrap();
        }
        assert!(attempts.begin(ip, start + WINDOW / 2).is_err());
        assert!(attempts.begin(ip, start + WINDOW).is_ok());
    }

    #[tokio::test]
    async fn overlay_connections_are_limited_and_freed() {
        let app = server::App::new(None, None, None);
        let routes = protect(server::router(app, None), hosts("127.0.0.1", &[]));
        let connect = || async {
            let req = Request::get("/dota/draft/events")
                .header("host", "localhost")
                .body(Body::empty())
                .unwrap();
            routes.clone().oneshot(req).await.unwrap().into_body()
        };
        let mut open = Vec::new();
        for _ in 0..MAX_STREAMS {
            let mut body = connect().await;
            let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
            assert!(first.starts_with(b"data:"));
            open.push(body);
        }
        let turned_away = connect().await.collect().await.unwrap().to_bytes();
        assert_eq!(&turned_away[..], b"retry: 5000\n\n");
        open.pop();
        let mut body = connect().await;
        let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
        assert!(first.starts_with(b"data:"));
    }
}
