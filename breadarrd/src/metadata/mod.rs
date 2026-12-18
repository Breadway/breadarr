pub mod anime_map;
pub mod tmdb;
pub mod tvdb;

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

/// Catalog artwork is a display hint only. Keep only canonical artwork
/// origins and strip query strings so credentials are never saved or sent.
pub fn web_poster_url(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    if raw.len() > 2048 {
        return None;
    }
    let mut url = reqwest::Url::parse(raw).ok()?;
    let valid_path = match url.host_str() {
        Some("image.tmdb.org") => url.path().starts_with("/t/p/"),
        Some("artworks.thetvdb.com" | "thetvdb.com") => url.path().starts_with("/banners/"),
        _ => false,
    };
    if url.scheme() != "https"
        || !valid_path
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    url.set_query(None);
    url.set_fragment(None);
    Some(url.into())
}

pub fn web_overview(raw: Option<&str>) -> Option<String> {
    let value = raw?.trim();
    (!value.is_empty()).then(|| value.chars().take(2000).collect())
}

pub fn save_web_artwork(
    conn: &Connection,
    media_id: i64,
    poster_url: Option<&str>,
    overview: Option<&str>,
) -> Result<()> {
    let poster = web_poster_url(poster_url);
    let overview = web_overview(overview);
    if poster.is_some() || overview.is_some() {
        conn.execute(
            "UPDATE media_item SET poster_url = COALESCE(?2, poster_url), overview = COALESCE(?3, overview) WHERE id = ?1",
            params![media_id, poster, overview],
        )?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct SeriesSearchResult {
    pub external_id: String,
    pub name: String,
    pub year: Option<u32>,
    pub aliases: Vec<String>,
    /// Full poster image URL when the provider carries artwork for this
    /// series. `None` means no usable artwork, never an empty string.
    pub poster_url: Option<String>,
    /// Short synopsis in the provider's default or English wording.
    pub overview: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MovieSearchResult {
    pub external_id: String,
    pub title: String,
    pub year: Option<u32>,
    /// Full poster image URL when TMDB carries artwork for this movie.
    pub poster_url: Option<String>,
    pub overview: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EpisodeInfo {
    pub season_number: u32,
    pub episode_number: u32,
    pub absolute_number: Option<u32>,
    pub title: Option<String>,
    pub air_date: Option<String>,
}

/// Inserts a series and its full episode list into the library, using a
/// TVDB series id as the source of episode data. Returns the new
/// `media_item.id`.
///
/// Split into a fetch step and a write step (see [`insert_series`]) rather
/// than one function that both awaits and holds `conn`, because a caller
/// using `Mutex<Connection>` (e.g. an axum handler) can't hold a sync
/// `MutexGuard` across an `.await` point: this convenience wrapper is only
/// safe for callers with an owned, unshared `Connection` (e.g. the debug
/// CLI commands).
#[allow(clippy::too_many_arguments)]
pub async fn add_series(
    conn: &Connection,
    tvdb: &tvdb::TvdbClient,
    tvdb_series_id: &str,
    title: &str,
    year: Option<u32>,
    aliases: &[String],
    root_folder: &str,
    quality_profile_id: i64,
) -> Result<i64> {
    let episodes = tvdb.episodes(tvdb_series_id).await?;
    insert_series(
        conn,
        tvdb_series_id,
        title,
        year,
        aliases,
        root_folder,
        quality_profile_id,
        &episodes,
    )
}

/// TVDB/TMDB ids are positive integers. `"0"` and non-numeric strings
/// must not be stored: `0` would collide under the unique external-id
/// indexes the same way a parse-failure `unwrap_or_default()` used to.
pub(crate) fn parse_external_id(raw: &str) -> Option<i64> {
    raw.parse().ok().filter(|&id| id > 0)
}

fn existing_media_item_id(conn: &Connection, column: &str, value: i64) -> Result<Option<i64>> {
    debug_assert!(column == "tvdb_id" || column == "tmdb_id");
    let sql = format!("SELECT id FROM media_item WHERE {column} = ?1 ORDER BY id ASC LIMIT 1");
    conn.query_row(&sql, params![value], |row| row.get(0))
        .optional()
        .map_err(Into::into)
}

#[allow(clippy::too_many_arguments)]
pub fn insert_series(
    conn: &Connection,
    tvdb_series_id: &str,
    title: &str,
    year: Option<u32>,
    aliases: &[String],
    root_folder: &str,
    quality_profile_id: i64,
    episodes: &[EpisodeInfo],
) -> Result<i64> {
    let tvdb_id = parse_external_id(tvdb_series_id);
    if let Some(tvdb_id) = tvdb_id {
        if let Some(existing) = existing_media_item_id(conn, "tvdb_id", tvdb_id)? {
            return Ok(existing);
        }
    }

    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO media_item (kind, title, year, tvdb_id, monitored, quality_profile_id, root_folder)
         VALUES ('series', ?1, ?2, ?3, 1, ?4, ?5)",
        params![title, year, tvdb_id, quality_profile_id, root_folder],
    )?;
    let media_item_id = tx.last_insert_rowid();

    for alias in aliases {
        tx.execute(
            "INSERT INTO alias (media_item_id, text, source) VALUES (?1, ?2, 'tvdb')",
            params![media_item_id, alias],
        )?;
    }

    let mut seasons_seen = HashSet::new();
    for ep in episodes {
        // TVDB's "season 0" is a catch-all for specials: recaps, shorts,
        // and often a tie-in movie that's frequently already tracked as
        // its own separate `media_item` (verified live: Chainsaw Man's
        // season 0 included "Chainsaw Man – The Movie: Reze Arc", which
        // already exists as its own movie entry). Monitoring these by
        // default means the library never actually "completes" and the
        // missing-episode count is inflated with content the user was
        // never trying to acquire as episodes in the first place. Regular
        // seasons keep the previous default of monitored.
        let monitored = i64::from(ep.season_number != 0);
        if seasons_seen.insert(ep.season_number) {
            tx.execute(
                "INSERT OR IGNORE INTO season (media_item_id, season_number, monitored) VALUES (?1, ?2, ?3)",
                params![media_item_id, ep.season_number, monitored],
            )?;
        }
        tx.execute(
            "INSERT OR IGNORE INTO episode
                (media_item_id, season_number, episode_number, absolute_number, title, air_date, monitored, has_file)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)",
            params![
                media_item_id,
                ep.season_number,
                ep.episode_number,
                ep.absolute_number,
                ep.title,
                ep.air_date,
                monitored,
            ],
        )?;
    }

    tx.commit()?;
    Ok(media_item_id)
}

/// Outcome of reconciling one series' stored episode list against a fresh
/// TVDB fetch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EpisodeRefreshStats {
    /// Episodes TVDB knows about that the library did not.
    pub inserted: usize,
    /// Existing episodes whose title, air date or absolute number changed.
    pub updated: usize,
}

/// Reconciles a series' stored episode list with a fresh TVDB fetch.
///
/// Only inserts missing episodes and updates metadata on existing ones:
/// `monitored` and `has_file` are user/import state and are deliberately
/// left untouched, and episodes that disappeared from TVDB are kept rather
/// than deleted, so a TVDB renumbering can never orphan an imported file or
/// silently undo a user's monitoring choice. New regular-season episodes
/// default to monitored (same as [`insert_series`]), so the search loop
/// picks them up as missing content on its next cycle; new specials
/// (season 0) stay unmonitored for the same reason as there.
pub fn refresh_series_episodes(
    conn: &Connection,
    media_item_id: i64,
    episodes: &[EpisodeInfo],
) -> Result<EpisodeRefreshStats> {
    let tx = conn.unchecked_transaction()?;
    let mut stats = EpisodeRefreshStats::default();
    // Season rows already carry the user's season-level decision (the
    // monitor/unmonitor season routes update every episode too), so a new
    // episode must inherit it: defaulting to monitored would quietly
    // resurrect a season the user turned off.
    let mut season_monitored: HashMap<u32, i64> = HashMap::new();
    for ep in episodes {
        let monitored = match season_monitored.get(&ep.season_number) {
            Some(&monitored) => monitored,
            None => {
                let monitored = i64::from(ep.season_number != 0);
                tx.execute(
                    "INSERT OR IGNORE INTO season (media_item_id, season_number, monitored) VALUES (?1, ?2, ?3)",
                    params![media_item_id, ep.season_number, monitored],
                )?;
                let stored: i64 = tx.query_row(
                    "SELECT monitored FROM season WHERE media_item_id = ?1 AND season_number = ?2",
                    params![media_item_id, ep.season_number],
                    |row| row.get(0),
                )?;
                season_monitored.insert(ep.season_number, stored);
                stored
            }
        };
        let existing: Option<i64> = tx
            .query_row(
                "SELECT id FROM episode
                 WHERE media_item_id = ?1 AND season_number = ?2 AND episode_number = ?3",
                params![media_item_id, ep.season_number, ep.episode_number],
                |row| row.get(0),
            )
            .optional()?;
        match existing {
            None => {
                tx.execute(
                    "INSERT INTO episode
                        (media_item_id, season_number, episode_number, absolute_number, title, air_date, monitored, has_file)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)",
                    params![
                        media_item_id,
                        ep.season_number,
                        ep.episode_number,
                        ep.absolute_number,
                        ep.title,
                        ep.air_date,
                        monitored,
                    ],
                )?;
                stats.inserted += 1;
            }
            Some(id) => {
                // COALESCE keeps the stored value when TVDB has nothing to
                // say (a title that was announced but not yet named), and
                // the WHERE clause makes the row count mean "actually
                // changed" instead of "matched".
                let changed = tx.execute(
                    "UPDATE episode
                     SET absolute_number = COALESCE(?1, absolute_number),
                         title = COALESCE(?2, title),
                         air_date = COALESCE(?3, air_date)
                     WHERE id = ?4
                       AND (COALESCE(?1, absolute_number) IS NOT absolute_number
                         OR COALESCE(?2, title) IS NOT title
                         OR COALESCE(?3, air_date) IS NOT air_date)",
                    params![ep.absolute_number, ep.title, ep.air_date, id],
                )?;
                stats.updated += changed;
            }
        }
    }
    tx.commit()?;
    Ok(stats)
}

