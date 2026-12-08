//! Embedded web UIs. Both pages are self-contained single files (CSS and
//! JS inline) so the daemon serves them with no asset pipeline or extra
//! dependency: `include_str!` bakes them into the binary, and there is no
//! filesystem path to get wrong at runtime.

use axum::response::Html;

/// Admin console (library, requests, review, health, profiles).
pub async fn admin_index() -> Html<&'static str> {
    Html(include_str!("../../../web/index.html"))
}

/// Jellyfin-backed user request portal.
pub async fn request_portal() -> Html<&'static str> {
    Html(include_str!("../../../web/request.html"))
}
