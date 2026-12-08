//! HTTP surface for media requests, shared by the user portal and the admin
//! console. Authorization comes from the `Principal` inserted by the auth
//! middleware: admins see and decide everything, a Jellyfin user sees their
//! own requests and can only create/cancel them.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Extension;
use axum::Json;
use breadarr_shared::dto::{CreateMediaRequest, DisapproveMediaRequest, MediaRequestSummary};
use breadarr_shared::item_root_folder;

use crate::api::{AppState, BackgroundRequest, Principal};
use crate::metadata;
use crate::qbit::TorrentInfo;
use crate::requests as request_store;

fn internal<E: std::fmt::Display>(e: E) -> (StatusCode, String) {
    // Log the real error (SQL, paths, anyhow chain) server-side; clients get
    // a generic message instead of internal detail.
    tracing::error!(error = %e, "request API error");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal error".to_string(),
    )
}

/// Rejects malformed catalog fields up front so the store never has to
/// classify its own errors, and normalizes what the client sent: the server
/// owns `scope` (derived from `season_number`) rather than trusting display
/// text from the browser.
fn normalize_create(
    mut req: CreateMediaRequest,
) -> Result<CreateMediaRequest, (StatusCode, String)> {
    let bad = |msg: &str| (StatusCode::BAD_REQUEST, msg.to_string());
    req.kind = req.kind.trim().to_ascii_lowercase();
    if req.kind != "series" && req.kind != "movie" {
        return Err(bad("kind must be series or movie"));
    }
    req.external_id = req.external_id.trim().to_string();
    if req.external_id.is_empty()
        || req.external_id.len() > 32
        || !req.external_id.chars().all(|c| c.is_ascii_digit())
    {
        return Err(bad("external_id must be a numeric TVDB/TMDB id"));
    }
    req.title = req.title.trim().to_string();
    let title_len = req.title.chars().count();
    if title_len == 0 || title_len > 200 {
        return Err(bad("title must be 1-200 characters"));
    }
    if let Some(year) = req.year {
        if !(1900..=2100).contains(&year) {
            return Err(bad("year must be between 1900 and 2100"));
        }
    }
    req.note = req
        .note
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty());
    if req.note.as_deref().is_some_and(|n| n.chars().count() > 1000) {
        return Err(bad("note must be at most 1000 characters"));
    }
    if req.kind == "movie" {
        req.season_number = None;
    }
    if let Some(season) = req.season_number {
        if !(1..=1000).contains(&season) {
            return Err(bad("season_number must be between 1 and 1000"));
        }
    }
    req.scope = match (req.kind.as_str(), req.season_number) {
        ("movie", _) => "Movie".to_string(),
        (_, Some(season)) => format!("Season {season}"),
        _ => "All seasons".to_string(),
    };
    Ok(req)
}

pub async fn create(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<CreateMediaRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, String)> {
    let req = normalize_create(req)?;
    let conn = state.conn.lock().await;
    let outcome = request_store::create_request(
        &conn,
        &principal.display_name(),
        principal.jellyfin_user_id(),
        &req,
    );
    match outcome {
        Ok(request_store::CreateRequestOutcome::Created(id)) => {
            Ok((StatusCode::CREATED, Json(serde_json::json!({ "id": id }))))
        }
        Ok(request_store::CreateRequestOutcome::DuplicateActive(id)) => Err((
            StatusCode::CONFLICT,
            format!("a request for this title is already open (id {id})"),
        )),
        Ok(request_store::CreateRequestOutcome::InLibrary(id)) => Err((
            StatusCode::CONFLICT,
            format!("this title is already in the library (media_item {id})"),
        )),
        Err(e) => Err(internal(e)),
    }
}

fn not_found(id: i64) -> (StatusCode, String) {
    (StatusCode::NOT_FOUND, format!("no media_request {id}"))
}

fn require_admin(principal: &Principal) -> Result<(), (StatusCode, String)> {
    if principal.is_admin() {
        Ok(())
    } else {
        Err((
            StatusCode::FORBIDDEN,
            "administrator access required".into(),
        ))
    }
}

