use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Deserialize;

use super::{EpisodeInfo, SeriesSearchResult};

/// TVDB v4 JWTs are valid for roughly a month; refresh well before that so
/// clock skew or early invalidation on their end doesn't strand us.
const TOKEN_TTL: Duration = Duration::from_secs(20 * 60 * 60);

pub struct TvdbClient {
    api_key: String,
    client: reqwest::Client,
    token: Mutex<Option<(String, Instant)>>,
}

#[derive(Deserialize)]
struct SearchItem {
    tvdb_id: Option<String>,
    name: Option<String>,
    year: Option<String>,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    translations: std::collections::HashMap<String, String>,
    /// Search result artwork fields (TVDB API v4 `SearchResult`): a
    /// ready to render poster URL under any of these names depending on
    /// how the record was indexed.
    #[serde(default)]
    image_url: Option<String>,
    #[serde(default)]
    thumbnail: Option<String>,
    #[serde(default)]
    posters: Vec<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    overviews: std::collections::HashMap<String, String>,
}

/// First usable artwork URL in provider preference order. Only absolute
/// https URLs pass: a catalog response must never smuggle a script or
/// data URL into an `<img src>`.
fn clean_poster_url(candidates: impl IntoIterator<Item = Option<String>>) -> Option<String> {
    candidates
        .into_iter()
        .flatten()
        .map(|u| u.trim().to_string())
        .find(|u| u.starts_with("https://"))
}

fn clean_overview(overview: Option<String>) -> Option<String> {
    overview.filter(|o| !o.trim().is_empty())
}

impl SearchItem {
    fn into_result(self) -> Option<SeriesSearchResult> {
        let original = self.name?;
        let name = self
            .translations
            .get("eng")
            .filter(|name| !name.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| original.clone());
        let mut aliases = self.aliases;
        if name != original && !aliases.contains(&original) {
            aliases.push(original);
        }
        let poster_url = clean_poster_url([
            self.image_url,
            self.posters.into_iter().next(),
            self.thumbnail,
        ]);
        let overview = clean_overview(
            self.overviews
                .get("eng")
                .filter(|o| !o.trim().is_empty())
                .cloned()
                .or(self.overview),
        );
        Some(SeriesSearchResult {
            external_id: self.tvdb_id?,
            name,
            year: self.year.and_then(|y| y.parse().ok()),
            aliases,
            poster_url,
            overview,
        })
    }
}

/// Canonical series metadata looked up by TVDB id: used at request approval
/// so the library folder/title comes from TVDB, not from whatever title the
/// requesting user typed into the request form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesInfo {
    pub name: String,
    pub year: Option<u32>,
}

