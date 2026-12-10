//! Steam store web API clients.
//!
//! Search: `GET https://store.steampowered.com/api/storesearch/?term=<q>&cc=<cc>&l=english`
//! Verified 2026-12-09: `{"total": n, "items": [{type,name,id,price?,tiny_image,metascore,platforms,...}]}`.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::cache::{APPDETAILS_TTL, JsonCache, SEARCH_TTL};
use crate::http::{HttpError, RateLimiter};

pub const STORE_BASE: &str = "https://store.steampowered.com";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Price {
    pub currency: String,
    /// Prices are in the smallest currency unit (cents).
    #[serde(default)]
    pub initial: Option<u64>,
    #[serde(rename = "final", default)]
    pub final_price: Option<u64>,
}

impl Price {
    pub fn discount_percent(&self) -> Option<u8> {
        let (i, f) = (self.initial?, self.final_price?);
        (i > 0 && f < i).then(|| (100 - f * 100 / i) as u8)
    }

    /// Human-readable final price, e.g. "24.99 USD".
    pub fn display(&self) -> Option<String> {
        let f = self.final_price?;
        Some(format!("{}.{:02} {}", f / 100, f % 100, self.currency))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Platforms {
    #[serde(default)]
    pub windows: bool,
    #[serde(default)]
    pub mac: bool,
    #[serde(default)]
    pub linux: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchItem {
    pub id: u32,
    pub name: String,
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub price: Option<Price>,
    #[serde(default)]
    pub tiny_image: Option<String>,
    #[serde(default)]
    pub metascore: Option<String>,
    #[serde(default)]
    pub platforms: Platforms,
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    #[serde(default)]
    items: Vec<SearchItem>,
}

/// Parse a `storesearch` response body.
pub fn parse_search(body: &str) -> Result<Vec<SearchItem>, serde_json::Error> {
    Ok(serde_json::from_str::<SearchResponse>(body)?.items)
}

/// The subset of `appdetails` that kettle uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppDetails {
    pub name: String,
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub is_free: bool,
    #[serde(default)]
    pub platforms: Platforms,
    #[serde(default)]
    pub header_image: Option<String>,
    #[serde(default)]
    pub price_overview: Option<Price>,
}

/// Parse an `appdetails?appids=<id>` body. `Ok(None)` when Steam reports
/// `success: false` (delisted, region-locked or not an app).
pub fn parse_appdetails(appid: u32, body: &str) -> Result<Option<AppDetails>, serde_json::Error> {
    #[derive(Deserialize)]
    struct Entry {
        success: bool,
        data: Option<AppDetails>,
    }
    let mut map: std::collections::HashMap<String, Entry> = serde_json::from_str(body)?;
    Ok(map
        .remove(&appid.to_string())
        .filter(|e| e.success)
        .and_then(|e| e.data))
}

#[derive(Debug, Clone)]
pub struct StoreClient {
    http: reqwest::Client,
    base: String,
    cache: Option<JsonCache>,
    limiter: Arc<RateLimiter>,
    details_limiter: Arc<RateLimiter>,
}

impl StoreClient {
    pub fn new(http: reqwest::Client, cache: Option<JsonCache>) -> Self {
        Self::with_base(http, cache, STORE_BASE)
    }

    pub fn with_base(http: reqwest::Client, cache: Option<JsonCache>, base: impl Into<String>) -> Self {
        Self {
            http,
            base: base.into(),
            cache,
            // The store API throttles at roughly 200 requests / 5 min; stay well under.
            limiter: Arc::new(RateLimiter::new(Duration::from_millis(500))),
            // appdetails is limited to ~200 requests per 5 minutes.
            details_limiter: Arc::new(RateLimiter::new(Duration::from_millis(1500))),
        }
    }

    /// Store details for one app (cached 6 h, including "not found").
    pub async fn app_details(&self, appid: u32, cc: &str) -> Result<Option<AppDetails>, HttpError> {
        let key = format!("{cc}-{appid}");
        if let Some(cache) = &self.cache
            && let Some(cached) = cache.get::<Option<AppDetails>>("appdetails", &key, APPDETAILS_TTL).await
        {
            return Ok(cached);
        }
        self.details_limiter.acquire().await;
        let resp = self
            .http
            .get(format!("{}/api/appdetails", self.base))
            .query(&[("appids", appid.to_string().as_str()), ("cc", cc)])
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(HttpError::Status(resp.status()));
        }
        let details = parse_appdetails(appid, &resp.text().await?)?;
        if let Some(cache) = &self.cache {
            cache.put("appdetails", &key, &details).await;
        }
        Ok(details)
    }

    /// Search the store by name. `cc` is a two-letter country code for prices.
    pub async fn search(&self, term: &str, cc: &str) -> Result<Vec<SearchItem>, HttpError> {
        let term = term.trim();
        if term.is_empty() {
            return Ok(Vec::new());
        }
        let key = format!("{cc}-{}", term.to_lowercase());
        if let Some(cache) = &self.cache
            && let Some(items) = cache.get("storesearch", &key, SEARCH_TTL).await
        {
            return Ok(items);
        }

        self.limiter.acquire().await;
        let resp = self
            .http
            .get(format!("{}/api/storesearch/", self.base))
            .query(&[("term", term), ("cc", cc), ("l", "english")])
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(HttpError::Status(resp.status()));
        }
        let items = parse_search(&resp.text().await?)?;
        if let Some(cache) = &self.cache {
            cache.put("storesearch", &key, &items).await;
        }
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HADES: &str = include_str!("../../tests/fixtures/storesearch_hades.json");
    const EMPTY: &str = include_str!("../../tests/fixtures/storesearch_empty.json");

    #[test]
    fn parses_search_fixture() {
        let items = parse_search(HADES).unwrap();
        assert_eq!(items.len(), 10);
        let hades = items.iter().find(|i| i.id == 1145360).unwrap();
        assert_eq!(hades.name, "Hades");
        assert_eq!(hades.kind, "app");
        assert!(hades.platforms.windows && !hades.platforms.linux);
        let price = hades.price.as_ref().unwrap();
        assert_eq!(price.currency, "USD");
        assert_eq!(price.display().as_deref(), Some("24.99 USD"));
        assert_eq!(price.discount_percent(), None);
        // Items without a price (free / unreleased) still parse.
        assert!(items.iter().any(|i| i.price.is_none()));
    }

    #[test]
    fn parses_empty_fixture() {
        assert!(parse_search(EMPTY).unwrap().is_empty());
    }

    #[test]
    fn parses_appdetails_fixtures() {
        let terraria = parse_appdetails(105600, include_str!("../../tests/fixtures/appdetails_105600.json"))
            .unwrap()
            .unwrap();
        assert_eq!(terraria.name, "Terraria");
        assert_eq!(terraria.kind, "game");
        assert!(terraria.platforms.linux && terraria.platforms.windows);
        assert_eq!(terraria.price_overview.unwrap().final_price, Some(999));

        let hades = parse_appdetails(1145360, include_str!("../../tests/fixtures/appdetails_1145360.json"))
            .unwrap()
            .unwrap();
        assert!(!hades.platforms.linux);

        assert_eq!(parse_appdetails(1, include_str!("../../tests/fixtures/appdetails_invalid.json")).unwrap(), None);
        // Asking for a different id than the body contains is "not found", not a panic.
        assert_eq!(parse_appdetails(2, include_str!("../../tests/fixtures/appdetails_invalid.json")).unwrap(), None);
    }

    #[test]
    fn discount() {
        let p = Price { currency: "EUR".into(), initial: Some(2000), final_price: Some(500) };
        assert_eq!(p.discount_percent(), Some(75));
        assert_eq!(p.display().as_deref(), Some("5.00 EUR"));
    }
}
