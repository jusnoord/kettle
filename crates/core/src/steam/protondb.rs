//! ProtonDB summary client (unofficial API).
//!
//! `GET https://www.protondb.com/api/v1/reports/summaries/<appid>.json`
//! Verified 2026-12-09: `{bestReportedTier, confidence, score, tier, total, trendingTier}`;
//! returns 404 for games without reports.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::cache::{JsonCache, PROTONDB_TTL};
use crate::http::{HttpError, RateLimiter};

pub const PROTONDB_BASE: &str = "https://www.protondb.com";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Platinum,
    Gold,
    Silver,
    Bronze,
    Borked,
    Pending,
    Native,
    #[serde(other)]
    Unknown,
}

impl Tier {
    pub fn label(self) -> &'static str {
        match self {
            Tier::Platinum => "Platinum",
            Tier::Gold => "Gold",
            Tier::Silver => "Silver",
            Tier::Bronze => "Bronze",
            Tier::Borked => "Borked",
            Tier::Pending => "Pending",
            Tier::Native => "Native",
            Tier::Unknown => "Unknown",
        }
    }
}

impl fmt::Display for Tier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub tier: Tier,
    #[serde(default)]
    pub best_reported_tier: Option<Tier>,
    #[serde(default)]
    pub trending_tier: Option<Tier>,
    /// e.g. "strong", "good", "moderate", "low", "inadequate".
    #[serde(default)]
    pub confidence: String,
    #[serde(default)]
    pub score: f64,
    /// Number of reports.
    #[serde(default)]
    pub total: u32,
}

pub fn parse_summary(body: &str) -> Result<Summary, serde_json::Error> {
    serde_json::from_str(body)
}

#[derive(Debug, Clone)]
pub struct ProtonDbClient {
    http: reqwest::Client,
    base: String,
    cache: Option<JsonCache>,
    limiter: Arc<RateLimiter>,
}

impl ProtonDbClient {
    pub fn new(http: reqwest::Client, cache: Option<JsonCache>) -> Self {
        Self::with_base(http, cache, PROTONDB_BASE)
    }

    pub fn with_base(http: reqwest::Client, cache: Option<JsonCache>, base: impl Into<String>) -> Self {
        Self {
            http,
            base: base.into(),
            cache,
            // Unofficial community API: be gentle (max ~5 req/s), rely on the 24 h cache.
            limiter: Arc::new(RateLimiter::new(Duration::from_millis(200))),
        }
    }

    /// Fetch the summary for an app. `Ok(None)` means ProtonDB has no reports for it.
    /// Both outcomes are cached for 24 h.
    pub async fn summary(&self, appid: u32) -> Result<Option<Summary>, HttpError> {
        let key = appid.to_string();
        if let Some(cache) = &self.cache
            && let Some(cached) = cache.get::<Option<Summary>>("protondb", &key, PROTONDB_TTL).await
        {
            return Ok(cached);
        }

        self.limiter.acquire().await;
        let resp = self
            .http
            .get(format!("{}/api/v1/reports/summaries/{appid}.json", self.base))
            .send()
            .await?;
        let summary = match resp.status() {
            reqwest::StatusCode::NOT_FOUND => None,
            s if s.is_success() => Some(parse_summary(&resp.text().await?)?),
            s => return Err(HttpError::Status(s)),
        };
        if let Some(cache) = &self.cache {
            cache.put("protondb", &key, &summary).await;
        }
        Ok(summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fixture() {
        let s = parse_summary(include_str!("../../tests/fixtures/protondb_1145360.json")).unwrap();
        assert_eq!(s.tier, Tier::Platinum);
        assert_eq!(s.confidence, "strong");
        assert_eq!(s.total, 765);
        assert_eq!(s.trending_tier, Some(Tier::Platinum));
    }

    #[test]
    fn unknown_tier_does_not_fail() {
        let s = parse_summary(r#"{"tier":"diamond","total":3}"#).unwrap();
        assert_eq!(s.tier, Tier::Unknown);
        assert_eq!(s.confidence, "");
    }
}
