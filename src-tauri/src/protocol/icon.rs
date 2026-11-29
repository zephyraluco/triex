use std::sync::Arc;

use tauri::http::{header, Request, Response, StatusCode};
use tauri::{AppHandle, Manager, UriSchemeResponder};

use crate::platform::icon::extract_icon_png_bytes;
use crate::state::AppState;

/// Handles `icon://localhost/<icon_key>.png` requests on demand using an in-memory LRU cache,
/// extracting icons asynchronously on a blocking worker thread on cache miss (no disk icon files).
pub fn handle_icon_protocol(
    app: &AppHandle,
    request: Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    let raw_key = request
        .uri()
        .path()
        .trim_start_matches('/')
        .trim_end_matches(".png");

    // Only allow strict hexadecimal hash keys belonging to indexed items.
    if raw_key.is_empty()
        || raw_key.len() > 64
        || !raw_key.chars().all(|c| c.is_ascii_hexdigit())
    {
        responder.respond(not_found());
        return;
    }

    let state = app.state::<AppState>();

    // Fast path: serve immediately from the in-memory LRU cache without switching threads.
    if let Ok(mut cache) = state.icon_cache.lock()
        && let Some(bytes) = cache.get(raw_key)
    {
        responder.respond(png_response((*bytes).clone()));
        return;
    }

    let source = state
        .search
        .lock()
        .ok()
        .and_then(|engine| engine.get_icon_source(raw_key).map(str::to_owned));

    let Some(source) = source else {
        responder.respond(not_found());
        return;
    };

    let key = raw_key.to_owned();
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let extracted = tokio::task::spawn_blocking(move || extract_icon_png_bytes(&source))
            .await
            .ok()
            .flatten();

        match extracted {
            Some(bytes) => {
                let shared = Arc::new(bytes);
                if let Ok(mut cache) = app_handle.state::<AppState>().icon_cache.lock() {
                    cache.insert(key, Arc::clone(&shared));
                }
                responder.respond(png_response((*shared).clone()));
            }
            None => {
                responder.respond(not_found());
            }
        }
    });
}

fn png_response(bytes: Vec<u8>) -> Response<Vec<u8>> {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/png")
        .header(header::CACHE_CONTROL, "public, max-age=86400")
        .body(bytes)
        .unwrap_or_else(|_| not_found())
}

fn not_found() -> Response<Vec<u8>> {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .body(Vec::new())
        .unwrap_or_else(|_| Response::new(Vec::new()))
}
