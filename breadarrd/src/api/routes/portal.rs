//! Jellyfin-backed identity for the user portal: login/logout/me plus the
//! catalog search the "Discover & Request" view uses.
//!
//! Passwords are forwarded to Jellyfin once and never stored; what persists
//! (in memory only) is the verified username and admin flag behind an
//! opaque session cookie.

use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Extension;
use axum::Json;
use breadarr_shared::dto::{
    PortalCatalogResult, PortalLoginRequest, PortalLoginResponse, PortalSeasonSummary, PortalUser,
};
use serde::Deserialize;

use crate::api::{
    cookie_value, expired_session_cookie, session_cookie, AppState, Principal, SESSION_COOKIE,
};

fn unauthorized(msg: &str) -> (StatusCode, String) {
    (StatusCode::UNAUTHORIZED, msg.to_string())
}

/// `max_age` for the cookie derives from the same TTL the session store was
/// built with, so the browser and the server agree on when login expires.
fn cookie_max_age(state: &AppState) -> u64 {
    state.config.web.session_ttl_hours.saturating_mul(3600)
}

pub async fn login(
    State(state): State<AppState>,
    Json(req): Json<PortalLoginRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if !state.config.web.enabled {
        return Err((
            StatusCode::FORBIDDEN,
            "the user request portal is disabled".into(),
        ));
    }
    let Some(jellyfin) = &state.jellyfin else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "jellyfin.base_url is not configured; cannot sign in".into(),
        ));
    };
    let username = req.username.trim();
    if username.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "username is required".into()));
    }
    let throttle_key = username.to_ascii_lowercase();
    if let Err(retry_after) = state.login_throttle.check(&throttle_key) {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            format!(
                "too many failed sign-in attempts; retry in {} seconds",
                retry_after.as_secs().max(1)
            ),
        ));
    }

    let jellyfin_user = match jellyfin.authenticate_by_name(username, &req.password).await {
        Ok(user) => user,
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("invalid Jellyfin username or password") {
                state.login_throttle.record_failure(&throttle_key);
                // Fixed delay on top of the shared backoff: a cheap speed
                // bump against online guessing.
                tokio::time::sleep(std::time::Duration::from_millis(750)).await;
                return Err(unauthorized("invalid Jellyfin username or password"));
            }
            tracing::warn!(error = %msg, "jellyfin authentication failed");
            return Err((
                StatusCode::BAD_GATEWAY,
                "could not reach Jellyfin to verify the sign-in".into(),
            ));
        }
    };
    state.login_throttle.record_success(&throttle_key);

    let is_admin = jellyfin_user.is_administrator
        || state
            .config
            .web
            .admin_users
            .iter()
            .any(|u| u.eq_ignore_ascii_case(&jellyfin_user.name));

    let token = state.sessions.create(
        &jellyfin_user.name,
        Some(jellyfin_user.id.clone()),
        is_admin,
    );
    let mut headers = HeaderMap::new();
    headers.insert(
        header::SET_COOKIE,
        session_cookie(
            &token,
            cookie_max_age(&state),
            state.config.web.secure_cookies,
        )
        .parse()
        .expect("session cookie is ASCII"),
    );

    let user = PortalUser {
        username: jellyfin_user.name,
        is_admin,
        jellyfin_user_id: Some(jellyfin_user.id),
        watch_url: watch_url(&state),
    };
    Ok((headers, Json(PortalLoginResponse { user })))
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Some(token) = cookie_value(&headers, SESSION_COOKIE) {
        state.sessions.remove(&token);
    }
    let mut response_headers = HeaderMap::new();
    response_headers.insert(
        header::SET_COOKIE,
        expired_session_cookie(state.config.web.secure_cookies)
            .parse()
            .expect("clear-cookie header is ASCII"),
    );
    (response_headers, StatusCode::NO_CONTENT)
}

fn watch_url(state: &AppState) -> Option<String> {
    let url = reqwest::Url::parse(state.config.web.jellyfin_watch_url.as_deref()?).ok()?;
    (matches!(url.scheme(), "https" | "http")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.into())
}

