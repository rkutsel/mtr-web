//! The single-page UI: served from the embedded `web/dist` build, or from a
//! directory for development.
//!
//! Routing rules:
//! * `/api/...` paths that no API route matched get a JSON `404`.
//! * Existing files are served with a content type and cache headers.
//! * Unknown paths with a file extension are a plain `404`.
//! * Any other unknown path falls back to `index.html` (client-side routing).
//! * Without a build, `/` shows a short "UI not built" page.

use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

use crate::error::ApiError;

#[derive(RustEmbed)]
#[folder = "../../web/dist"]
#[allow_missing = true]
struct Embedded;

const INDEX: &str = "index.html";
const IMMUTABLE: &str = "public, max-age=31536000, immutable";
const SHORT_LIVED: &str = "public, max-age=3600";
const NO_CACHE: &str = "no-cache";

const NOT_BUILT_PAGE: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
<title>mtrapp</title></head><body style=\"font-family:system-ui,sans-serif;max-width:40rem;\
margin:4rem auto;padding:0 1rem\"><h1>mtrapp</h1><p>The web UI is not built.</p>\
<p>Run <code>npm run build</code> in <code>web/</code> and rebuild the server, or point \
<code>MTR_WEB_DIR</code> at a build directory. The API is available under \
<code>/api/v1</code>.</p></body></html>";

/// Where UI files come from.
#[derive(Debug, Clone)]
pub enum WebSource {
    /// The build embedded at compile time (possibly empty).
    Embedded,
    /// A directory read on every request.
    Dir(PathBuf),
}

impl WebSource {
    /// Chooses the source from the optional `MTR_WEB_DIR` setting.
    pub fn from_config(dir: Option<&Path>) -> Self {
        dir.map_or(Self::Embedded, |d| Self::Dir(d.to_path_buf()))
    }

    async fn load(&self, path: &str) -> Option<Bytes> {
        match self {
            Self::Embedded => {
                let file = Embedded::get(path)?;
                Some(match file.data {
                    Cow::Borrowed(b) => Bytes::from_static(b),
                    Cow::Owned(v) => Bytes::from(v),
                })
            }
            Self::Dir(root) => {
                let relative = safe_relative(path)?;
                tokio::fs::read(root.join(relative))
                    .await
                    .ok()
                    .map(Bytes::from)
            }
        }
    }
}

/// Accepts only plain relative paths: no `..`, roots, prefixes or empty parts.
fn safe_relative(path: &str) -> Option<PathBuf> {
    if path.is_empty() || path.contains(['\\', '\0']) {
        return None;
    }
    let candidate = Path::new(path);
    candidate
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
        .then(|| candidate.to_path_buf())
}

fn cache_control(path: &str) -> &'static str {
    if path == INDEX {
        NO_CACHE
    } else if path.starts_with("assets/") {
        IMMUTABLE
    } else {
        SHORT_LIVED
    }
}

fn content_type(path: &str) -> HeaderValue {
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let text = if mime.type_() == mime_guess::mime::TEXT {
        format!("{mime}; charset=utf-8")
    } else {
        mime.to_string()
    };
    HeaderValue::from_str(&text)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"))
}

fn file_response(path: &str, bytes: Bytes, cache: &'static str, head: bool) -> Response {
    let mut resp = Response::new(if head {
        Body::empty()
    } else {
        Body::from(bytes)
    });
    let headers = resp.headers_mut();
    headers.insert(header::CONTENT_TYPE, content_type(path));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    resp
}

fn not_built(head: bool) -> Response {
    let mut resp = Response::new(if head {
        Body::empty()
    } else {
        Body::from(NOT_BUILT_PAGE)
    });
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(NO_CACHE));
    resp
}

