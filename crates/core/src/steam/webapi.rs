//! Official Steam Web API (needs the user's own key).
//!
//! - `IPlayerService/GetOwnedGames/v1/?key=&steamid=&include_appinfo=1&include_played_free_games=1`
//! - `ISteamUser/ResolveVanityURL/v1/?key=&vanityurl=`
//!
//! The key is sent as a query parameter, so request errors are stripped of their URL
//! before they can be displayed or logged.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::http::RateLimiter;

pub const WEBAPI_BASE: &str = "https://api.steampowered.com";

#[derive(Debug, Clone, thiserror::Error)]
pub enum WebApiError {
    #[error("the Steam Web API key was rejected")]
    InvalidKey,
    #[error("profile not found or private (set \"Game details\" to public in Steam privacy settings)")]
    PrivateOrMissing,
    #[error("request failed: {0}")]
    Request(String),
    #[error("unexpected HTTP status {0}")]
    Status(u16),
    #[error("could not parse response: {0}")]
    Parse(String),
}

impl From<reqwest::Error> for WebApiError {
    fn from(e: reqwest::Error) -> Self {
        WebApiError::Request(e.without_url().to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedGame {
    pub appid: u32,
    #[serde(default)]
    pub name: String,
    /// Minutes.
    #[serde(default)]
    pub playtime_forever: u64,
    #[serde(default)]
    pub rtime_last_played: u64,
    #[serde(default)]
    pub img_icon_url: String,
}

#[derive(Deserialize)]
struct OwnedGamesResponse {
    response: OwnedGamesInner,
}

#[derive(Deserialize)]
struct OwnedGamesInner {
    game_count: Option<u32>,
    #[serde(default)]
    games: Vec<OwnedGame>,
}

/// Parse a GetOwnedGames body. An empty `response` object means the profile's
/// game details are private (or the SteamID is wrong).
pub fn parse_owned_games(body: &str) -> Result<Vec<OwnedGame>, WebApiError> {
    let r: OwnedGamesResponse = serde_json::from_str(body).map_err(|e| WebApiError::Parse(e.to_string()))?;
    match r.response.game_count {
        None => Err(WebApiError::PrivateOrMissing),
        Some(_) => Ok(r.response.games),
    }
}

#[derive(Deserialize)]
struct VanityResponse {
    response: VanityInner,
}

#[derive(Deserialize)]
struct VanityInner {
    success: u32,
    steamid: Option<String>,
}

/// Parse ResolveVanityURL: `success == 1` carries the SteamID64, 42 is "no match".
pub fn parse_vanity(body: &str) -> Result<Option<u64>, WebApiError> {
    let r: VanityResponse = serde_json::from_str(body).map_err(|e| WebApiError::Parse(e.to_string()))?;
    if r.response.success != 1 {
        return Ok(None);
    }
    r.response
        .steamid
        .map(|s| s.parse().map_err(|_| WebApiError::Parse(format!("bad steamid {s:?}"))))
        .transpose()
}

/// What the user typed to identify their profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileInput {
    SteamId(u64),
    Vanity(String),
}

/// Accepts a SteamID64, `https://steamcommunity.com/profiles/<id>`,
/// `https://steamcommunity.com/id/<name>` or a bare custom URL name.
pub fn parse_profile_input(input: &str) -> Option<ProfileInput> {
    let s = input.trim().trim_end_matches('/');
    if s.is_empty() {
        return None;
    }
    if let Some(i) = s.find("/profiles/") {
        return s[i + 10..].split('/').next()?.parse().ok().map(ProfileInput::SteamId);
    }
    if let Some(i) = s.find("/id/") {
        let name = s[i + 4..].split('/').next()?;
        return (!name.is_empty()).then(|| ProfileInput::Vanity(name.to_string()));
    }
    if s.len() == 17 && s.starts_with("7656") && s.chars().all(|c| c.is_ascii_digit()) {
        return s.parse().ok().map(ProfileInput::SteamId);
    }
    let valid = s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    valid.then(|| ProfileInput::Vanity(s.to_string()))
}

#[derive(Debug, Clone)]
pub struct WebApiClient {
    http: reqwest::Client,
    base: String,
    limiter: Arc<RateLimiter>,
}

impl WebApiClient {
    pub fn new(http: reqwest::Client) -> Self {
        Self::with_base(http, WEBAPI_BASE)
    }

    pub fn with_base(http: reqwest::Client, base: impl Into<String>) -> Self {
        Self {
            http,
            base: base.into(),
            limiter: Arc::new(RateLimiter::new(Duration::from_secs(1))),
        }
    }

    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<String, WebApiError> {
        self.limiter.acquire().await;
        let resp = self.http.get(format!("{}{path}", self.base)).query(query).send().await?;
        match resp.status().as_u16() {
            200..=299 => Ok(resp.text().await?),
            401 | 403 => Err(WebApiError::InvalidKey),
            s => Err(WebApiError::Status(s)),
        }
    }

    pub async fn owned_games(&self, key: &str, steam_id: u64) -> Result<Vec<OwnedGame>, WebApiError> {
        let id = steam_id.to_string();
        let body = self
            .get(
                "/IPlayerService/GetOwnedGames/v1/",
                &[
                    ("key", key),
                    ("steamid", &id),
                    ("include_appinfo", "1"),
                    ("include_played_free_games", "1"),
                    ("format", "json"),
                ],
            )
            .await?;
        parse_owned_games(&body)
    }

    pub async fn resolve_vanity(&self, key: &str, name: &str) -> Result<Option<u64>, WebApiError> {
        let body = self
            .get("/ISteamUser/ResolveVanityURL/v1/", &[("key", key), ("vanityurl", name)])
            .await?;
        parse_vanity(&body)
    }

    /// Turn profile input into a SteamID64 (resolving custom URLs).
    pub async fn resolve_profile(&self, key: &str, input: &ProfileInput) -> Result<Option<u64>, WebApiError> {
        match input {
            ProfileInput::SteamId(id) => Ok(Some(*id)),
            ProfileInput::Vanity(name) => self.resolve_vanity(key, name).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_inputs() {
        use ProfileInput::*;
        assert_eq!(parse_profile_input("76561197960287930"), Some(SteamId(76561197960287930)));
        assert_eq!(
            parse_profile_input("https://steamcommunity.com/profiles/76561197960287930/"),
            Some(SteamId(76561197960287930))
        );
        assert_eq!(
            parse_profile_input("https://steamcommunity.com/id/gabelogannewell"),
            Some(Vanity("gabelogannewell".into()))
        );
        assert_eq!(parse_profile_input("gabelogannewell"), Some(Vanity("gabelogannewell".into())));
        assert_eq!(parse_profile_input("not a name!"), None);
        assert_eq!(parse_profile_input(""), None);
    }

    #[test]
    fn owned_games_private_profile() {
        assert!(matches!(parse_owned_games(r#"{"response":{}}"#), Err(WebApiError::PrivateOrMissing)));
        assert!(parse_owned_games(r#"{"response":{"game_count":0}}"#).unwrap().is_empty());
    }

    #[test]
    fn vanity() {
        assert_eq!(
            parse_vanity(r#"{"response":{"steamid":"76561197960287930","success":1}}"#).unwrap(),
            Some(76561197960287930)
        );
        assert_eq!(parse_vanity(r#"{"response":{"success":42,"message":"No match"}}"#).unwrap(), None);
    }
}
