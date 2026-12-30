//! The web UI, embedded into the server binary.
//!
//! `static/` is filled by the UI build (`just npm-build`) and is not in the
//! repository. Without a build, the server shows a built-in page instead.

use axum::body::{Body, Bytes};
use axum::http::{Response, StatusCode, Uri, header};
use include_dir::{Dir, include_dir};
use mime_guess::from_path;

static STATIC_DIR: Dir = include_dir!("$CARGO_MANIFEST_DIR/static");

const INDEX: &str = "index.html";

const UI_NOT_BUILT: &str = "<!doctype html>\n\
<html lang=\"en\"><head><meta charset=\"utf-8\"><title>speichr</title></head>\n\
<body><h1>speichr</h1>\n\
<p>This build of the server has no web UI. Build it with <code>just npm-build</code>, \
then build the server again.</p></body></html>\n";

/// Serves the embedded UI for every path that no route of the server answers.
#[expect(clippy::unused_async, reason = "axum handlers are async")]
pub async fn embedded_static_handler(uri: Uri) -> Response<Body> {
    serve(&STATIC_DIR, &uri)
}

/// Serves the file of `uri` from `dir`. A path that is not a file and not an asset
/// is a route of the single-page UI and gets the index. Unknown assets are
/// 404, never the index, because their clients do not expect HTML.
fn serve(dir: &'static Dir<'static>, uri: &Uri) -> Response<Body> {
    let path = uri.path().trim_start_matches('/');

    if let Some(file) = dir.get_file(path) {
        return file_response(path, file.contents());
    }
    if is_asset(path) {
        return not_found();
    }
    match dir.get_file(INDEX) {
        Some(index) => file_response(INDEX, index.contents()),
        None => built_in_page(),
    }
}

/// Extensions of the files a UI build holds. Routes of the UI may contain
/// dots (a store path name such as `hello-2.12.1`), so a dot alone does not
/// make a path an asset.
const ASSET_EXTENSIONS: &[&str] = &[
    "js",
    "mjs",
    "css",
    "map",
    "json",
    "txt",
    "webmanifest",
    "svg",
    "png",
    "jpg",
    "jpeg",
    "gif",
    "webp",
    "avif",
    "ico",
    "woff",
    "woff2",
    "ttf",
    "otf",
];

/// A path is an asset when it is below `assets/`, or a top-level file with the
/// extension of an asset: Vite writes nowhere else. Deeper paths are UI routes,
/// even when they end like a file (store path names such as `<hash>-options.json`).
fn is_asset(path: &str) -> bool {
    if path.starts_with("assets/") {
        return true;
    }
    if path.contains('/') {
        return false;
    }
    path.rsplit_once('.').is_some_and(|(_, extension)| {
        ASSET_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str())
    })
}

/// Vite names the files below `assets/` after their content, so they never
/// change. Everything else, the index first, is checked on every load.
fn cache_control(path: &str) -> &'static str {
    if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    }
}

fn file_response(path: &str, contents: &'static [u8]) -> Response<Body> {
    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            from_path(path).first_or_octet_stream().as_ref(),
        )
        .header(header::CACHE_CONTROL, cache_control(path))
        .body(Body::from(Bytes::from_static(contents)))
        .expect("a response of valid static header values")
}

fn built_in_page() -> Response<Body> {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from(UI_NOT_BUILT))
        .expect("a response of valid static header values")
}

fn not_found() -> Response<Body> {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .body(Body::from("404 Not Found"))
        .expect("a response of valid static header values")
}

#[cfg(test)]
mod tests {
    use axum::http::{StatusCode, Uri, header};
    use http_body_util::BodyExt;
    use include_dir::{Dir, DirEntry, File};

    use super::*;

    static UI: Dir = Dir::new(
        "",
        &[
            DirEntry::File(File::new("index.html", b"<html>speichr</html>")),
            DirEntry::File(File::new("favicon.svg", b"<svg/>")),
            DirEntry::Dir(Dir::new(
                "assets",
                &[DirEntry::File(File::new(
                    "assets/index-abc123.js",
                    b"console.log(1)",
                ))],
            )),
        ],
    );

    static WITHOUT_INDEX: Dir = Dir::new("", &[]);

    struct Answer {
        status: StatusCode,
        cache_control: Option<String>,
        body: String,
    }

    async fn get(dir: &'static Dir<'static>, path: &str) -> Answer {
        let response = serve(dir, &Uri::try_from(path).expect("a valid path"));
        let status = response.status();
        let cache_control = response
            .headers()
            .get(header::CACHE_CONTROL)
            .map(|value| value.to_str().expect("an ASCII header").to_string());
        let body = response
            .into_body()
            .collect()
            .await
            .expect("a body")
            .to_bytes();
        Answer {
            status,
            cache_control,
            body: String::from_utf8(body.to_vec()).expect("a text body"),
        }
    }

    #[tokio::test]
    async fn the_index_is_revalidated_and_hashed_assets_are_cached_for_good() {
        let cases = [
            ("/index.html", "no-cache"),
            ("/favicon.svg", "no-cache"),
            (
                "/assets/index-abc123.js",
                "public, max-age=31536000, immutable",
            ),
        ];

        for (path, expected) in cases {
            let answer = get(&UI, path).await;

            assert_eq!(answer.status, StatusCode::OK, "{path}");
            assert_eq!(answer.cache_control.as_deref(), Some(expected), "{path}");
        }
    }

    #[tokio::test]
    async fn routes_of_the_ui_serve_the_index() {
        for path in [
            "/",
            "/devices",
            "/paths/some/deep/route",
            "/paths/abc-hello-2.12.1",
            "/paths/abc-options.json",
        ] {
            let answer = get(&UI, path).await;

            assert_eq!(answer.status, StatusCode::OK, "{path}");
            assert_eq!(answer.body, "<html>speichr</html>", "{path}");
            assert_eq!(answer.cache_control.as_deref(), Some("no-cache"), "{path}");
        }
    }

    #[tokio::test]
    async fn unknown_assets_are_not_found() {
        for path in ["/assets/missing.js", "/assets/missing", "/missing.png"] {
            assert_eq!(get(&UI, path).await.status, StatusCode::NOT_FOUND, "{path}");
        }
    }

    #[tokio::test]
    async fn a_missing_ui_build_is_explained_by_a_built_in_page() {
        for path in ["/", "/devices"] {
            let answer = get(&WITHOUT_INDEX, path).await;

            assert_eq!(answer.status, StatusCode::OK, "{path}");
            assert!(
                answer.body.contains("just npm-build"),
                "{path}: {}",
                answer.body
            );
        }
    }
}
