pub mod routes;

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use rusqlite::Connection;
use tokio::sync::Mutex;

use crate::jellyfin::JellyfinClient;
use crate::metadata::tmdb::TmdbClient;
use crate::metadata::tvdb::TvdbClient;
use crate::qbit::QbitClient;
use crate::scheduler::SearchCycleStats;
use crate::session::{PortalSession, SessionStore};

/// Name of the cookie carrying the portal session token.
pub const SESSION_COOKIE: &str = "breadarr_session";

/// A `tokio::sync::Mutex`, not `std::sync::Mutex`: several handlers (e.g.
/// review-queue approval) interleave synchronous DB calls with `.await`ed
/// qBittorrent/TVDB calls, and a sync `MutexGuard` can't be held across an
/// await point. This one can.
#[derive(Clone)]
pub struct AppState {
    pub conn: Arc<Mutex<Connection>>,
    pub tvdb: Option<Arc<TvdbClient>>,
    pub tmdb: Option<Arc<TmdbClient>>,
    pub qbit: Option<Arc<QbitClient>>,
    pub qbit_category: String,
    pub jellyfin: Option<Arc<JellyfinClient>>,
    /// Jellyfin-backed web portal logins, held in memory (see
    /// `crate::session`).
    pub sessions: Arc<SessionStore>,
    pub cycle_status: Arc<std::sync::Mutex<CycleStatus>>,
    pub config: breadarr_shared::Config,
    /// `None` when the background loop isn't running (qbit not
    /// configured): routes that need the search pipeline (manual
    /// "search now", the candidate picker) dispatch through this rather
    /// than running it inline, since that pipeline holds a `Connection`/
    /// `&dyn ReleaseSource` across `.await` points and is therefore
    /// `!Send`, which axum's `Handler` trait doesn't allow. Routing
    /// through the loop's own already-running instance also means these
    /// reuse its already-loaded title-matcher/sources for free.
    pub background_tx: Option<tokio::sync::mpsc::Sender<BackgroundRequest>>,
}

/// Who an authenticated request acts as. A bearer API token (the TUI, the
/// MCP server, scripts) is a full admin principal with no personal
/// identity; a portal session carries the Jellyfin user and whatever
/// admin rights Jellyfin/config granted them.
#[derive(Debug, Clone)]
pub enum Principal {
    Admin,
    User(PortalSession),
}

impl Principal {
    pub fn is_admin(&self) -> bool {
        match self {
            Principal::Admin => true,
            Principal::User(session) => session.is_admin,
        }
    }

    /// The Jellyfin username, when the request came from a portal session.
    pub fn username(&self) -> Option<&str> {
        match self {
            Principal::Admin => None,
            Principal::User(session) => Some(&session.username),
        }
    }

    /// Jellyfin's own user id, recorded alongside a portal-created request.
    pub fn jellyfin_user_id(&self) -> Option<&str> {
        match self {
            Principal::Admin => None,
            Principal::User(session) => session.jellyfin_user_id.as_deref(),
        }
    }

    /// Name recorded on admin decisions (`decided_by`).
    pub fn display_name(&self) -> String {
        self.username().unwrap_or("api-token").to_string()
    }
}

/// Everything an API handler needs the background loop to do on its
/// behalf, because the work involves `!Send` state (see `AppState::
/// background_tx`'s doc comment) that can't be run directly inside an
/// axum handler.
pub enum BackgroundRequest {
    SearchNow {
        media_item_id: i64,
        reply: tokio::sync::oneshot::Sender<anyhow::Result<SearchCycleStats>>,
    },
    FetchCandidates {
        media_item_id: i64,
        episode_id: Option<i64>,
        reply: tokio::sync::oneshot::Sender<
            anyhow::Result<Vec<breadarr_shared::dto::ReleaseCandidate>>,
        >,
    },
    GrabCandidate {
        media_item_id: i64,
        episode_id: Option<i64>,
        source_id: i64,
        raw_title: String,
        link: String,
        guid: String,
        reply: tokio::sync::oneshot::Sender<anyhow::Result<()>>,
    },
}

/// One record per completed grab/import cycle attempt: plain `std::sync::
/// Mutex` is fine here (unlike `conn`) since updates are a single field
/// write with no `.await` in between. Exists so a silently-stalled
/// background loop (e.g. every cycle erroring for hours) is visible from a
/// single `/health/detail` call instead of only in the journal.
#[derive(Clone, Default)]
pub struct CycleStatus {
    pub last_grab: Option<CycleRecord>,
    pub last_import: Option<CycleRecord>,
    pub last_search: Option<CycleRecord>,
    pub last_upgrade: Option<CycleRecord>,
    pub last_transcode: Option<CycleRecord>,
    /// Set once the search-driven loop's consecutive-failure backoff hits
    /// its ceiling; still ticking at max backoff underneath (self-healing
    /// if the source recovers), but worth a loud, easy-to-spot signal that
    /// something's wrong with 1337x/nyaa-search specifically.
    pub search_halted: bool,
}

