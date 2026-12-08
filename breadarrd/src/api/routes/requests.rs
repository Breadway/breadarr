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
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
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
) -> Result<Json<Vec<MediaRequestSummary>>, (StatusCode, String)> {
    Ok(Json(summaries_for(&state, None).await?))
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
        return Err((StatusCode::FORBIDDEN, "not your request".into()));
    }
    request_store::refresh_lifecycle(&conn, id).map_err(internal)?;
    let fresh = request_store::get_request(&conn, id)
        .map_err(internal)?
        .unwrap_or(row);
    Ok(Json(
        request_store::to_summary(&conn, &fresh, &torrents).map_err(internal)?,
    ))
}

pub async fn create(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<CreateMediaRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, String)> {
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
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("must") {
                Err((StatusCode::BAD_REQUEST, msg))
            } else {
                Err(internal(msg))
            }
        }
    }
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
    request_store::cancel_request(&conn, id, username).map_err(internal)?;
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

    let category_root = if row.kind == "series" {
        state.config.default_root_folder()
    } else {
        state.config.movies_root_folder()
    };
    let root_folder = item_root_folder(&category_root.to_string_lossy(), &row.title, row.year);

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

    let media_item_id = match row.kind.as_str() {
        "series" => {
            let Some(tvdb) = &state.tvdb else {
                return Err((
                    StatusCode::PRECONDITION_FAILED,
                    "tvdb.api_key is not configured".into(),
                ));
            };
            let episodes = tvdb
                .episodes(&row.external_id)
                .await
                .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
            // Recover TVDB aliases exactly like the add-media handler does:
            // English and original-language releases both need to match.
            let mut aliases: Vec<String> = Vec::new();
            if let Ok(results) = tvdb.search_series(&row.title).await {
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
            let media_item_id = metadata::insert_series(
                &conn,
                &row.external_id,
                &row.title,
                row.year.map(|y| y as u32),
                &aliases,
                &root_folder,
                1,
                &episodes,
            )
            .map_err(internal)?;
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
            media_item_id
        }
        "movie" => {
            let conn = state.conn.lock().await;
            metadata::insert_movie(
                &conn,
                &row.external_id,
                &row.title,
                row.year.map(|y| y as u32),
                &root_folder,
                2,
            )
            .map_err(internal)?
        }
        other => {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("unknown request kind {other:?}"),
            ))
        }
    };

    {
        let conn = state.conn.lock().await;
        request_store::mark_approved(&conn, id, media_item_id, &principal.display_name())
            .map_err(internal)?;
    }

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
    if matches!(
        row.status.as_str(),
        request_store::STATUS_DISAPPROVED | request_store::STATUS_CANCELLED
    ) {
        return Err((
            StatusCode::CONFLICT,
            format!("request is already {}", row.status),
        ));
    }
    request_store::mark_disapproved(&conn, id, &principal.display_name(), req.reason.as_deref())
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}
