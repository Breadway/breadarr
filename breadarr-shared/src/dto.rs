use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaItemSummary {
    pub id: i64,
    pub kind: String,
    pub title: String,
    pub year: Option<i64>,
    pub monitored: bool,
    pub episode_count: i64,
    pub missing_count: i64,
    /// Monitored episodes only, excluding specials unless enabled.
    /// None when decoding a response from an older daemon.
    #[serde(default)]
    pub monitored_episode_count: Option<i64>,
    /// Movies have file rows, not episode rows.
    #[serde(default)]
    pub movie_has_file: Option<bool>,
    #[serde(default)]
    pub poster_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpisodeSummary {
    pub id: i64,
    pub season_number: i64,
    pub episode_number: i64,
    pub title: Option<String>,
    pub air_date: Option<String>,
    pub monitored: bool,
    pub has_file: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaItemDetail {
    pub id: i64,
    pub kind: String,
    pub title: String,
    pub year: Option<i64>,
    pub monitored: bool,
    pub root_folder: String,
    pub episodes: Vec<EpisodeSummary>,
    #[serde(default)]
    pub movie_has_file: Option<bool>,
    #[serde(default)]
    pub poster_url: Option<String>,
    #[serde(default)]
    pub overview: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseSummary {
    pub id: i64,
    pub media_title: String,
    pub raw_title: String,
    pub score: Option<f64>,
    pub status: String,
    pub grabbed_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewQueueEntry {
    pub id: i64,
    pub raw_release_title: String,
    pub candidate_media_title: Option<String>,
    pub confidence: f64,
    pub status: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StalledGrab {
    pub release_id: i64,
    pub media_item_id: i64,
    pub media_title: String,
    /// Episode the grab targets, when the release names one, plus its
    /// season and episode numbers for display. None for movies and
    /// season packs.
    pub episode_id: Option<i64>,
    pub season_number: Option<i64>,
    pub episode_number: Option<i64>,
    pub raw_title: String,
    pub grabbed_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaxedSearchTarget {
    pub media_item_id: i64,
    pub media_title: String,
    /// The episode this search target is for (None for movies), with
    /// its season and episode numbers for display.
    pub episode_id: Option<i64>,
    pub season_number: Option<i64>,
    pub episode_number: Option<i64>,
    pub search_count: i64,
    pub last_searched_at: Option<String>,
}

/// The daily "why don't I have this yet" answer: grabs that have been
/// sitting without importing longer than expected, how deep the review
/// queue has backed up, and search targets that have been failing every
/// attempt for so long their backoff has hit its ceiling.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StuckReport {
    pub stalled_grabs: Vec<StalledGrab>,
    pub review_queue_depth: i64,
    pub maxed_out_search_targets: Vec<MaxedSearchTarget>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub external_id: String,
    pub title: String,
    pub year: Option<i64>,
    /// Poster artwork URL for catalog browsing. Defaults to `None` on
    /// decode so an older daemon response without the field still parses.
    #[serde(default)]
    pub poster_url: Option<String>,
    #[serde(default)]
    pub overview: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddSeriesRequest {
    pub tvdb_id: String,
    pub title: String,
    pub year: Option<i64>,
    pub aliases: Vec<String>,
    pub root_folder: String,
    #[serde(default)]
    pub poster_url: Option<String>,
    #[serde(default)]
    pub overview: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddSeriesResponse {
    pub media_item_id: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddMovieRequest {
    pub tmdb_id: String,
    pub title: String,
    pub year: Option<i64>,
    pub root_folder: String,
    #[serde(default)]
    pub poster_url: Option<String>,
    #[serde(default)]
    pub overview: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddMovieResponse {
    pub media_item_id: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchNowResult {
    pub targets: usize,
    pub searched: usize,
    pub grabbed: usize,
    pub errors: usize,
    pub source_exhausted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalendarEntry {
    pub media_item_id: i64,
    pub media_title: String,
    pub season_number: i64,
    pub episode_number: i64,
    pub title: Option<String>,
    pub air_date: String,
    pub monitored: bool,
    pub has_file: bool,
}

/// Cheap liveness payload for unauthenticated `GET /health`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthStatus {
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthDetail {
    pub status: String,
    pub last_grab_cycle: Option<CycleInfo>,
    pub last_import_cycle: Option<CycleInfo>,
    pub last_search_cycle: Option<CycleInfo>,
    pub last_upgrade_cycle: Option<CycleInfo>,
    pub last_transcode_cycle: Option<CycleInfo>,
    pub search_halted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CycleInfo {
    pub at: chrono::DateTime<chrono::Utc>,
    pub ok: bool,
    pub detail: String,
}

/// One file flagged by a `media_file_probe` category: reused across every
/// flag list in `LibraryHealthReport` so a client can render them all with
/// the same widget.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlaggedFile {
    pub episode_file_id: i64,
    pub media_item_id: i64,
    pub episode_id: Option<i64>,
    pub media_title: String,
    pub episode_label: Option<String>,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateGroup {
    pub media_item_id: i64,
    pub episode_id: Option<i64>,
    pub media_title: String,
    pub episode_label: Option<String>,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodecCount {
    pub codec: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibrarySummary {
    pub total_files: i64,
    pub total_size_bytes: i64,
    pub probed_files: i64,
    pub by_video_codec: Vec<CodecCount>,
    pub sd_count: i64,
    pub hd_720p_count: i64,
    pub full_hd_1080p_count: i64,
    pub uhd_4k_count: i64,
    pub pct_with_subtitles: f64,
}

/// One search result scored (or gate-rejected) for manual review: the
/// same candidate a search cycle would evaluate automatically, surfaced
/// before a grab decision is made instead of after. `link`/`guid`/
/// `source_id` are carried through so a chosen candidate can be grabbed
/// directly without re-searching.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseCandidate {
    pub raw_title: String,
    pub link: String,
    pub guid: String,
    pub source_id: i64,
    pub source_name: String,
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
    pub size_bytes: Option<u64>,
    /// `None` when gate-rejected; `rejected_reason` explains why.
    pub score: Option<f32>,
    pub rejected_reason: Option<String>,
    pub resolution: Option<u32>,
    pub is_repack: bool,
    pub is_season_pack: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrabCandidateRequest {
    pub raw_title: String,
    pub link: String,
    pub guid: String,
    pub source_id: i64,
    /// Explicit operator confirmation that a gate rejected release should
    /// be grabbed anyway. Defaults to false so older clients cannot
    /// override the gate by omission.
    #[serde(default)]
    pub override_gate: bool,
    /// The fetch time gate verdict echoed by the picker, when rejected.
    /// The server re-derives the verdict from the candidate fields below
    /// and also honours this echo for batch dependent reasons (such as a
    /// better resolution existing in the original search batch) that a
    /// single grab reevaluation cannot reproduce.
    #[serde(default)]
    pub rejected_reason: Option<String>,
    #[serde(default)]
    pub seeders: Option<u32>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
}

/// Every scoring axis `QualityProfile::Weights` has, mirrored 1:1 for the
/// wire: used both to show the currently-effective (defaults-plus-stored-
/// override) values and to submit a full replacement set when the user
/// edits one.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct WeightsDto {
    pub seeder: f32,
    pub resolution_tier: f32,
    pub source_tier: f32,
    pub codec_tier: f32,
    pub bit_depth: f32,
    pub container: f32,
    pub group_allowlist: f32,
    pub repack: f32,
    pub hdr: f32,
    pub dub: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QualityProfileSummary {
    pub id: i64,
    pub name: String,
    pub kind: String,
    /// Always the fully-resolved values (built-in defaults with any stored
    /// override already applied): never a partial/sparse object, so the
    /// TUI always has something concrete to display and re-submit.
    pub weights: WeightsDto,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateQualityProfileWeightsRequest {
    pub weights: WeightsDto,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryHealthReport {
    pub corrupt_files: Vec<FlaggedFile>,
    pub under_quality_files: Vec<FlaggedFile>,
    pub no_subtitle_files: Vec<FlaggedFile>,
    pub no_english_audio_files: Vec<FlaggedFile>,
    pub non_english_default_audio_files: Vec<FlaggedFile>,
    pub duplicate_groups: Vec<DuplicateGroup>,
    pub summary: LibrarySummary,
}

// ---------------------------------------------------------------------------
// User request portal (Jellyfin-backed sign-in + media requests)
// ---------------------------------------------------------------------------

/// The signed-in user as the portal knows them. Deliberately no tokens or
/// password material: `is_admin` is the only authorization-relevant field a
/// client sees, and the server re-derives it on every request from the
/// session, never from client input.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortalUser {
    pub username: String,
    pub is_admin: bool,
    pub jellyfin_user_id: Option<String>,
    /// Optional browser-facing Jellyfin launch URL, separate from the daemon connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortalLoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortalLoginResponse {
    pub user: PortalUser,
}

/// A user's request to acquire a show or movie. Status is the persisted
/// lifecycle (`pending` -> `approved` -> `downloading` -> `available`, or
/// `disapproved`/`cancelled`), while `download`/`quality` are live
/// enrichment computed at read time from qBittorrent and the probe tables.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaRequestSummary {
    pub id: i64,
    pub username: String,
    pub kind: String,
    pub title: String,
    pub year: Option<i64>,
    #[serde(default)]
    pub poster_url: Option<String>,
    pub scope: String,
    /// Every season this request covers, for a series request. Empty for a
    /// movie or an explicit all seasons request.
    #[serde(default)]
    pub season_numbers: Vec<i64>,
    pub note: Option<String>,
    pub status: String,
    pub admin_note: Option<String>,
    pub media_item_id: Option<i64>,
    pub created_at: String,
    pub decided_at: Option<String>,
    /// Latest release breadarr grabbed for this request, if any: the raw
    /// release name plus its own lifecycle status (`grabbed`,
    /// `downloading`, `imported`, `upgraded`, `failed`).
    pub release_raw_title: Option<String>,
    pub release_status: Option<String>,
    pub release_score: Option<f64>,
    pub download: Option<RequestDownload>,
    pub quality: Option<RequestQuality>,
}

/// Live transfer state for a request's grabbed torrent, read from
/// qBittorrent on each API call: never persisted, so a stale speed can't
/// outlive the daemon's view of the torrent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestDownload {
    /// qBittorrent's own torrent state string (`downloading`, `stalledDL`,
    /// `uploading`, ...) or a breadarr-side placeholder (`searching`,
    /// `queued`) when no torrent is attached yet.
    pub state: String,
    /// 0.0 - 1.0.
    pub progress: f64,
    pub download_speed_bps: u64,
    /// Seconds remaining, when qBittorrent reports a real ETA.
    pub eta_secs: Option<u64>,
    pub size_bytes: Option<i64>,
    pub downloaded_bytes: Option<i64>,
    pub seeders: Option<i64>,
}

/// What breadarr actually grabbed: parsed from the release title first,
/// then replaced by ffprobe's ground truth once the file has been imported
/// and probed. Every field is optional since a request may not have reached
/// a grab yet, and a title parser never knows everything.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RequestQuality {
    pub resolution: Option<String>,
    pub source: Option<String>,
    pub video_codec: Option<String>,
    pub bit_depth: Option<u32>,
    pub container: Option<String>,
    pub audio_langs: Option<String>,
    pub subtitle_langs: Option<String>,
    pub size_bytes: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateMediaRequest {
    pub kind: String,
    pub external_id: String,
    pub title: String,
    pub year: Option<i64>,
    #[serde(default)]
    pub poster_url: Option<String>,
    #[serde(default)]
    pub overview: Option<String>,
    pub scope: String,
    /// `None` for a movie or an all-seasons request. Kept for single
    /// season requests from older clients.
    pub season_number: Option<i64>,
    /// Every selected season for a series request. Empty means a movie or
    /// an explicit all seasons request. When non-empty it takes
    /// precedence over `season_number`.
    #[serde(default)]
    pub season_numbers: Vec<i64>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisapproveMediaRequest {
    pub reason: Option<String>,
}

/// One regular season of a series in the catalog, with its episode count
/// and aired date range: fed by TVDB episode metadata so the portal
/// request modal can offer real seasons instead of a bare number input.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortalSeasonSummary {
    pub season_number: i64,
    pub episode_count: i64,
    pub first_air_date: Option<String>,
    pub latest_air_date: Option<String>,
}

/// One catalog hit for the portal's "Discover & Request" search, merged
/// with what breadarr already knows: `in_library` suppresses a duplicate
/// request for something already owned, `request_status` shows an existing
/// request instead of letting the user submit it twice.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortalCatalogResult {
    pub kind: String,
    pub external_id: String,
    pub title: String,
    pub year: Option<i64>,
    /// Poster artwork URL so household users can recognize a title by eye
    /// instead of by catalog number. The portal renders the artwork and
    /// never the `external_id` it arrived with.
    #[serde(default)]
    pub poster_url: Option<String>,
    #[serde(default)]
    pub overview: Option<String>,
    pub in_library: bool,
    pub request_status: Option<String>,
}