/// The router fallback: serves the UI and answers unknown API paths.
pub async fn serve(State(source): State<Arc<WebSource>>, method: Method, uri: Uri) -> Response {
    let path = uri.path().trim_matches('/');
    if path == "api" || path.starts_with("api/") {
        return ApiError::not_found("endpoint").into_response();
    }
    let head = method == Method::HEAD;
    if method != Method::GET && !head {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let wanted = if path.is_empty() { INDEX } else { path };
    if let Some(bytes) = source.load(wanted).await {
        return file_response(wanted, bytes, cache_control(wanted), head);
    }
    let last_segment = wanted.rsplit('/').next().unwrap_or(wanted);
    if wanted != INDEX && last_segment.contains('.') {
        return StatusCode::NOT_FOUND.into_response();
    }
    match source.load(INDEX).await {
        Some(bytes) => file_response(INDEX, bytes, NO_CACHE, head),
        None => not_built(head),
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;

    fn app(source: WebSource) -> Router {
        Router::new().fallback(serve).with_state(Arc::new(source))
    }

    async fn get(app: &Router, uri: &str) -> (StatusCode, axum::http::HeaderMap, String) {
        let resp = app
            .clone()
            .oneshot(Request::get(uri).body(Body::empty()).expect("request"))
            .await
            .expect("response");
        let status = resp.status();
        let headers = resp.headers().clone();
        let body = resp.into_body().collect().await.expect("body").to_bytes();
        (status, headers, String::from_utf8_lossy(&body).into_owned())
    }

    fn build_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("assets")).expect("mkdir");
        std::fs::write(dir.path().join("index.html"), "<html>app</html>").expect("index");
        std::fs::write(dir.path().join("assets/app-abc123.js"), "console.log(1)").expect("js");
        std::fs::write(dir.path().join("favicon.svg"), "<svg/>").expect("svg");
        dir
    }

    #[tokio::test]
    async fn index_is_not_cached_and_assets_are_immutable() {
        let dir = build_dir();
        let app = app(WebSource::Dir(dir.path().to_path_buf()));

        let (status, headers, body) = get(&app, "/").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "<html>app</html>");
        assert_eq!(headers[header::CACHE_CONTROL], "no-cache");
        assert_eq!(headers[header::CONTENT_TYPE], "text/html; charset=utf-8");

        let (status, headers, _) = get(&app, "/assets/app-abc123.js").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CACHE_CONTROL], IMMUTABLE);
        assert!(
            headers[header::CONTENT_TYPE]
                .to_str()
                .expect("ascii")
                .contains("javascript")
        );

        let (_, headers, _) = get(&app, "/favicon.svg").await;
        assert_eq!(headers[header::CACHE_CONTROL], SHORT_LIVED);
    }

    #[tokio::test]
    async fn unknown_routes_fall_back_to_the_spa() {
        let dir = build_dir();
        let app = app(WebSource::Dir(dir.path().to_path_buf()));
        let (status, headers, body) = get(&app, "/agents/123/detail").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "<html>app</html>");
        assert_eq!(headers[header::CACHE_CONTROL], "no-cache");
    }

    #[tokio::test]
    async fn missing_files_and_api_paths_are_404() {
        let dir = build_dir();
        let app = app(WebSource::Dir(dir.path().to_path_buf()));
        let (status, _, _) = get(&app, "/assets/missing.js").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, headers, body) = get(&app, "/api/v1/nothing").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(headers[header::CONTENT_TYPE], "application/json");
        assert!(body.contains("\"not_found\""));
    }

    #[tokio::test]
    async fn path_traversal_is_refused() {
        let dir = build_dir();
        let secret = dir
            .path()
            .parent()
            .expect("parent")
            .join("mtr-web-secret.txt");
        std::fs::write(&secret, "secret").expect("write");
        let app = app(WebSource::Dir(dir.path().to_path_buf()));
        for uri in [
            "/../mtr-web-secret.txt",
            "/%2e%2e/mtr-web-secret.txt",
            "/assets/../../mtr-web-secret.txt",
        ] {
            let (_, _, body) = get(&app, uri).await;
            assert!(!body.contains("secret"), "{uri} leaked a file");
        }
        let _ = std::fs::remove_file(secret);
    }

    #[tokio::test]
    async fn without_a_build_a_placeholder_page_is_served() {
        let dir = tempfile::tempdir().expect("tempdir");
        let app = app(WebSource::Dir(dir.path().to_path_buf()));
        let (status, headers, body) = get(&app, "/").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("not built"));
        assert_eq!(headers[header::CACHE_CONTROL], "no-cache");
        let (status, _, body) = get(&app, "/some/page").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("not built"));
    }

    #[tokio::test]
    async fn other_methods_are_rejected() {
        let dir = build_dir();
        let app = app(WebSource::Dir(dir.path().to_path_buf()));
        let resp = app
            .oneshot(Request::post("/").body(Body::empty()).expect("request"))
            .await
            .expect("response");
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[test]
    fn relative_path_check() {
        assert!(safe_relative("assets/a.js").is_some());
        assert!(safe_relative("../a").is_none());
        assert!(safe_relative("/etc/passwd").is_none());
        assert!(safe_relative("a\\b").is_none());
        assert!(safe_relative("").is_none());
    }
}