/// qBittorrent's current torrent list, read once per API call and shared
/// across every request row. Best-effort: a qBittorrent outage must not make
/// the request list unavailable, it just hides live speeds.
async fn torrent_snapshot(state: &AppState) -> Vec<TorrentInfo> {
    match &state.qbit {
        Some(qbit) => match qbit.list_torrents(Some(&state.qbit_category)).await {
            Ok(torrents) => torrents,
            Err(e) => {
                tracing::warn!(error = %e, "could not read qBittorrent torrents for request status");
                Vec::new()
            }
        },
        None => Vec::new(),
    }
}

async fn summaries_for(
    state: &AppState,
    username: Option<&str>,
) -> Result<Vec<MediaRequestSummary>, (StatusCode, String)> {
    let torrents = torrent_snapshot(state).await;
    let conn = state.conn.lock().await;
    let rows = request_store::list_requests(&conn, username).map_err(internal)?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        // Persist lifecycle transitions (grabbed, imported) before reading
        // the row back, so the summary reflects the library, not a stale
        // status written at approval time.
        request_store::refresh_lifecycle(&conn, row.id).map_err(internal)?;
        let fresh = request_store::get_request(&conn, row.id)
            .map_err(internal)?
            .unwrap_or(row);
        out.push(request_store::to_summary(&conn, &fresh, &torrents).map_err(internal)?);
    }
    Ok(out)
}

