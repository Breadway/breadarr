//! Media requests: the user-facing "please get me this" queue that the
//! Jellyfin-backed web portal writes and the admin UI (or an admin's own
//! portal login) approves.
//!
//! Persistence is the `media_request` table; everything else here is
//! derived at read time: a request's displayed status is refreshed from the
//! library/release tables, and download speed/quality are enriched from
//! qBittorrent and the ffprobe probe tables so nothing stale is stored.

use anyhow::Result;
use breadarr_shared::dto::{
    CreateMediaRequest, MediaRequestSummary, RequestDownload, RequestQuality,
};
use rusqlite::{params, Connection, OptionalExtension};

use crate::qbit::TorrentInfo;

pub const STATUS_PENDING: &str = "pending";
pub const STATUS_APPROVED: &str = "approved";
pub const STATUS_DOWNLOADING: &str = "downloading";
pub const STATUS_AVAILABLE: &str = "available";

/// Statuses that still represent active interest in an item: a second
/// request for the same catalog id while one of these is open is a
/// duplicate, not a new request.
const ACTIVE_STATUSES: &[&str] = &[STATUS_PENDING, STATUS_APPROVED, STATUS_DOWNLOADING];

#[derive(Debug, Clone)]
pub struct MediaRequestRow {
    pub id: i64,
    pub username: String,
    pub kind: String,
    pub external_id: String,
    pub title: String,
    pub year: Option<i64>,
    pub poster_url: Option<String>,
    pub overview: Option<String>,
    pub scope: String,
    pub season_number: Option<i64>,
    pub season_numbers: Vec<i64>,
    pub note: Option<String>,
    pub status: String,
    pub media_item_id: Option<i64>,
    pub release_id: Option<i64>,
    pub admin_note: Option<String>,
    pub created_at: String,
    pub decided_at: Option<String>,
}