impl TvdbClient {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            // No total timeout is reqwest's default; the background loop
            // holds the DB mutex across calls into this client, so a
            // stalled connection would hang the whole daemon.
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .expect("reqwest client build"),
            token: Mutex::new(None),
        }
    }

    async fn token(&self) -> Result<String> {
        let cached = self.token.lock().unwrap().clone();
        if let Some((token, obtained_at)) = cached {
            if obtained_at.elapsed() < TOKEN_TTL {
                return Ok(token);
            }
        }

        #[derive(Deserialize)]
        struct LoginResponse {
            data: LoginData,
        }
        #[derive(Deserialize)]
        struct LoginData {
            token: String,
        }

        let resp: LoginResponse = self
            .client
            .post("https://api4.thetvdb.com/v4/login")
            .json(&serde_json::json!({ "apikey": self.api_key }))
            .send()
            .await
            .context("tvdb login request failed")?
            .error_for_status()
            .context("tvdb login returned an error status")?
            .json()
            .await
            .context("tvdb login response was not valid JSON")?;

        *self.token.lock().unwrap() = Some((resp.data.token.clone(), Instant::now()));
        Ok(resp.data.token)
    }

    pub async fn search_series(&self, query: &str) -> Result<Vec<SeriesSearchResult>> {
        let token = self.token().await?;

        #[derive(Deserialize)]
        struct SearchResponse {
            data: Vec<SearchItem>,
        }

        let resp: SearchResponse = self
            .client
            .get("https://api4.thetvdb.com/v4/search")
            .bearer_auth(token)
            .query(&[("query", query), ("type", "series")])
            .send()
            .await
            .context("tvdb search request failed")?
            .error_for_status()
            .context("tvdb search returned an error status")?
            .json()
            .await
            .context("tvdb search response was not valid JSON")?;

        Ok(resp
            .data
            .into_iter()
            .filter_map(SearchItem::into_result)
            .collect())
    }

    /// Canonical name/year for a TVDB series id (`GET /series/{id}`).
    pub async fn series_by_id(&self, series_id: &str) -> Result<SeriesInfo> {
        #[derive(Deserialize)]
        struct Response {
            data: Data,
        }
        #[derive(Deserialize)]
        struct Data {
            name: String,
            #[serde(default)]
            year: Option<serde_json::Value>,
        }

        let token = self.token().await?;
        let resp: Response = self
            .client
            .get(format!("https://api4.thetvdb.com/v4/series/{series_id}"))
            .bearer_auth(token)
            .send()
            .await
            .context("tvdb series request failed")?
            .error_for_status()
            .context("tvdb series returned an error status")?
            .json()
            .await
            .context("tvdb series response was not valid JSON")?;

        Ok(SeriesInfo {
            name: resp.data.name,
            // TVDB has returned `year` as both a string and a number over
            // time, so accept either rather than lose the year on a shape
            // change.
            year: resp.data.year.and_then(|v| {
                v.as_u64()
                    .map(|n| n as u32)
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            }),
        })
    }

    pub async fn episodes(&self, series_id: &str) -> Result<Vec<EpisodeInfo>> {        #[derive(Deserialize)]
        struct EpisodesResponse {
            data: EpisodesData,
        }
        #[derive(Deserialize)]
        struct EpisodesData {
            episodes: Vec<EpisodeItem>,
        }
        #[derive(Deserialize)]
        struct EpisodeItem {
            #[serde(rename = "seasonNumber")]
            season_number: u32,
            number: u32,
            #[serde(rename = "absoluteNumber")]
            absolute_number: Option<u32>,
            name: Option<String>,
            aired: Option<String>,
        }

        // TVDB's plain `/episodes/default` returns names in the show's
        // original airing language: for a lot of anime that's Japanese,
        // with no English name at all (verified live: entire shows came
        // back Japanese-only). `/episodes/default/eng` is the same episode
        // list (same numbering/air-date fields) but with TVDB's own
        // crowd-sourced English translation substituted in for `name`
        // wherever one exists: a real translation, not a guess, so it's
        // tried first and only falls back to the original-language
        // endpoint if TVDB has no English data for this show at all.
        let token = self.token().await?;
        let fetch = |url: String| {
            let client = self.client.clone();
            let token = token.clone();
            async move {
                client
                    .get(url)
                    .bearer_auth(token)
                    .send()
                    .await
                    .context("tvdb episodes request failed")?
                    .error_for_status()
                    .context("tvdb episodes returned an error status")?
                    .json::<EpisodesResponse>()
                    .await
                    .context("tvdb episodes response was not valid JSON")
            }
        };

        let resp = match fetch(format!(
            "https://api4.thetvdb.com/v4/series/{series_id}/episodes/default/eng"
        ))
        .await
        {
            Ok(resp) => resp,
            Err(_) => {
                fetch(format!(
                    "https://api4.thetvdb.com/v4/series/{series_id}/episodes/default"
                ))
                .await?
            }
        };

        Ok(resp
            .data
            .episodes
            .into_iter()
            .map(|e| EpisodeInfo {
                season_number: e.season_number,
                episode_number: e.number,
                absolute_number: e.absolute_number.filter(|&n| n != 0),
                title: e.name,
                air_date: e.aired,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_english_translation_and_preserves_original_name() {
        let item: SearchItem = serde_json::from_value(serde_json::json!({
            "tvdb_id": "293088", "name": "ワンパンマン", "year": "2015",
            "translations": {"eng": "One Punch Man"}, "aliases": ["One-Punch Man"]
        }))
        .unwrap();
        let result = item.into_result().unwrap();
        assert_eq!(result.name, "One Punch Man");
        assert!(result.aliases.contains(&"ワンパンマン".to_string()));
        assert!(result.aliases.contains(&"One-Punch Man".to_string()));
    }

    #[test]
    fn carries_poster_and_english_overview_when_present() {
        let item: SearchItem = serde_json::from_value(serde_json::json!({
            "tvdb_id": "78804", "name": "Doctor Who", "year": "2005",
            "image_url": "https://artworks.thetvdb.com/banners/poster.jpg",
            "posters": ["https://artworks.thetvdb.com/banners/other.jpg"],
            "overviews": {"eng": "A traveller in time and space."},
            "overview": "Original language synopsis."
        }))
        .unwrap();
        let result = item.into_result().unwrap();
        assert_eq!(
            result.poster_url.as_deref(),
            Some("https://artworks.thetvdb.com/banners/poster.jpg")
        );
        assert_eq!(result.overview.as_deref(), Some("A traveller in time and space."));
    }

    #[test]
    fn falls_back_to_posters_list_and_plain_overview() {
        let item: SearchItem = serde_json::from_value(serde_json::json!({
            "tvdb_id": "1", "name": "Show",
            "posters": ["https://artworks.thetvdb.com/banners/p.jpg"],
            "overviews": {"eng": "  "},
            "overview": "Plain synopsis."
        }))
        .unwrap();
        let result = item.into_result().unwrap();
        assert_eq!(
            result.poster_url.as_deref(),
            Some("https://artworks.thetvdb.com/banners/p.jpg")
        );
        assert_eq!(result.overview.as_deref(), Some("Plain synopsis."));
    }

    #[test]
    fn unsafe_or_blank_artwork_becomes_none() {
        let item: SearchItem = serde_json::from_value(serde_json::json!({
            "tvdb_id": "1", "name": "Show",
            "image_url": "javascript:alert(1)",
            "thumbnail": " ",
            "overview": ""
        }))
        .unwrap();
        let result = item.into_result().unwrap();
        assert_eq!(result.poster_url, None);
        assert_eq!(result.overview, None);
    }

    #[test]
    fn falls_back_to_original_without_english_translation() {
        let item: SearchItem = serde_json::from_value(serde_json::json!({
            "tvdb_id": "1", "name": "Original", "translations": {"eng": ""}
        }))
        .unwrap();
        assert_eq!(item.into_result().unwrap().name, "Original");
    }
}
