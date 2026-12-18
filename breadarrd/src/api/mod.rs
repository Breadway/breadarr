pub mod routes;

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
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
use crate::session::{LoginThrottle, PortalSession, SessionStore};

/// Name of the cookie carrying the portal session token.
pub const SESSION_COOKIE: &str = "breadarr_session";

/// Cookie name for this deployment. With `Secure` available the `__Host-`
/// prefix adds browser-enforced constraints (Secure, Path=/, no Domain), so a
/// sibling subdomain cannot set or shadow it.
pub fn session_cookie_name(secure: bool) -> &'static str {
    if secure {
        "__Host-breadarr_session"
    } else {
        SESSION_COOKIE
    }
}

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
    /// Failed-login backoff shared by every portal login attempt.
    pub login_throttle: Arc<LoginThrottle>,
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
        override_gate: bool,
        rejected_reason: Option<String>,
        seeders: Option<u32>,
        size_bytes: Option<u64>,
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

/// Resolves who a request acts as, in precedence order:
///
/// 1. a valid bearer API token: full admin (TUI, MCP, scripts),
/// 2. a valid portal session: that Jellyfin user, only while the portal is
///    enabled in config,
/// 3. when no token is configured at all: an implicit admin, but only for
///    direct requests. A request carrying proxy headers is never trusted
///    this way, so a Caddy-on-loopback deployment cannot silently turn every
///    remote visitor into an admin.
///
/// Sessions are checked after the bearer token so scripts keep working even
/// when a browser cookie happens to be present.
pub fn resolve_principal(state: &AppState, headers: &HeaderMap) -> Option<Principal> {
    let bearer_ok = if state.config.daemon.api_token.is_empty() {
        false
    } else {
        headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .is_some_and(|token| constant_time_eq(token, &state.config.daemon.api_token))
    };
    if bearer_ok {
        return Some(Principal::Admin);
    }

    if state.config.web.enabled {
        if let Some(session) = session_from_headers(state, headers) {
            return Some(Principal::User(session));
        }
    }

    if state.config.daemon.api_token.is_empty()
        && !state.config.web.enabled
        && !has_forwarded_headers(headers)
    {
        // No auth configured, the portal is off, and nothing indicates a
        // reverse proxy in front: the original loopback-only deployment
        // behavior. With the web UI enabled we deliberately do NOT grant
        // this, even on loopback: a proxy, port-forward or header-stripping
        // intermediary would otherwise hand every visitor an admin.
        return Some(Principal::Admin);
    }
    None
}

/// Any header a reverse proxy adds to a forwarded request. Their presence
/// means the peer we see (often loopback) is not the real client, so the
/// implicit-admin shortcut must not apply.
fn has_forwarded_headers(headers: &HeaderMap) -> bool {
    [
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-host",
        "x-forwarded-proto",
        "x-real-ip",
        "x-client-ip",
    ]
    .iter()
    .any(|name| headers.contains_key(*name))
}

/// Auth for routes a plain Jellyfin household member may use: their own
/// requests, the catalog search, and their identity.
async fn require_auth(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    if req.uri().path() == "/health" {
        return next.run(req).await;
    }
    match resolve_principal(&state, req.headers()) {
        Some(principal) => {
            req.extensions_mut().insert(principal);
            next.run(req).await
        }
        None => (
            StatusCode::UNAUTHORIZED,
            "missing or invalid API token or session",
        )
            .into_response(),
    }
}

/// Auth for the operational API (and the admin console's fetch calls):
/// bearer token or an *admin* portal session. A non-admin session gets 403,
/// never access, so a household login cannot delete files or grab releases.
async fn require_admin_auth(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    if req.uri().path() == "/health" {
        return next.run(req).await;
    }
    match resolve_principal(&state, req.headers()) {
        Some(principal) if principal.is_admin() => {
            req.extensions_mut().insert(principal);
            next.run(req).await
        }
        Some(_) => (StatusCode::FORBIDDEN, "administrator access required").into_response(),
        None => (
            StatusCode::UNAUTHORIZED,
            "missing or invalid API token or session",
        )
            .into_response(),
    }
}