/// The subset of a `release` row the portal needs to explain a request's
/// current state. `torrent_hash` is what ties it to a live qBittorrent
/// torrent for progress/speed.
#[derive(Debug, Clone)]
pub struct ReleaseRow {
    pub id: i64,
    pub raw_title: String,
    pub score: Option<f64>,
    pub status: String,
    pub torrent_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateRequestOutcome {
    Created(i64),
    DuplicateActive(i64),
    InLibrary(i64),
}

fn now() -> String {
    chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Comma separated season list stored in `media_request.season_numbers`.
/// Empty text and missing values both mean no specific seasons (a movie
/// or an explicit all seasons request). Legacy rows written before the
/// column existed have NULL here and fall back to `season_number`.
fn parse_season_numbers(stored: Option<&str>) -> Vec<i64> {
    stored
        .map(|text| {
            text.split(',')
                .filter_map(|part| part.trim().parse::<i64>().ok())
                .collect()
        })
        .unwrap_or_default()
}

fn format_season_numbers(seasons: &[i64]) -> String {
    seasons
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// The seasons a create request covers: an explicit list wins, then the
/// legacy single season field, then no specific seasons.
fn effective_season_numbers(req: &CreateMediaRequest) -> Vec<i64> {
    if !req.season_numbers.is_empty() {
        req.season_numbers.clone()
    } else if let Some(season) = req.season_number {
        vec![season]
    } else {
        Vec::new()
    }
}

fn row_from_query(row: &rusqlite::Row<'_>) -> rusqlite::Result<MediaRequestRow> {
    let season_number: Option<i64> = row.get(7)?;
    let stored_seasons: Option<String> = row.get(15)?;
    let mut season_numbers = parse_season_numbers(stored_seasons.as_deref());
    if season_numbers.is_empty() {
        if let Some(season) = season_number {
            season_numbers = vec![season];
        }
    }
    Ok(MediaRequestRow {
        id: row.get(0)?,
        username: row.get(1)?,
        kind: row.get(2)?,
        external_id: row.get(3)?,
        title: row.get(4)?,
        year: row.get(5)?,
        scope: row.get(6)?,
        season_number,
        season_numbers,
        note: row.get(8)?,
        status: row.get(9)?,
        media_item_id: row.get(10)?,
        release_id: row.get(11)?,
        admin_note: row.get(12)?,
        created_at: row.get(13)?,
        decided_at: row.get(14)?,
        poster_url: row.get(16)?,
        overview: row.get(17)?,
    })
}

const REQUEST_COLUMNS: &str = "id, username, kind, external_id, title, year,
    scope, season_number, note, status, media_item_id, release_id, admin_note,
    created_at, decided_at, season_numbers, poster_url, overview";

/// Inserts a request unless it would duplicate something already owned or
/// already being worked on. The duplicate check is deliberately global
/// (not per-user): two household members asking for the same show should
/// share one request, not race two grabs of the same release.
pub fn create_request(
    conn: &Connection,
    username: &str,
    jellyfin_user_id: Option<&str>,
    req: &CreateMediaRequest,
) -> Result<CreateRequestOutcome> {
    let kind = req.kind.trim();
    anyhow::ensure!(
        kind == "series" || kind == "movie",
        "kind must be series or movie"
    );
    anyhow::ensure!(!req.title.trim().is_empty(), "title must not be empty");
    anyhow::ensure!(
        !req.external_id.trim().is_empty(),
        "external_id must not be empty"
    );

    let external_numeric: Option<i64> = req.external_id.trim().parse().ok();
    if let Some(external_id) = external_numeric {
        let column = if kind == "series" {
            "tvdb_id"
        } else {
            "tmdb_id"
        };
        let existing: Option<i64> = conn
            .query_row(
                &format!("SELECT id FROM media_item WHERE {column} = ?1 LIMIT 1"),
                params![external_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(media_item_id) = existing {
            return Ok(CreateRequestOutcome::InLibrary(media_item_id));
        }
    }

    let placeholders = ACTIVE_STATUSES
        .iter()
        .map(|_| "?")
        .collect::<Vec<_>>()
        .join(",");
    let duplicate_sql = format!(
        "SELECT id FROM media_request
         WHERE external_id = ?1 AND kind = ?2 AND status IN ({placeholders})
         ORDER BY id DESC LIMIT 1"
    );
    let mut duplicate_params: Vec<Box<dyn rusqlite::ToSql>> = vec![
        Box::new(req.external_id.trim().to_string()),
        Box::new(kind.to_string()),
    ];
    for status in ACTIVE_STATUSES {
        duplicate_params.push(Box::new(status.to_string()));
    }
    let duplicate: Option<i64> = conn
        .query_row(
            &duplicate_sql,
            rusqlite::params_from_iter(duplicate_params.iter().map(|p| p.as_ref())),
            |row| row.get(0),
        )
        .optional()?;
    if let Some(id) = duplicate {
        return Ok(CreateRequestOutcome::DuplicateActive(id));
    }

    let timestamp = now();
    let season_numbers = effective_season_numbers(req);
    let stored_season_number = if season_numbers.len() == 1 {
        Some(season_numbers[0])
    } else if season_numbers.len() > 1 {
        None
    } else {
        req.season_number
    };
    conn.execute(
        "INSERT INTO media_request
            (username, jellyfin_user_id, kind, external_id, title, year, scope,
             season_number, season_numbers, note, status, created_at, updated_at, poster_url, overview)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'pending', ?11, ?11, ?12, ?13)",
        params![
            username,
            jellyfin_user_id,
            kind,
            req.external_id.trim(),
            req.title.trim(),
            req.year,
            req.scope.trim(),
            stored_season_number,
            format_season_numbers(&season_numbers),
            req.note.as_deref().map(str::trim).filter(|n| !n.is_empty()),
            timestamp,
            crate::metadata::web_poster_url(req.poster_url.as_deref()),
            crate::metadata::web_overview(req.overview.as_deref()),
        ],
    )?;
    Ok(CreateRequestOutcome::Created(conn.last_insert_rowid()))
}

/// `username: Some` restricts to one user's requests (the normal portal
/// view); `None` is the admin view over everyone's.
pub fn list_requests(conn: &Connection, username: Option<&str>) -> Result<Vec<MediaRequestRow>> {
    let (sql, params_vec): (String, Vec<String>) = match username {
        Some(user) => (
            format!(
                "SELECT {REQUEST_COLUMNS} FROM media_request WHERE username = ?1 ORDER BY created_at DESC, id DESC"
            ),
            vec![user.to_string()],
        ),
        None => (
            format!(
                "SELECT {REQUEST_COLUMNS} FROM media_request ORDER BY created_at DESC, id DESC"
            ),
            Vec::new(),
        ),
    };
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(
            rusqlite::params_from_iter(params_vec.iter()),
            row_from_query,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn get_request(conn: &Connection, id: i64) -> Result<Option<MediaRequestRow>> {
    let sql = format!("SELECT {REQUEST_COLUMNS} FROM media_request WHERE id = ?1");
    Ok(conn
        .query_row(&sql, params![id], row_from_query)
        .optional()?)
}

/// A user may only cancel their own still-pending request: once an admin has
/// approved it (and possibly grabbed a torrent), cancelling is a library
/// decision, not the requester's.
pub fn cancel_request(conn: &Connection, id: i64, username: &str) -> Result<bool> {
    let changed = conn.execute(
        "UPDATE media_request
         SET status = 'cancelled', updated_at = ?1
         WHERE id = ?2 AND username = ?3 AND status = 'pending'",
        params![now(), id, username],
    )?;
    Ok(changed > 0)
}

/// Atomically claims a pending request for approval. Returns false when
/// somebody else already decided it (a double click, or approve racing
/// disapprove): the caller must then do nothing and report a conflict.
/// Claiming before the library insert is what makes the decision
/// single-winner instead of a check-then-overwrite race.
pub fn claim_for_approval(conn: &Connection, id: i64, decided_by: &str) -> Result<bool> {
    let changed = conn.execute(
        "UPDATE media_request
         SET status = 'approved', decided_by = ?1, decided_at = ?2, updated_at = ?2
         WHERE id = ?3 AND status = 'pending'",
        params![decided_by, now(), id],
    )?;
    Ok(changed == 1)
}

/// Undoes [`claim_for_approval`] when the library insert failed, so the
/// request can be retried instead of being stranded as approved with no
/// media item.
pub fn release_approval_claim(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "UPDATE media_request
         SET status = 'pending', decided_by = NULL, decided_at = NULL, updated_at = ?1
         WHERE id = ?2 AND status = 'approved' AND media_item_id IS NULL",
        params![now(), id],
    )?;
    Ok(())
}

/// Links the claimed request to the library item approval created.
pub fn set_media_item(conn: &Connection, id: i64, media_item_id: i64) -> Result<bool> {
    let changed = conn.execute(
        "UPDATE media_request SET media_item_id = ?1, updated_at = ?2
         WHERE id = ?3 AND status = 'approved'",
        params![media_item_id, now(), id],
    )?;
    Ok(changed == 1)
}

/// Only a still-pending request can be disapproved, and a missing reason
/// never erases an earlier note.
pub fn mark_disapproved(
    conn: &Connection,
    id: i64,
    decided_by: &str,
    reason: Option<&str>,
) -> Result<bool> {
    let changed = conn.execute(
        "UPDATE media_request
         SET status = 'disapproved', decided_by = ?1, decided_at = ?2,
             admin_note = COALESCE(?3, admin_note), updated_at = ?2
         WHERE id = ?4 AND status = 'pending'",
        params![decided_by, now(), reason, id],
    )?;
    Ok(changed == 1)
}

/// Records the search outcome after an approval's background search-now
/// finishes: attaches the newest release in this request's scope (if one was
/// grabbed) and moves the request into `downloading`. A search that found
/// nothing leaves the request `approved` with an explanatory note instead of
/// pretending it's downloading.
pub fn record_search_outcome(
    conn: &Connection,
    id: i64,
    media_item_id: i64,
    grabbed: usize,
) -> Result<()> {
    let row = get_request(conn, id)?;
    let season = row
        .as_ref()
        .filter(|r| r.kind == "series")
        .and_then(|r| r.season_number);
    let release = latest_release_for(conn, media_item_id, season)?;
    let timestamp = now();
    match &release {
        Some(r) if r.status != "failed" => {
            conn.execute(
                "UPDATE media_request
                 SET status = 'downloading', release_id = ?1, updated_at = ?2
                 WHERE id = ?3 AND status IN ('approved','downloading')",
                params![r.id, timestamp, id],
            )?;
        }
        _ if grabbed == 0 => {
            conn.execute(
                "UPDATE media_request
                 SET admin_note = COALESCE(admin_note, 'Search found no candidate yet; the backlog cycle will keep retrying'),
                     updated_at = ?1
                 WHERE id = ?2 AND status = 'approved'",
                params![timestamp, id],
            )?;
        }
        _ => {}
    }
    refresh_lifecycle(conn, id)
}

/// Newest release for a media item, optionally restricted to one season (a
/// season-scoped request must not display a different season's grabbed
/// release, speed, or quality). A release counts for the season when it is a
/// season pack for it or was grabbed for one of its episodes.
pub fn latest_release_for(
    conn: &Connection,
    media_item_id: i64,
    season: Option<i64>,
) -> Result<Option<ReleaseRow>> {
    let map = |row: &rusqlite::Row<'_>| {
        Ok(ReleaseRow {
            id: row.get(0)?,
            raw_title: row.get(1)?,
            score: row.get(2)?,
            status: row.get(3)?,
            torrent_hash: row.get(4)?,
        })
    };
    Ok(match season {
        Some(season) => conn
            .query_row(
                "SELECT id, raw_title, score, status, torrent_hash
                 FROM release
                 WHERE media_item_id = ?1
                   AND (season_number = ?2
                        OR episode_id IN (SELECT id FROM episode
                                          WHERE media_item_id = ?1 AND season_number = ?2))
                 ORDER BY id DESC LIMIT 1",
                params![media_item_id, season],
                map,
            )
            .optional()?,
        None => conn
            .query_row(
                "SELECT id, raw_title, score, status, torrent_hash
                 FROM release WHERE media_item_id = ?1 ORDER BY id DESC LIMIT 1",
                params![media_item_id],
                map,
            )
            .optional()?,
    })
}

/// Moves an `approved`/`downloading` request along based on what the library
/// actually shows now, scoped to what was requested: a season request is
/// only `available` when that season is complete, not after its first file.
/// Only ever upgrades a status, never resurrects a disapproved/cancelled one.
pub fn refresh_lifecycle(conn: &Connection, id: i64) -> Result<()> {
    let Some(row) = get_request(conn, id)? else {
        return Ok(());
    };
    if !matches!(row.status.as_str(), STATUS_APPROVED | STATUS_DOWNLOADING) {
        return Ok(());
    }
    let Some(media_item_id) = row.media_item_id else {
        return Ok(());
    };
    let season = if row.kind == "series" {
        row.season_number
    } else {
        None
    };
    let release = latest_release_for(conn, media_item_id, season)?;

    let file_count: i64 = conn.query_row(
        "SELECT count(*) FROM episode_file ef
         WHERE (ef.media_item_id = ?1 AND ?2 IS NULL)
            OR ef.episode_id IN (SELECT id FROM episode
                                 WHERE media_item_id = ?1
                                   AND (?2 IS NULL OR season_number = ?2))",
        params![media_item_id, season],
        |row| row.get(0),
    )?;

    let scope_complete = if row.kind == "movie" {
        file_count > 0
    } else {
        let (total, missing): (i64, i64) = conn.query_row(
            "SELECT count(*),
                    COALESCE(SUM(CASE WHEN monitored = 1 AND has_file = 0 THEN 1 ELSE 0 END), 0)
             FROM episode
             WHERE media_item_id = ?1 AND (?2 IS NULL OR season_number = ?2)",
            params![media_item_id, season],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        total > 0 && missing == 0
    };

    let (new_status, release_id): (String, Option<i64>) = if scope_complete {
        (
            STATUS_AVAILABLE.to_string(),
            release.as_ref().map(|r| r.id).or(row.release_id),
        )
    } else if file_count > 0 {
        (
            STATUS_DOWNLOADING.to_string(),
            release.as_ref().map(|r| r.id).or(row.release_id),
        )
    } else if let Some(r) = &release {
        match r.status.as_str() {
            "grabbed" | "downloading" => (STATUS_DOWNLOADING.to_string(), Some(r.id)),
            // A failed grab must not leave the request claiming it is still
            // downloading: back to approved so the UI can explain and retry.
            "failed" => (STATUS_APPROVED.to_string(), Some(r.id)),
            _ => (row.status.clone(), Some(r.id)),
        }
    } else {
        (row.status.clone(), row.release_id)
    };

    if new_status != row.status || release_id != row.release_id {
        conn.execute(
            "UPDATE media_request SET status = ?1, release_id = ?2, updated_at = ?3 WHERE id = ?4",
            params![new_status, release_id, now(), id],
        )?;
    }
    Ok(())
}

fn resolution_label(height: i64) -> String {
    if height >= 2160 {
        "2160p".to_string()
    } else if height >= 1080 {
        "1080p".to_string()
    } else if height >= 720 {
        "720p".to_string()
    } else {
        "SD".to_string()
    }
}

fn source_label(source: crate::parser::Source) -> &'static str {
    use crate::parser::Source;
    match source {
        Source::Hdtv => "HDTV",
        Source::WebRip => "WEBRip",
        Source::WebDl => "WEB-DL",
        Source::BluRay => "BluRay",
        Source::Remux => "Remux",
    }
}

fn codec_label(codec: crate::parser::Codec) -> &'static str {
    use crate::parser::Codec;
    match codec {
        Codec::H264 => "H.264",
        Codec::Hevc => "HEVC",
        Codec::Av1 => "AV1",
    }
}

fn sum_file_size(
    conn: &Connection,
    media_item_id: i64,
    season: Option<i64>,
) -> Result<Option<i64>> {
    let total: i64 = conn.query_row(
        "SELECT COALESCE(SUM(ef.size_bytes), 0) FROM episode_file ef
         WHERE (ef.media_item_id = ?1 AND ?2 IS NULL)
            OR ef.episode_id IN (SELECT id FROM episode
                                 WHERE media_item_id = ?1
                                   AND (?2 IS NULL OR season_number = ?2))",
        params![media_item_id, season],
        |row| row.get(0),
    )?;
    Ok((total > 0).then_some(total))
}

/// One joined `episode_file` + `media_file_probe` row, reduced to the fields
/// the portal displays. A named struct instead of a five-tuple so the query
/// stays readable at the call site.
struct ProbeQuality {
    height: Option<i64>,
    codec: Option<String>,
    audio: Option<String>,
    subs: Option<String>,
    container: Option<String>,
}

/// Best available description of the grabbed media: the release title's
/// parsed quality first, then ffprobe's ground truth overriding it once a
/// file has actually been imported.
pub fn quality_for_request(
    conn: &Connection,
    row: &MediaRequestRow,
) -> Result<Option<RequestQuality>> {
    let season = if row.kind == "series" {
        row.season_number
    } else {
        None
    };
    let release = match row.media_item_id {
        Some(media_item_id) => latest_release_for(conn, media_item_id, season)?,
        None => None,
    };
    let mut quality = RequestQuality::default();
    if let Some(release) = &release {
        let parsed = crate::parser::parse(&release.raw_title);
        quality.resolution = parsed.resolution.map(|r| format!("{r}p"));
        quality.source = parsed.source.map(source_label).map(str::to_string);
        quality.video_codec = parsed.codec.map(codec_label).map(str::to_string);
        quality.bit_depth = parsed.bit_depth.map(u32::from);
        quality.container = parsed.container.clone();
    }
    if let Some(media_item_id) = row.media_item_id {
        if let Some(size) = sum_file_size(conn, media_item_id, season)? {
            quality.size_bytes = Some(size);
        }
        let probe: Option<ProbeQuality> = conn
            .query_row(
                "SELECT p.height, p.video_codec, p.audio_langs, p.subtitle_langs, p.container_format
                 FROM episode_file ef
                 LEFT JOIN media_file_probe p ON p.episode_file_id = ef.id
                 WHERE (ef.media_item_id = ?1 AND ?2 IS NULL)
                    OR ef.episode_id IN (SELECT id FROM episode
                                         WHERE media_item_id = ?1
                                           AND (?2 IS NULL OR season_number = ?2))
                 ORDER BY ef.id DESC LIMIT 1",
                params![media_item_id, season],
                |row| {
                    Ok(ProbeQuality {
                        height: row.get(0)?,
                        codec: row.get(1)?,
                        audio: row.get(2)?,
                        subs: row.get(3)?,
                        container: row.get(4)?,
                    })
                },
            )
            .optional()?;
        if let Some(probe) = probe {
            if let Some(height) = probe.height {
                quality.resolution = Some(resolution_label(height));
            }
            if probe.codec.is_some() {
                quality.video_codec = probe.codec;
            }
            if probe.audio.is_some() {
                quality.audio_langs = probe.audio;
            }
            if probe.subs.is_some() {
                quality.subtitle_langs = probe.subs;
            }
            if probe.container.is_some() {
                quality.container = probe.container;
            }
        }
    }
    let has_any = quality.resolution.is_some()
        || quality.source.is_some()
        || quality.video_codec.is_some()
        || quality.bit_depth.is_some()
        || quality.container.is_some()
        || quality.audio_langs.is_some()
        || quality.subtitle_langs.is_some()
        || quality.size_bytes.is_some();
    Ok(has_any.then_some(quality))
}

/// Live download info for one request, matched against an already-fetched
/// qBittorrent torrent list (one call per portal refresh, not one per row).
pub fn download_for_request(
    release: Option<&ReleaseRow>,
    torrents: &[TorrentInfo],
) -> Option<RequestDownload> {
    let release = release?;
    if let Some(hash) = &release.torrent_hash {
        if let Some(t) = torrents.iter().find(|t| t.hash.eq_ignore_ascii_case(hash)) {
            return Some(RequestDownload {
                state: t.state.clone(),
                progress: t.progress,
                download_speed_bps: t.dlspeed.max(0) as u64,
                eta_secs: (t.eta > 0 && t.eta < 8_640_000).then_some(t.eta as u64),
                size_bytes: (t.size > 0).then_some(t.size),
                downloaded_bytes: (t.downloaded > 0).then_some(t.downloaded),
                seeders: Some(t.num_seeds.max(t.seeds)).filter(|&n| n > 0),
            });
        }
    }
    Some(RequestDownload {
        state: if release.status == "grabbed" {
            "queued".to_string()
        } else {
            release.status.clone()
        },
        progress: 0.0,
        download_speed_bps: 0,
        eta_secs: None,
        size_bytes: None,
        downloaded_bytes: None,
        seeders: None,
    })
}

/// Assembles the wire DTO for one request. `torrents` is the shared
/// qBittorrent snapshot; pass `&[]` when qBittorrent is unavailable.
pub fn to_summary(
    conn: &Connection,
    row: &MediaRequestRow,
    torrents: &[TorrentInfo],
) -> Result<MediaRequestSummary> {
    let season = if row.kind == "series" {
        row.season_number
    } else {
        None
    };
    let release = match row.media_item_id {
        Some(media_item_id) => latest_release_for(conn, media_item_id, season)?,
        None => None,
    };
    Ok(MediaRequestSummary {
        id: row.id,
        username: row.username.clone(),
        kind: row.kind.clone(),
        title: row.title.clone(),
        year: row.year,
        poster_url: row.poster_url.clone(),
        scope: row.scope.clone(),
        season_numbers: if row.kind == "series" {
            row.season_numbers.clone()
        } else {
            Vec::new()
        },
        note: row.note.clone(),
        status: row.status.clone(),
        admin_note: row.admin_note.clone(),
        media_item_id: row.media_item_id,
        created_at: row.created_at.clone(),
        decided_at: row.decided_at.clone(),
        release_raw_title: release.as_ref().map(|r| r.raw_title.clone()),
        release_status: release.as_ref().map(|r| r.status.clone()),
        release_score: release.as_ref().and_then(|r| r.score),
        download: download_for_request(release.as_ref(), torrents),
        quality: quality_for_request(conn, row)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    fn conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        db::init(&conn).unwrap();
        conn
    }

    fn request(kind: &str, external_id: &str, title: &str) -> CreateMediaRequest {
        CreateMediaRequest {
            kind: kind.into(),
            external_id: external_id.into(),
            title: title.into(),
            year: Some(2020),
            poster_url: None,
            overview: None,
            scope: "All".into(),
            season_number: None,
            season_numbers: Vec::new(),
            note: Some("please".into()),
        }
    }

    #[test]
    fn creates_and_lists_requests_per_user() {
        let conn = conn();
        let outcome = create_request(
            &conn,
            "maya",
            Some("jf-1"),
            &request("series", "111", "Show"),
        )
        .unwrap();
        let CreateRequestOutcome::Created(id) = outcome else {
            panic!("expected Created, got {outcome:?}");
        };
        create_request(&conn, "alex", None, &request("movie", "222", "Film")).unwrap();

        let mine = list_requests(&conn, Some("maya")).unwrap();
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].id, id);
        assert_eq!(mine[0].status, STATUS_PENDING);
        let jf_id: Option<String> = conn
            .query_row(
                "SELECT jellyfin_user_id FROM media_request WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(jf_id.as_deref(), Some("jf-1"));

        let all = list_requests(&conn, None).unwrap();
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn request_artwork_survives_reload_and_uses_only_catalog_paths() {
        let conn = conn();
        let mut film = request("movie", "345", "Film");
        film.poster_url = Some("https://image.tmdb.org/t/p/w342/film.jpg?unused=1".into());
        film.overview = Some(" A film synopsis. ".into());
        let outcome = create_request(&conn, "viewer", None, &film).unwrap();
        let CreateRequestOutcome::Created(id) = outcome else {
            panic!("request was not created")
        };
        let row = get_request(&conn, id).unwrap().unwrap();
        assert_eq!(
            row.poster_url.as_deref(),
            Some("https://image.tmdb.org/t/p/w342/film.jpg")
        );
        assert_eq!(row.overview.as_deref(), Some("A film synopsis."));
        film.external_id = "346".into();
        film.poster_url = Some("https://example.org/t/p/w342/film.jpg".into());
        let outcome = create_request(&conn, "viewer", None, &film).unwrap();
        let CreateRequestOutcome::Created(id) = outcome else {
            panic!("request was not created")
        };
        assert!(get_request(&conn, id)
            .unwrap()
            .unwrap()
            .poster_url
            .is_none());
    }

    #[test]
    fn multi_season_requests_round_trip_their_season_list() {
        let conn = conn();
        let mut req = request("series", "333", "Show");
        req.scope = "Seasons 1, 3".into();
        req.season_numbers = vec![1, 3];
        let CreateRequestOutcome::Created(id) = create_request(&conn, "maya", None, &req).unwrap()
        else {
            panic!("expected Created");
        };
        let row = get_request(&conn, id).unwrap().unwrap();
        assert_eq!(row.season_numbers, vec![1, 3]);
        assert_eq!(row.season_number, None);
        let summary = to_summary(&conn, &row, &[]).unwrap();
        assert_eq!(summary.season_numbers, vec![1, 3]);
        assert_eq!(summary.scope, "Seasons 1, 3");
    }

    #[test]
    fn legacy_single_season_requests_read_back_as_a_one_season_list() {
        let conn = conn();
        let mut req = request("series", "444", "Show");
        req.season_number = Some(2);
        let CreateRequestOutcome::Created(id) = create_request(&conn, "maya", None, &req).unwrap()
        else {
            panic!("expected Created");
        };
        let row = get_request(&conn, id).unwrap().unwrap();
        assert_eq!(row.season_number, Some(2));
        assert_eq!(row.season_numbers, vec![2]);
    }

    #[test]
    fn duplicate_active_requests_are_refused_globally() {
        let conn = conn();
        create_request(&conn, "maya", None, &request("series", "111", "Show")).unwrap();
        // Same catalog id, different household member: still one request.
        let outcome =
            create_request(&conn, "alex", None, &request("series", "111", "Show")).unwrap();
        assert!(matches!(outcome, CreateRequestOutcome::DuplicateActive(_)));
    }

    #[test]
    fn a_cancelled_request_can_be_asked_for_again() {
        let conn = conn();
        let CreateRequestOutcome::Created(id) =
            create_request(&conn, "maya", None, &request("movie", "222", "Film")).unwrap()
        else {
            panic!("expected Created");
        };
        assert!(cancel_request(&conn, id, "maya").unwrap());
        // A second cancel is a no-op, and someone else's cancel is refused.
        assert!(!cancel_request(&conn, id, "maya").unwrap());
        let outcome =
            create_request(&conn, "maya", None, &request("movie", "222", "Film")).unwrap();
        assert!(matches!(outcome, CreateRequestOutcome::Created(_)));
    }

    #[test]
    fn cancel_requires_ownership_and_pending_status() {
        let conn = conn();
        let CreateRequestOutcome::Created(id) =
            create_request(&conn, "maya", None, &request("movie", "222", "Film")).unwrap()
        else {
            panic!("expected Created");
        };
        assert!(!cancel_request(&conn, id, "alex").unwrap());
        conn.execute(
            "INSERT INTO media_item (id, kind, title, tmdb_id, monitored, quality_profile_id, root_folder)
             VALUES (7, 'movie', 'Film', 999, 1, 2, '/tmp')",
            [],
        )
        .unwrap();
        assert!(claim_for_approval(&conn, id, "riley").unwrap());
        assert!(set_media_item(&conn, id, 7).unwrap());
        assert!(!cancel_request(&conn, id, "maya").unwrap());
    }

    #[test]
    fn already_library_owned_catalog_ids_are_refused() {
        let conn = conn();
        conn.execute(
            "INSERT INTO media_item (id, kind, title, tvdb_id, monitored, quality_profile_id, root_folder)
             VALUES (9, 'series', 'Owned', 111, 1, 1, '/tmp')",
            [],
        )
        .unwrap();
        let outcome =
            create_request(&conn, "maya", None, &request("series", "111", "Owned")).unwrap();
        assert_eq!(outcome, CreateRequestOutcome::InLibrary(9));
    }

    #[test]
    fn disapproving_records_reason_and_decider() {
        let conn = conn();
        let CreateRequestOutcome::Created(id) =
            create_request(&conn, "maya", None, &request("movie", "222", "Film")).unwrap()
        else {
            panic!("expected Created");
        };
        assert!(mark_disapproved(&conn, id, "riley", Some("wait for BluRay")).unwrap());
        let row = get_request(&conn, id).unwrap().unwrap();
        assert_eq!(row.status, "disapproved");
        assert_eq!(row.admin_note.as_deref(), Some("wait for BluRay"));
        let decided_by: Option<String> = conn
            .query_row(
                "SELECT decided_by FROM media_request WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(decided_by.as_deref(), Some("riley"));
        assert!(row.decided_at.is_some());
    }

    #[test]
    fn lifecycle_moves_to_available_when_a_file_exists() {
        let conn = conn();
        conn.execute(
            "INSERT INTO media_item (id, kind, title, tmdb_id, monitored, quality_profile_id, root_folder)
             VALUES (9, 'movie', 'Owned', 999, 1, 2, '/tmp')",
            [],
        )
        .unwrap();
        let CreateRequestOutcome::Created(id) =
            create_request(&conn, "maya", None, &request("movie", "222", "Owned")).unwrap()
        else {
            panic!("expected Created");
        };
        assert!(claim_for_approval(&conn, id, "riley").unwrap());
        assert!(set_media_item(&conn, id, 9).unwrap());
        conn.execute(
            "INSERT INTO episode_file (episode_id, media_item_id, path, size_bytes)
             VALUES (NULL, 9, '/tmp/owned.mkv', 123)",
            [],
        )
        .unwrap();
        refresh_lifecycle(&conn, id).unwrap();
        assert_eq!(
            get_request(&conn, id).unwrap().unwrap().status,
            STATUS_AVAILABLE
        );
    }

    #[test]
    fn quality_parses_the_release_title_before_import() {
        let conn = conn();
        conn.execute(
            "INSERT INTO media_item (id, kind, title, tmdb_id, monitored, quality_profile_id, root_folder)
             VALUES (9, 'movie', 'Film', 999, 1, 2, '/tmp')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO source (id, name, kind, base_url) VALUES (1, 'test', 'rss', 'http://x')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO release (media_item_id, raw_title, source_id, guid, score, status, grabbed_at)
             VALUES (9, 'Film.2020.1080p.WEB-DL.AV1.10bit-GRP', 1, 'g', 12.5, 'grabbed', '2020-01-01')",
            [],
        )
        .unwrap();
        let CreateRequestOutcome::Created(id) =
            create_request(&conn, "maya", None, &request("movie", "222", "Film")).unwrap()
        else {
            panic!("expected Created");
        };
        assert!(claim_for_approval(&conn, id, "riley").unwrap());
        assert!(set_media_item(&conn, id, 9).unwrap());
        let row = get_request(&conn, id).unwrap().unwrap();
        let quality = quality_for_request(&conn, &row).unwrap().expect("quality");
        assert_eq!(quality.resolution.as_deref(), Some("1080p"));
        assert_eq!(quality.video_codec.as_deref(), Some("AV1"));
        assert_eq!(quality.bit_depth, Some(10));
    }

    #[test]
    fn download_info_reports_live_torrent_speed() {
        let release = ReleaseRow {
            id: 3,
            raw_title: "Film".into(),
            score: Some(1.0),
            status: "grabbed".into(),
            torrent_hash: Some("ABC".into()),
        };
        let torrent = TorrentInfo {
            hash: "abc".into(),
            name: "Film".into(),
            state: "downloading".into(),
            progress: 0.5,
            dlspeed: 1024,
            eta: 60,
            size: 2048,
            downloaded: 1024,
            seeds: 4,
            num_seeds: 2,
            save_path: String::new(),
            content_path: String::new(),
        };
        let dl = download_for_request(Some(&release), &[torrent]).unwrap();
        assert_eq!(dl.state, "downloading");
        assert_eq!(dl.progress, 0.5);
        assert_eq!(dl.download_speed_bps, 1024);
        assert_eq!(dl.eta_secs, Some(60));
        assert_eq!(dl.seeders, Some(4));

        // No matching torrent: falls back to the release lifecycle state
        // instead of pretending there's a download.
        let dl = download_for_request(Some(&release), &[]).unwrap();
        assert_eq!(dl.state, "queued");
        assert_eq!(dl.download_speed_bps, 0);
    }

    #[test]
    fn approval_claim_has_exactly_one_winner() {
        let conn = conn();
        let CreateRequestOutcome::Created(id) =
            create_request(&conn, "maya", None, &request("movie", "222", "Film")).unwrap()
        else {
            panic!("expected Created");
        };
        assert!(claim_for_approval(&conn, id, "riley").unwrap());
        // A double click or a second admin loses the claim.
        assert!(!claim_for_approval(&conn, id, "riley").unwrap());
        // And a disapprove after the claim cannot flip it back.
        assert!(!mark_disapproved(&conn, id, "riley", Some("no")).unwrap());
        let row = get_request(&conn, id).unwrap().unwrap();
        assert_eq!(row.status, STATUS_APPROVED);
    }

    /// A season request must not report `available` after its first file,
    /// and files from another season must not count toward it.
    #[test]
    fn season_request_stays_downloading_until_that_season_is_complete() {
        let conn = conn();
        let CreateRequestOutcome::Created(id) =
            create_request(&conn, "maya", None, &request("series", "555", "Show")).unwrap()
        else {
            panic!("expected Created");
        };
        conn.execute(
            "INSERT INTO media_item (id, kind, title, tvdb_id, monitored, quality_profile_id, root_folder)
             VALUES (20, 'series', 'Show', 555, 1, 1, '/tmp/show')",
            [],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO episode (id, media_item_id, season_number, episode_number, monitored, has_file)
             VALUES (1001, 20, 1, 1, 1, 0), (1002, 20, 2, 1, 1, 0), (1003, 20, 2, 2, 1, 0);",
        )
        .unwrap();
        assert!(claim_for_approval(&conn, id, "riley").unwrap());
        assert!(set_media_item(&conn, id, 20).unwrap());

        // A Season 1 file does not complete a Season 2 request.
        conn.execute(
            "INSERT INTO episode_file (episode_id, path, size_bytes) VALUES (1001, '/tmp/show/s01e01.mkv', 10)",
            [],
        )
        .unwrap();
        conn.execute("UPDATE episode SET has_file = 1 WHERE id = 1001", [])
            .unwrap();
        refresh_lifecycle(&conn, id).unwrap();
        assert_eq!(
            get_request(&conn, id).unwrap().unwrap().status,
            STATUS_DOWNLOADING
        );

        // One of two Season 2 episodes is still not complete.
        conn.execute(
            "INSERT INTO episode_file (episode_id, path, size_bytes) VALUES (1002, '/tmp/show/s02e01.mkv', 10)",
            [],
        )
        .unwrap();
        conn.execute("UPDATE episode SET has_file = 1 WHERE id = 1002", [])
            .unwrap();
        refresh_lifecycle(&conn, id).unwrap();
        assert_eq!(
            get_request(&conn, id).unwrap().unwrap().status,
            STATUS_DOWNLOADING
        );

        // Both Season 2 episodes present: now it is available.
        conn.execute(
            "INSERT INTO episode_file (episode_id, path, size_bytes) VALUES (1003, '/tmp/show/s02e02.mkv', 10)",
            [],
        )
        .unwrap();
        conn.execute("UPDATE episode SET has_file = 1 WHERE id = 1003", [])
            .unwrap();
        refresh_lifecycle(&conn, id).unwrap();
        assert_eq!(
            get_request(&conn, id).unwrap().unwrap().status,
            STATUS_AVAILABLE
        );
    }

    #[test]
    fn season_release_lookup_ignores_other_seasons() {
        let conn = conn();
        conn.execute(
            "INSERT INTO media_item (id, kind, title, tvdb_id, monitored, quality_profile_id, root_folder)
             VALUES (20, 'series', 'Show', 555, 1, 1, '/tmp/show')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO episode (id, media_item_id, season_number, episode_number, monitored, has_file)
             VALUES (1001, 20, 1, 1, 1, 1), (1002, 20, 2, 1, 1, 0);",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO source (id, name, kind, base_url) VALUES (1, 'test', 'rss', 'http://x')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO release (id, media_item_id, episode_id, raw_title, source_id, guid, status, grabbed_at)
             VALUES (1, 20, 1002, 'Show.S02E01-GOOD', 1, 'g1', 'grabbed', '2020-01-01'),
                    (2, 20, 1001, 'Show.S01E01-OLD', 1, 'g2', 'grabbed', '2020-01-02')",
            [],
        )
        .unwrap();

        // Newest overall is the Season 1 release...
        assert_eq!(latest_release_for(&conn, 20, None).unwrap().unwrap().id, 2);
        // ...but a Season 2 request only ever sees the Season 2 release.
        assert_eq!(
            latest_release_for(&conn, 20, Some(2)).unwrap().unwrap().id,
            1
        );
    }
}