/// Admin gets everyone's requests; a signed-in Jellyfin user gets only
/// their own.
pub async fn list(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Vec<MediaRequestSummary>>, (StatusCode, String)> {
    let username = if principal.is_admin() {
        None
    } else {
        principal.username()
    };
    Ok(Json(summaries_for(&state, username).await?))
}

/// Read-only household activity feed: every request, for any signed-in user,
/// so people can see what's already been asked for (the portal uses this to
/// avoid duplicate requests). Summaries carry no password material and the
/// admin note is the only free text from outside the requester.
pub async fn feed(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Vec<MediaRequestSummary>>, (StatusCode, String)> {
    let mut summaries = summaries_for(&state, None).await?;
    if !principal.is_admin() {
        // Disapproval reasons are admin-to-requester text, not household
        // reading: only the requester keeps their own note.
        for summary in &mut summaries {
            if Some(summary.username.as_str()) != principal.username() {
                summary.admin_note = None;
            }
        }
    }
    Ok(Json(summaries))
}

pub async fn detail(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<i64>,
) -> Result<Json<MediaRequestSummary>, (StatusCode, String)> {
    let torrents = torrent_snapshot(&state).await;
    let conn = state.conn.lock().await;
    let row = request_store::get_request(&conn, id)
        .map_err(internal)?
        .ok_or_else(|| not_found(id))?;
    if !principal.is_admin() && Some(row.username.as_str()) != principal.username() {
        // 404, not 403: a non-owner must not learn that an id exists.
        return Err(not_found(id));
    }
    request_store::refresh_lifecycle(&conn, id).map_err(internal)?;
    let fresh = request_store::get_request(&conn, id)
        .map_err(internal)?
        .unwrap_or(row);
    Ok(Json(
        request_store::to_summary(&conn, &fresh, &torrents).map_err(internal)?,
    ))
}

pub async fn cancel(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<i64>,
) -> Result<StatusCode, (StatusCode, String)> {
    let Some(username) = principal.username() else {
        return Err((
            StatusCode::FORBIDDEN,
            "sign in with a Jellyfin account to manage your requests".into(),
        ));
    };
    let conn = state.conn.lock().await;
    let row = request_store::get_request(&conn, id)
        .map_err(internal)?
        .ok_or_else(|| not_found(id))?;
    if row.username != username {
        return Err((StatusCode::FORBIDDEN, "not your request".into()));
    }
    if row.status != request_store::STATUS_PENDING {
        return Err((
            StatusCode::CONFLICT,
            format!(
                "request is {}, only pending requests can be cancelled",
                row.status
            ),
        ));
    }
    if !request_store::cancel_request(&conn, id, username).map_err(internal)? {
        return Err((
            StatusCode::CONFLICT,
            "request is no longer pending".into(),
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn approve(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<i64>,
) -> Result<StatusCode, (StatusCode, String)> {
    require_admin(&principal)?;

    let row = {
        let conn = state.conn.lock().await;
        request_store::get_request(&conn, id)
            .map_err(internal)?
            .ok_or_else(|| not_found(id))?
    };
    if row.status != request_store::STATUS_PENDING {
        return Err((
            StatusCode::CONFLICT,
            format!("request is already {}", row.status),
        ));
    }
    if row.external_id.parse::<i64>().is_err() {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "request has a non-numeric TVDB/TMDB id".into(),
        ));
    }
    // Clamp a legacy/hand-edited year rather than letting `as u32` wrap a
    // negative value into 4294967295.
    let mut canonical_title = row.title.clone();
    let mut canonical_year = row.year.filter(|y| (1900..=2100).contains(y));
    // The requester supplies title/year as display hints only: resolve the
    // real metadata by the numeric catalog id before touching the library,
    // so a mismatched title cannot put The Boys' episodes under "Bluey".
    // Best-effort: a metadata outage falls back to the request's values
    // rather than blocking the (already network-dependent) approval.
    match row.kind.as_str() {
        "series" => {
            if let Some(tvdb) = &state.tvdb {
                match tvdb.series_by_id(&row.external_id).await {
                    Ok(info) => {
                        canonical_title = info.name;
                        canonical_year = info.year.map(i64::from).or(canonical_year);
                    }
                    Err(e) => tracing::warn!(error = %e, request_id = id, "could not resolve canonical TVDB metadata"),
                }
            }
        }
        "movie" => {
            if let Some(tmdb) = &state.tmdb {
                match tmdb.movie_by_id(&row.external_id).await {
                    Ok(info) => {
                        canonical_title = info.title;
                        canonical_year = info.year.map(i64::from).or(canonical_year);
                    }
                    Err(e) => tracing::warn!(error = %e, request_id = id, "could not resolve canonical TMDB metadata"),
                }
            }
        }
        _ => {}
    }
    let year = canonical_year.map(|y| y as u32);

    let category_root = if row.kind == "series" {
        state.config.default_root_folder()
    } else {
        state.config.movies_root_folder()
    };
    let root_folder = item_root_folder(
        &category_root.to_string_lossy(),
        &canonical_title,
        canonical_year,
    );

    // Only a *new* series has its monitoring narrowed to the requested
    // season: an existing tracked show already has a deliberately curated
    // monitor state, and a request must not silently unmonitor half of it.
    let already_tracked: bool = {
        let conn = state.conn.lock().await;
        match row.external_id.parse::<i64>() {
            Ok(id) => conn
                .query_row(
                    "SELECT 1 FROM media_item WHERE tvdb_id = ?1 LIMIT 1",
                    rusqlite::params![id],
                    |_| Ok(()),
                )
                .is_ok(),
            Err(_) => false,
        }
    };

    let conflict = || (StatusCode::CONFLICT, "request was already decided".to_string());

    let media_item_id = match row.kind.as_str() {
        "series" => {
            let Some(tvdb) = &state.tvdb else {
                return Err((
                    StatusCode::PRECONDITION_FAILED,
                    "tvdb.api_key is not configured".into(),
                ));
            };
            let episodes = tvdb.episodes(&row.external_id).await.map_err(|e| {
                tracing::warn!(error = %e, request_id = id, "TVDB episode fetch failed");
                (
                    StatusCode::BAD_GATEWAY,
                    "could not fetch series metadata from TVDB".to_string(),
                )
            })?;
            // Recover TVDB aliases exactly like the add-media handler does:
            // English and original-language releases both need to match.
            let mut aliases: Vec<String> = Vec::new();
            if let Ok(results) = tvdb.search_series(&canonical_title).await {
                if let Some(series) = results
                    .into_iter()
                    .find(|r| r.external_id == row.external_id)
                {
                    for alias in series
                        .aliases
                        .into_iter()
                        .chain(std::iter::once(series.name))
                    {
                        if alias != row.title && !aliases.contains(&alias) {
                            aliases.push(alias);
                        }
                    }
                }
            }

            let conn = state.conn.lock().await;
            // Claim before inserting: a second Approve (or an Approve racing
            // a Disapprove) loses here instead of running the whole pipeline
            // twice or resurrecting a rejected request.
            if !request_store::claim_for_approval(&conn, id, &principal.display_name())
                .map_err(internal)?
            {
                return Err(conflict());
            }
            let media_item_id = match metadata::insert_series(
                &conn,
                &row.external_id,
                &canonical_title,
                year,
                &aliases,
                &root_folder,
                1,
                &episodes,
            ) {
                Ok(media_item_id) => media_item_id,
                Err(e) => {
                    let _ = request_store::release_approval_claim(&conn, id);
                    return Err(internal(e));
                }
            };
            if !already_tracked {
                if let Some(season) = row.season_number {
                    conn.execute(
                        "UPDATE episode SET monitored = (season_number = ?2) WHERE media_item_id = ?1",
                        rusqlite::params![media_item_id, season],
                    )
                    .map_err(internal)?;
                    conn.execute(
                        "UPDATE season SET monitored = (season_number = ?2) WHERE media_item_id = ?1",
                        rusqlite::params![media_item_id, season],
                    )
                    .map_err(internal)?;
                }
            }
            if !request_store::set_media_item(&conn, id, media_item_id).map_err(internal)? {
                return Err(conflict());
            }
            media_item_id
        }
        "movie" => {
            let conn = state.conn.lock().await;
            if !request_store::claim_for_approval(&conn, id, &principal.display_name())
                .map_err(internal)?
            {
                return Err(conflict());
            }
            let media_item_id = match metadata::insert_movie(
                &conn,
                &row.external_id,
                &canonical_title,
                year,
                &root_folder,
                2,
            ) {
                Ok(media_item_id) => media_item_id,
                Err(e) => {
                    let _ = request_store::release_approval_claim(&conn, id);
                    return Err(internal(e));
                }
            };
            if !request_store::set_media_item(&conn, id, media_item_id).map_err(internal)? {
                return Err(conflict());
            }
            media_item_id
        }
        other => {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("unknown request kind {other:?}"),
            ))
        }
    };

    spawn_search_after_approval(state, id, media_item_id);
    Ok(StatusCode::NO_CONTENT)
}

/// Kicks the background search loop for the newly added item without making
/// the approval HTTP call wait minutes for it. The result is written back to
/// the request row (download info, or a "nothing found yet" note) when the
/// search finishes.
fn spawn_search_after_approval(state: AppState, request_id: i64, media_item_id: i64) {
    let Some(tx) = state.background_tx.clone() else {
        tracing::warn!(
            request_id,
            "background loop not running; approved request will be picked up by the next cycle"
        );
        return;
    };
    tokio::spawn(async move {
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        if tx
            .send(BackgroundRequest::SearchNow {
                media_item_id,
                reply: reply_tx,
            })
            .await
            .is_err()
        {
            tracing::warn!(request_id, "background loop closed; search not dispatched");
            return;
        }
        match reply_rx.await {
            Ok(Ok(stats)) => {
                let conn = state.conn.lock().await;
                if let Err(e) = request_store::record_search_outcome(
                    &conn,
                    request_id,
                    media_item_id,
                    stats.grabbed,
                ) {
                    tracing::warn!(error = %e, request_id, "failed to record request search outcome");
                }
            }
            Ok(Err(e)) => {
                tracing::warn!(error = %e, request_id, "search-now for approved request failed");
            }
            Err(_) => tracing::warn!(request_id, "search-now reply channel closed"),
        }
    });
}

pub async fn disapprove(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<i64>,
    Json(req): Json<DisapproveMediaRequest>,
) -> Result<StatusCode, (StatusCode, String)> {
    require_admin(&principal)?;
    let conn = state.conn.lock().await;
    let row = request_store::get_request(&conn, id)
        .map_err(internal)?
        .ok_or_else(|| not_found(id))?;
    if row.status != request_store::STATUS_PENDING {
        // Disapproving a downloading/available request would only relabel it:
        // the torrent and monitored library item would keep going. Only the
        // still-undecided request can be rejected here.
        return Err((
            StatusCode::CONFLICT,
            format!("request is {}, only pending requests can be disapproved", row.status),
        ));
    }
    if !request_store::mark_disapproved(
        &conn,
        id,
        &principal.display_name(),
        req.reason.as_deref(),
    )
    .map_err(internal)?
    {
        return Err((
            StatusCode::CONFLICT,
            "request was already decided".into(),
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}