pub async fn me(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Json<PortalUser> {
    match principal {
        Principal::Admin => Json(PortalUser {
            username: "api-token".into(),
            is_admin: true,
            jellyfin_user_id: None,
            watch_url: None,
        }),
        Principal::User(session) => {
            let mut user = session.user();
            user.watch_url = watch_url(&state);
            Json(user)
        }
    }
}

#[derive(Deserialize)]
pub struct PortalSearchParams {
    q: String,
    /// `series`, `movie`, or omitted/`all` for both (the portal searches
    /// both at once on purpose: one search box, no mode to get stranded in).
    #[serde(default)]
    kind: Option<String>,
}

/// TVDB/TMDB catalog search annotated with what breadarr already knows, so
/// the portal can show "In library" or an existing request instead of
/// letting a user file a duplicate.
pub async fn search_catalog(
    State(state): State<AppState>,
    Query(params): Query<PortalSearchParams>,
) -> Result<Json<Vec<PortalCatalogResult>>, (StatusCode, String)> {
    let q = params.q.trim();
    if q.is_empty() {
        return Ok(Json(Vec::new()));
    }
    let kind = params.kind.as_deref().unwrap_or("all");
    let want_series = kind == "all" || kind == "series";
    let want_movie = kind == "all" || kind == "movie";

    // Network calls happen before the DB lock is taken, and the two catalog
    // providers are queried one after the other rather than racing two
    // `&state` futures: the list is small and this keeps the error handling
    // (one provider failing must not hide the other's results) obvious.
    struct RawHit {
        external_id: String,
        kind: &'static str,
        title: String,
        year: Option<i64>,
        poster_url: Option<String>,
        overview: Option<String>,
    }
    let mut raw: Vec<RawHit> = Vec::new();
    if want_series {
        if let Some(tvdb) = &state.tvdb {
            match tvdb.search_series(q).await {
                Ok(hits) => raw.extend(hits.into_iter().map(|h| RawHit {
                    external_id: h.external_id,
                    kind: "series",
                    title: h.name,
                    year: h.year.map(i64::from),
                    poster_url: h.poster_url,
                    overview: h.overview,
                })),
                Err(e) => tracing::warn!(error = %e, "portal TVDB search failed"),
            }
        }
    }
    if want_movie {
        if let Some(tmdb) = &state.tmdb {
            match tmdb.search_movie(q).await {
                Ok(hits) => raw.extend(hits.into_iter().map(|h| RawHit {
                    external_id: h.external_id,
                    kind: "movie",
                    title: h.title,
                    year: h.year.map(i64::from),
                    poster_url: h.poster_url,
                    overview: h.overview,
                })),
                Err(e) => tracing::warn!(error = %e, "portal TMDB search failed"),
            }
        }
    }

    let conn = state.conn.lock().await;
    let mut out = Vec::with_capacity(raw.len());
    for RawHit {
        external_id,
        kind: item_kind,
        title,
        year,
        poster_url,
        overview,
    } in raw
    {
        let id_column = if item_kind == "series" {
            "tvdb_id"
        } else {
            "tmdb_id"
        };
        let in_library: Option<i64> = external_id.parse::<i64>().ok().and_then(|numeric| {
            conn.query_row(
                &format!("SELECT id FROM media_item WHERE {id_column} = ?1 LIMIT 1"),
                rusqlite::params![numeric],
                |row| row.get(0),
            )
            .ok()
        });
        let request_status: Option<String> = conn
            .query_row(
                "SELECT status FROM media_request
                 WHERE external_id = ?1 AND kind = ?2
                 ORDER BY id DESC LIMIT 1",
                rusqlite::params![external_id, item_kind],
                |row| row.get(0),
            )
            .ok();
        out.push(PortalCatalogResult {
            kind: item_kind.to_string(),
            external_id,
            title,
            year,
            poster_url,
            overview,
            in_library: in_library.is_some(),
            request_status,
        });
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
pub struct PortalSeasonsParams {
    tvdb_id: String,
}

/// Groups a TVDB episode list into regular seasons with episode counts and
/// aired date ranges. Season 0 holds specials, which the request flow
/// cannot select (series requests start at season 1), so it is excluded.
fn season_summaries(episodes: &[crate::metadata::EpisodeInfo]) -> Vec<PortalSeasonSummary> {
    use std::collections::BTreeMap;
    #[derive(Default)]
    struct Acc {
        episode_count: i64,
        first_air_date: Option<String>,
        latest_air_date: Option<String>,
    }
    let mut by_season: BTreeMap<i64, Acc> = BTreeMap::new();
    for episode in episodes {
        if episode.season_number == 0 {
            continue;
        }
        let acc = by_season
            .entry(i64::from(episode.season_number))
            .or_default();
        acc.episode_count += 1;
        if let Some(date) = episode
            .air_date
            .as_deref()
            .map(str::trim)
            .filter(|date| !date.is_empty())
        {
            let replace_first = acc
                .first_air_date
                .as_deref()
                .is_none_or(|current| date < current);
            if replace_first {
                acc.first_air_date = Some(date.to_string());
            }
            let replace_latest = acc
                .latest_air_date
                .as_deref()
                .is_none_or(|current| date > current);
            if replace_latest {
                acc.latest_air_date = Some(date.to_string());
            }
        }
    }
    by_season
        .into_iter()
        .map(|(season_number, acc)| PortalSeasonSummary {
            season_number,
            episode_count: acc.episode_count,
            first_air_date: acc.first_air_date,
            latest_air_date: acc.latest_air_date,
        })
        .collect()
}

/// Regular seasons that actually exist for one TVDB series, for the
/// portal request modal. Errors are reported plainly so the picker can
/// show why submission is blocked instead of falling back to a bare
/// season number.
pub async fn seasons(
    State(state): State<AppState>,
    Query(params): Query<PortalSeasonsParams>,
) -> Result<Json<Vec<PortalSeasonSummary>>, (StatusCode, String)> {
    let tvdb_id = params.tvdb_id.trim();
    let valid_id = !tvdb_id.is_empty()
        && tvdb_id.chars().all(|c| c.is_ascii_digit())
        && tvdb_id.parse::<i64>().is_ok_and(|id| id > 0);
    if !valid_id {
        return Err((
            StatusCode::BAD_REQUEST,
            "tvdb_id must be a positive numeric id".into(),
        ));
    }
    let Some(tvdb) = &state.tvdb else {
        return Err((
            StatusCode::PRECONDITION_FAILED,
            "tvdb.api_key is not configured".into(),
        ));
    };
    let episodes = tvdb.episodes(tvdb_id).await.map_err(|e| {
        tracing::warn!(error = %e, tvdb_id, "portal seasons fetch failed");
        (
            StatusCode::BAD_GATEWAY,
            "could not fetch series seasons from TVDB".to_string(),
        )
    })?;
    Ok(Json(season_summaries(&episodes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn episode(season: u32, air_date: Option<&str>) -> crate::metadata::EpisodeInfo {
        crate::metadata::EpisodeInfo {
            season_number: season,
            episode_number: 1,
            absolute_number: None,
            title: None,
            air_date: air_date.map(str::to_string),
        }
    }

    #[test]
    fn season_summaries_group_counts_dates_and_skip_specials() {
        let summaries = season_summaries(&[
            episode(0, Some("2024-01-01")),
            episode(2, Some("2023-03-01")),
            episode(1, Some("2020-01-08")),
            episode(1, Some("2020-01-01")),
            episode(2, None),
            episode(2, Some("2023-01-01")),
        ]);
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[0].season_number, 1);
        assert_eq!(summaries[0].episode_count, 2);
        assert_eq!(summaries[0].first_air_date.as_deref(), Some("2020-01-01"));
        assert_eq!(summaries[0].latest_air_date.as_deref(), Some("2020-01-08"));
        assert_eq!(summaries[1].season_number, 2);
        assert_eq!(summaries[1].episode_count, 3);
        assert_eq!(summaries[1].first_air_date.as_deref(), Some("2023-01-01"));
        assert_eq!(summaries[1].latest_air_date.as_deref(), Some("2023-03-01"));
    }
}