#[derive(Clone)]
pub struct CycleRecord {
    pub at: chrono::DateTime<chrono::Utc>,
    pub ok: bool,
    pub detail: String,
}

/// Shared auth for every API route: a valid bearer token (admin), a valid
/// portal session cookie (Jellyfin user), or, when no token is configured at
/// all (loopback development), an implicit admin. Exact `/health` stays
/// public for monitoring.
///
/// Sessions are checked after the bearer token so scripts keep working even
/// when a browser cookie happens to be present, and so the expensive-ish
/// constant-time token comparison is the only thing an unauthenticated
/// remote request can make us do.
async fn require_auth(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    if req.uri().path() == "/health" {
        return next.run(req).await;
    }

    let bearer_ok = if state.config.daemon.api_token.is_empty() {
        false
    } else {
        req.headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .is_some_and(|token| constant_time_eq(token, &state.config.daemon.api_token))
    };
    if bearer_ok {
        req.extensions_mut().insert(Principal::Admin);
        return next.run(req).await;
    }

    if let Some(session) = session_from_headers(&state, req.headers()) {
        req.extensions_mut().insert(Principal::User(session));
        return next.run(req).await;
    }

    if state.config.daemon.api_token.is_empty() {
        // No auth configured: the existing loopback-only deployment
        // behavior, where any local process is trusted.
        req.extensions_mut().insert(Principal::Admin);
        return next.run(req).await;
    }

    (
        StatusCode::UNAUTHORIZED,
        "missing or invalid API token or session",
    )
        .into_response()
}

/// Reads the portal session cookie (if any) and resolves it against the
/// in-memory store. Unknown/expired tokens are simply absent.
pub fn session_from_headers(state: &AppState, headers: &HeaderMap) -> Option<PortalSession> {
    let token = cookie_value(headers, SESSION_COOKIE)?;
    state.sessions.get(&token)
}

/// Minimal `Cookie` header parser: only ever used for one cookie, so a full
/// cookie crate would be more dependency than this needs. Handles the
/// standard `a=1; b=2` shape and ignores attributes.
pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';')
        .filter_map(|part| part.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// `Set-Cookie` value for a portal login. `HttpOnly` keeps the token away
/// from page scripts, `SameSite=Lax` still allows top-level navigation but
/// blocks cross-site POSTs from riding the session.
pub fn session_cookie(token: &str, max_age_secs: u64, secure: bool) -> String {
    format!(
        "{SESSION_COOKIE}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age_secs}{}",
        if secure { "; Secure" } else { "" }
    )
}

pub fn expired_session_cookie(secure: bool) -> String {
    format!(
        "{SESSION_COOKIE}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0{}",
        if secure { "; Secure" } else { "" }
    )
}

/// Byte-wise `==` short-circuits on the first mismatching byte, making
/// comparison time a (weak, but real) signal of how many leading bytes of a
/// guessed token were correct: a classic timing oracle. This always walks
/// the longer input (padding the shorter against a dummy) and folds a
/// length mismatch into the accumulator so a length difference is not a
/// first-instruction return. Pair with `api_token.len() >= 16` in
/// `Config::validate` so a length-oracle of short guesses is useless.
fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let max = a.len().max(b.len());
    let mut acc = u8::from(a.len() != b.len());
    for i in 0..max {
        let x = *a.get(i).unwrap_or(&0);
        let y = *b.get(i).unwrap_or(&0);
        acc |= x ^ y;
    }
    acc == 0
}

