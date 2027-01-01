//! Checks applied to every request before it reaches a route.

use std::net::IpAddr;
use std::sync::Arc;

use anyhow::Result;
use axum::Router;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header, uri::Authority};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};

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
    router.layer(middleware::from_fn_with_state(Arc::new(hosts), check_host))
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
    use axum::body::Body;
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
}