/// Inserts a movie into the library. No fetch step needed (unlike
/// `add_series`/`insert_series`): TMDB's movie search result already
/// carries everything a movie needs (title, year); there's no separate
/// episode-list call the way a series has.
pub fn insert_movie(
    conn: &Connection,
    tmdb_movie_id: &str,
    title: &str,
    year: Option<u32>,
    root_folder: &str,
    quality_profile_id: i64,
) -> Result<i64> {
    let tmdb_id = parse_external_id(tmdb_movie_id);
    if let Some(tmdb_id) = tmdb_id {
        if let Some(existing) = existing_media_item_id(conn, "tmdb_id", tmdb_id)? {
            return Ok(existing);
        }
    }

    conn.execute(
        "INSERT INTO media_item (kind, title, year, tmdb_id, monitored, quality_profile_id, root_folder)
         VALUES ('movie', ?1, ?2, ?3, 1, ?4, ?5)",
        params![title, year, tmdb_id, quality_profile_id, root_folder],
    )?;
    Ok(conn.last_insert_rowid())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    #[test]
    fn web_artwork_keeps_only_catalog_images_without_credentials() {
        assert_eq!(
            web_poster_url(Some("https://image.tmdb.org/t/p/w342/a.jpg?key=value#art")).as_deref(),
            Some("https://image.tmdb.org/t/p/w342/a.jpg")
        );
        assert_eq!(
            web_poster_url(Some("https://artworks.thetvdb.com/banners/a.jpg")).as_deref(),
            Some("https://artworks.thetvdb.com/banners/a.jpg")
        );
        for url in [
            "http://image.tmdb.org/t/p/a.jpg",
            "https://image.tmdb.org.example.org/t/p/a.jpg",
            "https://user@image.tmdb.org/t/p/a.jpg",
            "https://thetvdb.com/other",
            "https://image.tmdb.org:81/t/p/a.jpg",
        ] {
            assert_eq!(web_poster_url(Some(url)), None);
        }
    }

    fn conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        db::init(&conn).unwrap();
        conn
    }

    fn ep(season: u32, episode: u32) -> EpisodeInfo {
        EpisodeInfo {
            season_number: season,
            episode_number: episode,
            absolute_number: None,
            title: Some(format!("E{episode}")),
            air_date: Some("2020-01-01".into()),
        }
    }

    #[test]
    fn parse_external_id_rejects_zero_and_garbage() {
        assert_eq!(parse_external_id("550"), Some(550));
        assert_eq!(parse_external_id("0"), None);
        assert_eq!(parse_external_id("-12"), None);
        assert_eq!(parse_external_id("not-a-number"), None);
        assert_eq!(parse_external_id(""), None);
    }

    #[test]
    fn insert_series_writes_seasons_and_episodes_together() {
        let conn = conn();
        let id = insert_series(
            &conn,
            "12345",
            "Show",
            Some(2020),
            &["Alias".into()],
            "/tv/Show",
            1,
            &[ep(1, 1), ep(1, 2), ep(2, 1)],
        )
        .unwrap();

        let seasons: i64 = conn
            .query_row(
                "SELECT count(*) FROM season WHERE media_item_id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        let episodes: i64 = conn
            .query_row(
                "SELECT count(*) FROM episode WHERE media_item_id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        let aliases: i64 = conn
            .query_row(
                "SELECT count(*) FROM alias WHERE media_item_id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(seasons, 2);
        assert_eq!(episodes, 3);
        assert_eq!(aliases, 1);
    }

    #[test]
    fn insert_series_rolls_back_when_an_episode_insert_fails() {
        let conn = conn();
        conn.execute(
            "CREATE TRIGGER fail_episode BEFORE INSERT ON episode
             BEGIN SELECT RAISE(ABORT, 'boom'); END",
            [],
        )
        .unwrap();

        let err = insert_series(
            &conn,
            "99",
            "Show",
            None,
            &["A".into()],
            "/tv/Show",
            1,
            &[ep(1, 1)],
        );
        assert!(err.is_err());

        let items: i64 = conn
            .query_row("SELECT count(*) FROM media_item", [], |r| r.get(0))
            .unwrap();
        let seasons: i64 = conn
            .query_row("SELECT count(*) FROM season", [], |r| r.get(0))
            .unwrap();
        let aliases: i64 = conn
            .query_row("SELECT count(*) FROM alias", [], |r| r.get(0))
            .unwrap();
        assert_eq!(items, 0);
        assert_eq!(seasons, 0);
        assert_eq!(aliases, 0);
    }

    #[test]
    fn insert_series_is_idempotent_on_tvdb_id() {
        let conn = conn();
        let first = insert_series(
            &conn,
            "12345",
            "Show",
            None,
            &[],
            "/tv/Show",
            1,
            &[ep(1, 1)],
        )
        .unwrap();
        let second = insert_series(
            &conn,
            "12345",
            "Other Title",
            None,
            &[],
            "/tv/Other",
            1,
            &[],
        )
        .unwrap();
        assert_eq!(first, second);
        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM media_item WHERE tvdb_id = 12345",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn insert_movie_is_idempotent_on_tmdb_id() {
        let conn = conn();
        let first = insert_movie(&conn, "550", "Fight Club", Some(1999), "/movies", 2).unwrap();
        let second = insert_movie(&conn, "550", "Fight Club 2", Some(2000), "/movies", 2).unwrap();
        assert_eq!(first, second);
        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM media_item WHERE tmdb_id = 550",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }

    fn named_ep(season: u32, episode: u32, title: &str, air_date: &str) -> EpisodeInfo {
        EpisodeInfo {
            season_number: season,
            episode_number: episode,
            absolute_number: Some(episode),
            title: Some(title.into()),
            air_date: Some(air_date.into()),
        }
    }

    #[test]
    fn refresh_series_episodes_inserts_new_and_updates_metadata_only() {
        let conn = conn();
        let id = insert_series(
            &conn,
            "777",
            "Show",
            Some(2020),
            &[],
            "/tv/Show",
            1,
            &[named_ep(1, 1, "Pilot", "2020-01-01")],
        )
        .unwrap();
        // Imported file, user unmonitored it: both must survive a refresh.
        conn.execute(
            "UPDATE episode SET has_file = 1, monitored = 0 WHERE media_item_id = ?1",
            [id],
        )
        .unwrap();

        let stats = refresh_series_episodes(
            &conn,
            id,
            &[
                named_ep(1, 1, "Pilot (revised)", "2020-01-02"),
                named_ep(1, 2, "Second", "2020-01-09"),
                EpisodeInfo {
                    season_number: 0,
                    episode_number: 1,
                    absolute_number: None,
                    title: Some("Special".into()),
                    air_date: None,
                },
            ],
        )
        .unwrap();
        assert_eq!(
            stats,
            EpisodeRefreshStats {
                inserted: 2,
                updated: 1
            }
        );

        let (title, has_file, monitored): (Option<String>, i64, i64) = conn
            .query_row(
                "SELECT title, has_file, monitored FROM episode
                 WHERE media_item_id = ?1 AND season_number = 1 AND episode_number = 1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(title.as_deref(), Some("Pilot (revised)"));
        assert_eq!(has_file, 1);
        assert_eq!(monitored, 0);

        // New seasons are created; the specials season keeps the
        // specials-excluded default.
        let regular: i64 = conn
            .query_row(
                "SELECT monitored FROM season WHERE media_item_id = ?1 AND season_number = 1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        let specials: i64 = conn
            .query_row(
                "SELECT monitored FROM season WHERE media_item_id = ?1 AND season_number = 0",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(regular, 1);
        assert_eq!(specials, 0);

        // Running the same refresh again changes nothing.
        let again = refresh_series_episodes(
            &conn,
            id,
            &[
                named_ep(1, 1, "Pilot (revised)", "2020-01-02"),
                named_ep(1, 2, "Second", "2020-01-09"),
            ],
        )
        .unwrap();
        assert_eq!(again, EpisodeRefreshStats::default());
    }

    #[test]
    fn refresh_series_episodes_new_episode_inherits_season_monitoring() {
        let conn = conn();
        let id = insert_series(
            &conn,
            "779",
            "Show",
            None,
            &[],
            "/tv/Show",
            1,
            &[named_ep(1, 1, "One", "2020-01-01")],
        )
        .unwrap();
        // The user turned the whole season off (this also flips its
        // episodes, matching `set_season_monitored`).
        conn.execute(
            "UPDATE season SET monitored = 0 WHERE media_item_id = ?1",
            [id],
        )
        .unwrap();
        conn.execute(
            "UPDATE episode SET monitored = 0 WHERE media_item_id = ?1",
            [id],
        )
        .unwrap();

        refresh_series_episodes(
            &conn,
            id,
            &[named_ep(1, 1, "One", "2020-01-01"), named_ep(1, 2, "Two", "2020-01-08")],
        )
        .unwrap();

        let monitored: i64 = conn
            .query_row(
                "SELECT monitored FROM episode
                 WHERE media_item_id = ?1 AND season_number = 1 AND episode_number = 2",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(monitored, 0);
    }

    #[test]
    fn refresh_series_episodes_keeps_episodes_tvdb_dropped() {
        let conn = conn();
        let id = insert_series(
            &conn,
            "778",
            "Show",
            None,
            &[],
            "/tv/Show",
            1,
            &[named_ep(1, 1, "One", "2020-01-01"), named_ep(1, 2, "Two", "2020-01-08")],
        )
        .unwrap();

        // TVDB renumbered and now lists only a single episode.
        refresh_series_episodes(&conn, id, &[named_ep(1, 1, "One", "2020-01-01")]).unwrap();

        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM episode WHERE media_item_id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 2);
    }
}