pub fn router(state: AppState) -> Router {
    // Public: liveness, the two web UIs, and Jellyfin login itself (a login
    // route behind auth would be unreachable by definition).
    let public = Router::new()
        .route("/health", get(routes::health::health))
        .route("/", get(routes::web::admin_index))
        .route("/admin", get(routes::web::admin_index))
        .route("/request", get(routes::web::request_portal))
        .route("/request.html", get(routes::web::request_portal))
        .route("/portal/auth/login", post(routes::portal::login))
        .route("/portal/auth/logout", post(routes::portal::logout));

    let protected = Router::new()
        .route("/health/detail", get(routes::health::health_detail))
        .route("/media", get(routes::media::list).post(routes::media::add))
        .route("/library/roots", get(routes::media::library_roots))
        .route(
            "/media/:id",
            get(routes::media::detail).delete(routes::media::delete),
        )
        .route("/media/movie", post(routes::media::add_movie))
        .route("/media/:id/search", post(routes::media::search_now))
        .route(
            "/media/:id/candidates",
            get(routes::media::list_candidates).post(routes::media::grab_candidate),
        )
        .route(
            "/episode/:id/candidates",
            get(routes::media::list_episode_candidates).post(routes::media::grab_episode_candidate),
        )
        .route("/media/:id/monitor", post(routes::media::monitor))
        .route("/media/:id/unmonitor", post(routes::media::unmonitor))
        .route(
            "/media/:id/season/:season_number/monitor",
            post(routes::media::monitor_season),
        )
        .route(
            "/media/:id/season/:season_number/unmonitor",
            post(routes::media::unmonitor_season),
        )
        .route("/episode/:id/monitor", post(routes::media::monitor_episode))
        .route(
            "/episode/:id/unmonitor",
            post(routes::media::unmonitor_episode),
        )
        .route(
            "/episode/:id/file",
            axum::routing::delete(routes::media::delete_episode_file),
        )
        .route(
            "/media/:id/file",
            axum::routing::delete(routes::media::delete_movie_file),
        )
        .route("/releases", get(routes::releases::list))
        .route("/review", get(routes::review::list))
        .route("/review/:id/approve", post(routes::review::approve))
        .route("/review/:id/reject", post(routes::review::reject))
        .route("/search", get(routes::search::search))
        .route("/stuck", get(routes::stuck::stuck))
        .route("/calendar", get(routes::calendar::calendar))
        .route(
            "/library/health",
            get(routes::library_health::library_health),
        )
        .route("/quality-profiles", get(routes::quality_profiles::list))
        .route(
            "/quality-profiles/:id/weights",
            axum::routing::put(routes::quality_profiles::update_weights),
        )
        // Portal identity + catalog search (session-authenticated).
        .route("/portal/auth/me", get(routes::portal::me))
        .route("/portal/search", get(routes::portal::search_catalog))
        // User requests: the same endpoints serve the user portal (own
        // requests) and the admin UI (all requests) off the principal.
        .route(
            "/requests",
            get(routes::requests::list).post(routes::requests::create),
        )
        .route("/requests/feed", get(routes::requests::feed))
        .route("/requests/:id", get(routes::requests::detail))
        .route("/requests/:id/cancel", post(routes::requests::cancel))
        .route("/requests/:id/approve", post(routes::requests::approve))
        .route(
            "/requests/:id/disapprove",
            post(routes::requests::disapprove),
        )
        .layer(middleware::from_fn_with_state(state.clone(), require_auth));

    public.merge(protected).with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_eq_matches_identical_strings() {
        assert!(constant_time_eq("secret-token", "secret-token"));
    }

    #[test]
    fn constant_time_eq_rejects_different_strings_of_the_same_length() {
        assert!(!constant_time_eq("secret-token", "secret-toke1"));
    }

    #[test]
    fn constant_time_eq_rejects_different_lengths() {
        assert!(!constant_time_eq("short", "a-much-longer-token"));
    }

    #[test]
    fn constant_time_eq_treats_empty_strings_as_equal() {
        assert!(constant_time_eq("", ""));
    }

    #[test]
    fn cookie_value_finds_the_named_cookie() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            "other=1; breadarr_session=abc123; last=9".parse().unwrap(),
        );
        assert_eq!(
            cookie_value(&headers, SESSION_COOKIE).as_deref(),
            Some("abc123")
        );
        assert_eq!(cookie_value(&headers, "missing"), None);
    }

    #[test]
    fn cookie_value_ignores_an_empty_cookie() {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, "breadarr_session=".parse().unwrap());
        assert_eq!(cookie_value(&headers, SESSION_COOKIE), None);
    }

    #[test]
    fn session_cookie_sets_http_only_and_optional_secure() {
        let plain = session_cookie("tok", 60, false);
        assert!(plain.starts_with("breadarr_session=tok;"));
        assert!(plain.contains("HttpOnly"));
        assert!(plain.contains("SameSite=Lax"));
        assert!(plain.contains("Max-Age=60"));
        assert!(!plain.contains("Secure"));
        assert!(session_cookie("tok", 60, true).contains("Secure"));
        assert!(expired_session_cookie(false).contains("Max-Age=0"));
    }
}
