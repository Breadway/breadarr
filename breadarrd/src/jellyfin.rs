use anyhow::{bail, Context, Result};

/// The parts of a Jellyfin user account breadarr's portal cares about. The
/// access token Jellyfin returns is deliberately not kept: breadarr only
/// needs to know *who* signed in once, then issues its own session cookie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JellyfinUser {
    pub id: String,
    pub name: String,
    pub is_administrator: bool,
}

#[derive(Clone)]
pub struct JellyfinClient {
    base_url: String,
    api_key: String,
    client: reqwest::Client,
}

impl JellyfinClient {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            api_key: api_key.into(),
            // No total timeout is reqwest's default: fine for a one-shot
            // debug command, but the daemon's background loop holds the DB
            // mutex across this call, so a stalled connection here would
            // hang the whole daemon indefinitely.
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .expect("reqwest client build"),
        }
    }

    pub async fn refresh_library(&self) -> Result<()> {
        let resp = self
            .client
            .post(format!("{}/Library/Refresh", self.base_url))
            .header("X-Emby-Token", &self.api_key)
            .send()
            .await
            .context("jellyfin library refresh request failed")?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            bail!("jellyfin library refresh failed: status={status} body={body:?}");
        }
        Ok(())
    }

    /// Counts sessions Jellyfin is actively transcoding for right now (as
    /// opposed to direct-play/direct-stream, which cost the GPU nothing):
    /// used to throttle the AV1 batch-transcode worker back so it doesn't
    /// contend with a real viewer for the same encode/decode engines.
    /// `TranscodingInfo` is only present on a session object while that
    /// session is actually transcoding.
    pub async fn active_transcode_sessions(&self) -> Result<usize> {
        let resp = self
            .client
            .get(format!("{}/Sessions", self.base_url))
            .header("X-Emby-Token", &self.api_key)
            .send()
            .await
            .context("jellyfin sessions request failed")?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            bail!("jellyfin sessions request failed: status={status} body={body:?}");
        }

        let sessions: Vec<serde_json::Value> =
            resp.json().await.context("failed to parse jellyfin sessions response")?;
        Ok(sessions
            .iter()
            .filter(|s| !s["TranscodingInfo"].is_null())
            .count())
    }

    /// Verifies a username/password pair against Jellyfin's own
    /// `Users/AuthenticateByName` endpoint: the portal never stores a
    /// Jellyfin password or hashes one itself, it just asks the server that
    /// already owns those accounts. `api_key` isn't needed for this call
    /// (the user's credentials are the authentication), but the client is
    /// reused so one Jellyfin connection config drives both.
    ///
    /// A 401 is a normal wrong-password outcome and is reported as a plain
    /// error message; anything else non-2xx is a real server/network
    /// failure and keeps its status/body for the log.
    pub async fn authenticate_by_name(
        &self,
        username: &str,
        password: &str,
    ) -> Result<JellyfinUser> {
        let authorization = format!(
            "MediaBrowser Client=\"breadarr\", Device=\"web\", DeviceId=\"breadarr-web\", Version=\"{}\"",
            env!("CARGO_PKG_VERSION")
        );
        let resp = self
            .client
            .post(format!("{}/Users/AuthenticateByName", self.base_url))
            .header("X-Emby-Authorization", authorization)
            .json(&serde_json::json!({ "Username": username, "Pw": password }))
            .send()
            .await
            .context("jellyfin authenticate request failed")?;

        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            bail!("invalid Jellyfin username or password");
        }
        if !status.is_success() {
            bail!("jellyfin authenticate failed: status={status} body={body:?}");
        }
        parse_authenticate_response(&body)
    }
}

/// Pure parser for Jellyfin's `AuthenticateByName` response, split out so
/// the field-extraction contract is testable without a live server. Jellyfin
/// nests the account under `User`, with the admin flag under
/// `User.Policy.IsAdministrator`.
fn parse_authenticate_response(body: &str) -> Result<JellyfinUser> {
    let value: serde_json::Value =
        serde_json::from_str(body).context("jellyfin authenticate response was not valid JSON")?;
    let user = &value["User"];
    let id = user["Id"]
        .as_str()
        .context("jellyfin authenticate response is missing User.Id")?;
    let name = user["Name"]
        .as_str()
        .context("jellyfin authenticate response is missing User.Name")?;
    Ok(JellyfinUser {
        id: id.to_string(),
        name: name.to_string(),
        is_administrator: user["Policy"]["IsAdministrator"].as_bool().unwrap_or(false),
    })
}

#[cfg(test)]
mod tests {
    use super::parse_authenticate_response;

    #[test]
    fn parses_user_id_name_and_admin_policy() {
        let body = r#"{
            "AccessToken": "secret",
            "ServerId": "abc",
            "User": {
                "Id": "f1e2d3",
                "Name": "riley",
                "Policy": { "IsAdministrator": true }
            }
        }"#;
        let user = parse_authenticate_response(body).unwrap();
        assert_eq!(user.id, "f1e2d3");
        assert_eq!(user.name, "riley");
        assert!(user.is_administrator);
    }

    #[test]
    fn non_admin_and_missing_policy_default_to_false() {
        let body = r#"{"User":{"Id":"x","Name":"maya","Policy":{}}}"#;
        assert!(!parse_authenticate_response(body).unwrap().is_administrator);
        let body = r#"{"User":{"Id":"x","Name":"maya"}}"#;
        assert!(!parse_authenticate_response(body).unwrap().is_administrator);
    }

    #[test]
    fn rejects_a_body_without_a_user_object() {
        assert!(parse_authenticate_response("{}").is_err());
        assert!(parse_authenticate_response("not json").is_err());
    }
}