/// Authenticated responses must never land in a shared browser or proxy
/// cache: request lists and identities change constantly.
async fn no_store(req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Reads the portal session cookie (if any) and resolves it against the
/// in-memory store. Unknown/expired tokens are simply absent.
pub fn session_from_headers(state: &AppState, headers: &HeaderMap) -> Option<PortalSession> {
    // Prefer the configured name; fall back to the legacy name so an
    // existing session survives enabling Secure cookies.
    let token = cookie_value(
        headers,
        session_cookie_name(state.config.web.secure_cookies),
    )
    .or_else(|| cookie_value(headers, SESSION_COOKIE))?;
    state.sessions.get(&token)
}

/// Minimal `Cookie` header parser: only ever used for one cookie, so a full
/// cookie crate would be more dependency than this needs. Handles the
/// standard `a=1; b=2` shape and ignores attributes. A duplicated cookie name
/// is treated as absent rather than first-wins: otherwise a sibling
/// subdomain could shadow or fixate the session cookie.
pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    let mut found: Option<String> = None;
    for (key, value) in raw.split(';').filter_map(|part| part.trim().split_once('=')) {
        if key != name {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(value.trim().to_string());
    }
    found.filter(|value| !value.is_empty())
}

/// `Set-Cookie` value for a portal login. `HttpOnly` keeps the token away
/// from page scripts, `SameSite=Lax` still allows top-level navigation but
/// blocks cross-site POSTs from riding the session.
pub fn session_cookie(token: &str, max_age_secs: u64, secure: bool) -> String {
    format!(
        "{}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age_secs}{}",
        session_cookie_name(secure),
        if secure { "; Secure" } else { "" }
    )
}

pub fn expired_session_cookie(secure: bool) -> String {
    format!(
        "{}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0{}",
        session_cookie_name(secure),
        if secure { "; Secure" } else { "" }
    )
}

/// Baseline browser headers for every response. The two UIs are
/// self-contained files with inline script and inline handlers, so the CSP
/// has to allow inline script; it still blocks framing, external script,
/// external form targets and plugin content.
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; \
script-src 'self' 'unsafe-inline'; \
style-src 'self' 'unsafe-inline'; \
font-src 'self'; \
img-src 'self' data: https://image.tmdb.org https://artworks.thetvdb.com https://thetvdb.com; media-src 'self' blob:; connect-src 'self'; \
frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

async fn security_headers(req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    headers.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static(CONTENT_SECURITY_POLICY),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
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
        .route("/", get(routes::web::request_portal))
        .route("/admin", get(routes::web::admin_index))
        .route("/request", get(routes::web::request_portal))
        .route("/request.html", get(routes::web::request_portal))
        .route(
            "/web/fonts/varela-round-latin.woff2",
            get(routes::web::varela_round_latin),
        )
        .route(
            "/web/fonts/varela-round-latin-ext.woff2",
            get(routes::web::varela_round_latin_ext),
        )
        .route(
            "/web/fonts/jetbrains-mono-latin.woff2",
            get(routes::web::jetbrains_mono_latin),
        )
        .route(
            "/web/fonts/jetbrains-mono-latin-ext.woff2",
            get(routes::web::jetbrains_mono_latin_ext),
        )
        .route("/portal/auth/login", post(routes::portal::login))
        .route("/portal/auth/logout", post(routes::portal::logout));

    // What a plain Jellyfin household member may do: their own identity,
    // catalog search, and their own requests. Ownership/admin checks inside
    // the request handlers still apply on top of this.
    let user_api = Router::new()
        .route("/portal/auth/me", get(routes::portal::me))
        .route("/portal/search", get(routes::portal::search_catalog))
        .route("/portal/seasons", get(routes::portal::seasons))
        .route(
            "/requests",
            get(routes::requests::list).post(routes::requests::create),
        )
        .route("/requests/feed", get(routes::requests::feed))
        .route("/requests/:id", get(routes::requests::detail))
        .route("/requests/:id/cancel", post(routes::requests::cancel))
        .layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .layer(middleware::from_fn(no_store));

    // Everything operational: the TUI/MCP surface plus admin request
    // decisions. A non-admin portal session must never reach these (file
    // deletion, grabs, library mutation), so they get their own admin gate
    // rather than sharing the user middleware.
    let admin_api = Router::new()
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
        .route("/requests/:id/approve", post(routes::requests::approve))
        .route(
            "/requests/:id/disapprove",
            post(routes::requests::disapprove),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_admin_auth,
        ))
        .layer(middleware::from_fn(no_store));

    public
        .merge(user_api)
        .merge(admin_api)
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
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
    fn secure_session_cookie_uses_the_host_prefix() {
        assert_eq!(session_cookie_name(false), SESSION_COOKIE);
        assert_eq!(session_cookie_name(true), "__Host-breadarr_session");
        let cookie = session_cookie("tok", 60, true);
        assert!(cookie.starts_with("__Host-breadarr_session=tok;"));
        assert!(cookie.contains("; Secure"));
        assert!(cookie.contains("Path=/"));
        assert!(!cookie.contains("Domain="));
    }

    #[test]
    fn security_policy_forbids_framing_and_external_script() {
        assert!(CONTENT_SECURITY_POLICY.contains("frame-ancestors 'none'"));
        assert!(CONTENT_SECURITY_POLICY.contains("default-src 'self'"));
        assert!(CONTENT_SECURITY_POLICY.contains("font-src 'self';"));
        assert!(!CONTENT_SECURITY_POLICY.contains("fonts.googleapis.com"));
        assert!(!CONTENT_SECURITY_POLICY.contains("fonts.gstatic.com"));
        assert!(!CONTENT_SECURITY_POLICY.contains("script-src *"));
        assert!(CONTENT_SECURITY_POLICY.contains("https://image.tmdb.org https://artworks.thetvdb.com"));
        assert!(!CONTENT_SECURITY_POLICY.contains("data: https:;"));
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

    #[test]
    fn cookie_value_refuses_a_duplicated_cookie_name() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            "breadarr_session=first; breadarr_session=second".parse().unwrap(),
        );
        assert_eq!(cookie_value(&headers, SESSION_COOKIE), None);
    }

    fn test_state(api_token: &str, web_enabled: bool) -> AppState {
        let conn = Connection::open_in_memory().unwrap();
        crate::db::init(&conn).unwrap();
        let mut config = breadarr_shared::Config::default();
        config.daemon.api_token = api_token.to_string();
        config.web.enabled = web_enabled;
        AppState {
            conn: Arc::new(Mutex::new(conn)),
            tvdb: None,
            tmdb: None,
            qbit: None,
            qbit_category: "breadarr".to_string(),
            jellyfin: None,
            sessions: Arc::new(SessionStore::new(std::time::Duration::from_secs(60))),
            login_throttle: Arc::new(LoginThrottle::new()),
            cycle_status: Arc::new(std::sync::Mutex::new(CycleStatus::default())),
            config,
            background_tx: None,
        }
    }

    #[test]
    fn implicit_admin_requires_portal_off_and_no_proxy_headers() {
        let state = test_state("", false);
        let mut headers = HeaderMap::new();
        assert!(matches!(
            resolve_principal(&state, &headers),
            Some(Principal::Admin)
        ));
        headers.insert("x-forwarded-for", "203.0.113.5".parse().unwrap());
        assert!(resolve_principal(&state, &headers).is_none());
    }

    #[test]
    fn enabling_the_web_portal_disables_implicit_admin() {
        // Even on loopback with no proxy headers: the web UI invites
        // proxying, so an empty token must not mean "everyone is admin".
        let state = test_state("", true);
        assert!(resolve_principal(&state, &HeaderMap::new()).is_none());
    }

    #[test]
    fn a_non_admin_session_resolves_as_a_user_principal() {
        let state = test_state("0123456789abcdef", true);
        let token = state.sessions.create("maya", Some("jf-1".into()), false);
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            format!("{SESSION_COOKIE}={token}").parse().unwrap(),
        );
        match resolve_principal(&state, &headers) {
            Some(Principal::User(session)) => {
                assert_eq!(session.username, "maya");
                assert!(!session.is_admin);
            }
            other => panic!("expected a user principal, got {other:?}"),
        }
    }

    #[test]
    fn sessions_are_ignored_when_the_portal_is_disabled() {
        let state = test_state("0123456789abcdef", false);
        let token = state.sessions.create("maya", None, false);
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            format!("{SESSION_COOKIE}={token}").parse().unwrap(),
        );
        assert!(resolve_principal(&state, &headers).is_none());
    }

    /// Route-level regression tests for the privilege split: a household
    /// Jellyfin session must never reach the operational API, while a bearer
    /// token still must.
    mod route_auth {
        use super::*;
        use axum::body::Body;
        use axum::http::Request as HttpRequest;
        use tower::ServiceExt;

        fn request(
            method: &str,
            uri: &str,
            cookie: Option<&str>,
            bearer: Option<&str>,
            forwarded: bool,
        ) -> HttpRequest<Body> {
            let mut builder = HttpRequest::builder().method(method).uri(uri);
            if let Some(cookie) = cookie {
                builder = builder.header(header::COOKIE, cookie);
            }
            if let Some(token) = bearer {
                builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
            if forwarded {
                builder = builder.header("x-forwarded-for", "203.0.113.9");
            }
            builder.body(Body::empty()).unwrap()
        }

        async fn status(state: AppState, req: HttpRequest<Body>) -> StatusCode {
            router(state).oneshot(req).await.unwrap().status()
        }

        #[tokio::test]
        async fn library_completeness_uses_monitored_episodes_and_movie_file_rows() {
            let state = test_state("", false);
            state.conn.lock().await.execute_batch(
                "INSERT INTO media_item (id, kind, title, monitored, quality_profile_id, root_folder) VALUES
                    (1, 'series', 'Series', 1, 1, '/example/series'),
                    (2, 'movie', 'Film missing', 1, 2, '/example/movies'),
                    (3, 'movie', 'Film present', 1, 2, '/example/movies');
                 INSERT INTO episode (media_item_id, season_number, episode_number, monitored, has_file) VALUES
                    (1, 0, 1, 0, 0), (1, 1, 1, 1, 0), (1, 1, 2, 1, 1);
                 INSERT INTO episode_file (media_item_id, path, size_bytes) VALUES
                    (3, '/example/movies/film.mkv', 100);",
            ).unwrap();
            let list = router(state.clone())
                .oneshot(request("GET", "/media", None, None, false))
                .await
                .unwrap();
            assert_eq!(list.status(), StatusCode::OK);
            let body = axum::body::to_bytes(list.into_body(), 8192).await.unwrap();
            let items: Vec<breadarr_shared::dto::MediaItemSummary> =
                serde_json::from_slice(&body).unwrap();
            let series = items.iter().find(|m| m.id == 1).unwrap();
            assert_eq!(series.episode_count, 3);
            assert_eq!(series.monitored_episode_count, Some(2));
            assert_eq!(series.missing_count, 1);
            assert_eq!(series.movie_has_file, None);
            for (id, present) in [(2, false), (3, true)] {
                let film = items.iter().find(|m| m.id == id).unwrap();
                assert_eq!(film.movie_has_file, Some(present));
                assert_eq!(film.monitored_episode_count, None);
                let detail = router(state.clone())
                    .oneshot(request("GET", &format!("/media/{id}"), None, None, false))
                    .await
                    .unwrap();
                assert_eq!(detail.status(), StatusCode::OK);
                let body = axum::body::to_bytes(detail.into_body(), 8192)
                    .await
                    .unwrap();
                let film: breadarr_shared::dto::MediaItemDetail =
                    serde_json::from_slice(&body).unwrap();
                assert_eq!(film.movie_has_file, Some(present));
                assert!(film.episodes.is_empty());
            }
        }

        #[tokio::test]
        async fn a_non_admin_session_cannot_reach_admin_routes() {
            let state = test_state("0123456789abcdef", true);
            let token = state.sessions.create("maya", None, false);
            let cookie = format!("{SESSION_COOKIE}={token}");

            // Destructive file delete.
            assert_eq!(
                status(
                    state.clone(),
                    request("DELETE", "/media/1/file", Some(&cookie), None, false)
                )
                .await,
                StatusCode::FORBIDDEN
            );
            // Read-only operational data.
            assert_eq!(
                status(
                    state.clone(),
                    request("GET", "/health/detail", Some(&cookie), None, false)
                )
                .await,
                StatusCode::FORBIDDEN
            );
            // Approving a request.
            assert_eq!(
                status(
                    state.clone(),
                    request("POST", "/requests/1/approve", Some(&cookie), None, false)
                )
                .await,
                StatusCode::FORBIDDEN
            );
            // Their own request list is still allowed.
            assert_eq!(
                status(state, request("GET", "/requests", Some(&cookie), None, false)).await,
                StatusCode::OK
            );
        }

        #[tokio::test]
        async fn a_bearer_token_still_reaches_admin_routes() {
            let state = test_state("0123456789abcdef", true);
            assert_eq!(
                status(
                    state.clone(),
                    request("GET", "/media", None, Some("0123456789abcdef"), false)
                )
                .await,
                StatusCode::OK
            );
            assert_eq!(
                status(
                    state,
                    request("GET", "/media", None, Some("wrong-token-000000"), false)
                )
                .await,
                StatusCode::UNAUTHORIZED
            );
        }

        #[tokio::test]
        async fn proxy_headers_block_implicit_admin() {
            let state = test_state("", false);
            assert_eq!(
                status(
                    state.clone(),
                    request("GET", "/media", None, None, false)
                )
                .await,
                StatusCode::OK
            );
            assert_eq!(
                status(state, request("GET", "/media", None, None, true)).await,
                StatusCode::UNAUTHORIZED
            );
        }

        #[tokio::test]
        async fn enabling_the_portal_requires_a_token() {
            let state = test_state("", true);
            assert_eq!(
                status(state, request("GET", "/media", None, None, false)).await,
                StatusCode::UNAUTHORIZED
            );
        }

        #[tokio::test]
        async fn sessions_do_not_work_when_the_portal_is_disabled() {
            let state = test_state("0123456789abcdef", false);
            let token = state.sessions.create("maya", None, false);
            let cookie = format!("{SESSION_COOKIE}={token}");
            assert_eq!(
                status(state, request("GET", "/requests", Some(&cookie), None, false)).await,
                StatusCode::UNAUTHORIZED
            );
        }

        /// ARR-49 contract: a household session listing requests must not
        /// receive the raw release title, its internal score, or the raw
        /// download state, while an admin bearer token still does.
        #[tokio::test]
        async fn household_request_list_hides_release_internals() {
            let state = test_state("0123456789abcdef", true);
            {
                let conn = state.conn.lock().await;
                conn.execute(
                    "INSERT INTO source (name, kind, base_url)
                     VALUES ('test-source', 'rss', 'https://example.invalid')",
                    [],
                )
                .unwrap();
                let source_id = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO media_item (kind, title, tmdb_id, monitored, quality_profile_id, root_folder)
                     VALUES ('movie', 'Film', 222, 1, 2, '/tmp')",
                    [],
                )
                .unwrap();
                let media_id = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO release (media_item_id, raw_title, source_id, guid, score, status, grabbed_at)
                     VALUES (?1, 'Secret.Release.Title.1080p.WEB', ?2, 'guid-1', 97.25, 'upgraded', '2026-12-15 09:31:00')",
                    rusqlite::params![media_id, source_id],
                )
                .unwrap();
                let release_id = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO media_request (username, kind, external_id, title, scope, status, media_item_id, release_id, created_at, updated_at)
                     VALUES ('maya', 'movie', '222', 'Film', 'Movie', 'downloading', ?1, ?2, '2026-12-15 09:31:00', '2026-12-15 09:31:00')",
                    rusqlite::params![media_id, release_id],
                )
                .unwrap();
            }

            async fn body_text(state: AppState, req: HttpRequest<Body>) -> String {
                let response = router(state).oneshot(req).await.unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                String::from_utf8(bytes.to_vec()).unwrap()
            }

            let token = state.sessions.create("maya", None, false);
            let cookie = format!("{SESSION_COOKIE}={token}");
            for uri in ["/requests", "/requests/feed", "/requests/1"] {
                let body = body_text(
                    state.clone(),
                    request("GET", uri, Some(&cookie), None, false),
                )
                .await;
                assert!(
                    !body.contains("Secret.Release.Title"),
                    "household {uri} leaked the raw release title: {body}"
                );
                assert!(
                    !body.contains("97.25"),
                    "household {uri} leaked the release score: {body}"
                );
                assert!(
                    !body.contains("\"upgraded\""),
                    "household {uri} leaked the raw download state: {body}"
                );
                assert!(
                    body.contains("\"release_raw_title\":null"),
                    "household {uri} should carry a null release title: {body}"
                );
                assert!(
                    body.contains("\"release_score\":null"),
                    "household {uri} should carry a null release score: {body}"
                );
            }

            let admin_body = body_text(
                state.clone(),
                request("GET", "/requests", None, Some("0123456789abcdef"), false),
            )
            .await;
            assert!(
                admin_body.contains("Secret.Release.Title"),
                "admin list should keep the raw release title: {admin_body}"
            );
            assert!(
                admin_body.contains("97.25"),
                "admin list should keep the release score: {admin_body}"
            );
            assert!(
                admin_body.contains("\"upgraded\""),
                "admin list should keep the raw download state: {admin_body}"
            );
        }
    }
}
