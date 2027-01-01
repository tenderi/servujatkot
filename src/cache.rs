//! User-local cache. Only known hero assets are served over HTTP.
use crate::dota::{heroes, install};
use anyhow::{Context, Result, ensure};
use axum::{
    extract::Request,
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
};
use futures::{StreamExt, stream};
use std::path::PathBuf;
use std::time::Duration;
use tower_http::services::ServeFile;

pub fn root() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("SERVUJATKOT_CACHE_DIR") {
        return Some(dir.into());
    }
    std::env::var_os(if cfg!(windows) {
        "LOCALAPPDATA"
    } else {
        "XDG_CACHE_HOME"
    })
    .map(PathBuf::from)
    .or_else(|| install::home_dir().map(|d| d.join(".cache")))
    .map(|dir| dir.join("servujatkot"))
}

pub async fn save(path: PathBuf, bytes: Vec<u8>) -> Result<()> {
    tokio::task::spawn_blocking(move || -> Result<()> {
        use std::io::Write;
        let dir = path.parent().context("missing cache parent")?;
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(&bytes)?;
        file.persist(path)?;
        Ok(())
    })
    .await?
}

fn cdn(path: &str) -> Option<String> {
    let (kind, file) = path.strip_prefix("/assets/")?.split_once('/')?;
    let (name, ext) = file.rsplit_once('.')?;
    if heroes::by_class(name)?.class != name {
        return None;
    }
    let prefix = match (kind, ext) {
        ("renders", "webm" | "png") => "videos/dota_react/heroes/renders",
        ("portraits", "png") => "images/dota_react/heroes",
        _ => return None,
    };
    Some(format!(
        "https://cdn.steamstatic.com/apps/dota2/{prefix}/{file}"
    ))
}

pub async fn asset(req: Request) -> Response {
    serve(root(), req).await
}

async fn serve(root: Option<PathBuf>, req: Request) -> Response {
    let path = req.uri().path();
    let Some(url) = cdn(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(root) = root {
        let local = root.join(&path[1..]);
        if let Ok(response) = ServeFile::new(local).try_call(req).await
            && response.status() != StatusCode::NOT_FOUND
        {
            return response.into_response();
        }
    }
    Redirect::temporary(&url).into_response()
}

/// Explicit download keeps large WebM files out of the normal startup path.
pub async fn prefetch(video: bool, refresh: bool, filter: Vec<String>) -> Result<()> {
    let dir = root().context("set SERVUJATKOT_CACHE_DIR")?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()?;
    let selected = if filter.is_empty() {
        heroes::all()
    } else {
        filter
            .iter()
            .map(|name| {
                heroes::by_class(name).with_context(|| format!("unknown hero class {name}"))
            })
            .collect::<Result<Vec<_>>>()?
    };
    let paths = selected.into_iter().flat_map(|h| {
        let mut files = vec![h.portrait_url(), h.render_image_url()];
        if video {
            files.push(h.render_video_url());
        }
        files
    });
    let results = stream::iter(paths)
        .map(|path| {
            let client = &client;
            let local = dir.join(&path[1..]);
            async move {
                if !refresh
                    && tokio::fs::metadata(&local)
                        .await
                        .is_ok_and(|m| m.is_file() && m.len() > 0)
                {
                    return true;
                }
                let fetch = async {
                    let url = cdn(&path).context("unknown asset")?;
                    let data = client
                        .get(url)
                        .send()
                        .await?
                        .error_for_status()?
                        .bytes()
                        .await?;
                    ensure!(
                        if path.ends_with(".png") {
                            data.starts_with(b"\x89PNG")
                        } else {
                            data.starts_with(&[0x1a, 0x45, 0xdf, 0xa3])
                        },
                        "unexpected format"
                    );
                    save(local, data.to_vec()).await
                };
                if let Err(e) = fetch.await {
                    eprintln!("{path} failed: {e}");
                    return false;
                }
                true
            }
        })
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;
    let failed = results.iter().filter(|ok| !**ok).count();
    println!(
        "{}/{} assets ready in {}",
        results.len() - failed,
        results.len(),
        dir.display()
    );
    ensure!(
        failed == 0,
        "{failed} downloads failed. Rerun to retry missing files."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn assets_only_and_range_requests() {
        let dir = tempfile::tempdir().unwrap();
        let root = Some(dir.path().to_owned());
        let path = "/assets/renders/earthshaker.webm";
        let request = || {
            axum::http::Request::get(path)
                .header("Range", "bytes=1-3")
                .body(axum::body::Body::empty())
                .unwrap()
        };
        assert_eq!(serve(root.clone(), request()).await.status(), 307);
        save(dir.path().join(&path[1..]), b"video".to_vec())
            .await
            .unwrap();
        assert_eq!(serve(root, request()).await.status(), 206);
        assert!(cdn("/assets/../players/1.json").is_none());
        assert!(cdn("/assets/portraits/unlisted.png").is_none());
    }
}
