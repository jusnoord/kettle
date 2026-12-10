//! Store front: the home page lists (`featuredcategories`), batch store data for any
//! set of apps (`IStoreBrowseService/GetItems`: name, price, art, Deck rating) and
//! the user's wishlist (`IWishlistService/GetWishlist`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::cache::{APPDETAILS_TTL, FEATURED_TTL, JsonCache};
use crate::http::{HttpError, RateLimiter};

pub const STORE_BASE: &str = "https://store.steampowered.com";
pub const API_BASE: &str = "https://api.steampowered.com";
/// New store assets live under hashed paths here (the old CDN paths 404 for them).
pub const ASSET_BASE: &str = "https://shared.akamai.steamstatic.com/store_item_assets/";
const WISHLIST_TTL: Duration = Duration::from_secs(1800);
/// GetItems accepts many ids; keep URLs a sane length.
const BATCH: usize = 40;

/// The store page for an app (for "View in store").
pub fn store_page(appid: u32) -> String {
    format!("{STORE_BASE}/app/{appid}")
}

// ---- featured -----------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeaturedItem {
    pub appid: u32,
    pub name: String,
    pub discount_percent: u8,
    /// Cents; `None` when there's no price (free / unreleased).
    pub original_price: Option<u64>,
    pub final_price: Option<u64>,
    pub currency: String,
    pub header_image: String,
    pub linux: bool,
}

impl FeaturedItem {
    pub fn price_label(&self) -> Option<String> {
        match self.final_price {
            Some(0) => Some("Free".into()),
            Some(c) => Some(format_money(c, &self.currency)),
            None => None,
        }
    }

    pub fn original_label(&self) -> Option<String> {
        (self.discount_percent > 0).then(|| self.original_price.map(|c| format_money(c, &self.currency))).flatten()
    }
}

/// `1583, "USD"` → `$15.83`; other currencies as `15.83 EUR`.
pub fn format_money(cents: u64, currency: &str) -> String {
    let amount = format!("{}.{:02}", cents / 100, cents % 100);
    match currency {
        "USD" | "" => format!("${amount}"),
        "GBP" => format!("£{amount}"),
        "EUR" => format!("{amount}€"),
        c => format!("{amount} {c}"),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Featured {
    pub specials: Vec<FeaturedItem>,
    pub top_sellers: Vec<FeaturedItem>,
    pub new_releases: Vec<FeaturedItem>,
    pub coming_soon: Vec<FeaturedItem>,
}

#[derive(Deserialize)]
struct RawCategory {
    #[serde(default)]
    items: Vec<RawFeatured>,
}

#[derive(Deserialize)]
struct RawFeatured {
    id: u32,
    #[serde(rename = "type", default)]
    kind: u32,
    #[serde(default)]
    name: String,
    #[serde(default)]
    discount_percent: u8,
    original_price: Option<u64>,
    final_price: Option<u64>,
    #[serde(default)]
    currency: String,
    #[serde(default)]
    header_image: String,
    #[serde(default)]
    linux_available: bool,
}

/// Valve hardware listed like apps (Steam Deck, Steam Frame, Steam Machine, Steam
/// Controller, Valve Index, Steam Link). Top Sellers is full of them; they're ads.
/// New hardware needs adding here.
const HARDWARE_APPS: &[u32] = &[1675200, 4165890, 4165910, 353370, 1059530, 1059550, 1059570, 353380];

pub fn parse_featured(body: &str) -> Result<Featured, serde_json::Error> {
    let raw: HashMap<String, serde_json::Value> = serde_json::from_str(body)?;
    let list = |key: &str| -> Vec<FeaturedItem> {
        let Some(cat) = raw.get(key).and_then(|v| RawCategory::deserialize(v).ok()) else {
            return Vec::new();
        };
        let mut seen = std::collections::HashSet::new();
        cat.items
            .into_iter()
            // type 0 = app; others are bundles/packages without an app page.
            .filter(|i| i.kind == 0 && !HARDWARE_APPS.contains(&i.id) && seen.insert(i.id))
            .map(|i| FeaturedItem {
                appid: i.id,
                name: i.name,
                discount_percent: i.discount_percent,
                original_price: i.original_price,
                final_price: i.final_price,
                currency: i.currency,
                header_image: i.header_image,
                linux: i.linux_available,
            })
            .collect()
    };
    Ok(Featured {
        specials: list("specials"),
        top_sellers: list("top_sellers"),
        new_releases: list("new_releases"),
        coming_soon: list("coming_soon"),
    })
}

// ---- store items --------------------------------------------------------------------

/// Steam Deck compatibility rating.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Deck {
    #[default]
    Unknown,
    Unsupported,
    Playable,
    Verified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorePrice {
    pub final_cents: u64,
    pub original_cents: Option<u64>,
    pub discount_pct: u8,
    pub formatted_final: String,
    pub formatted_original: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreItem {
    pub appid: u32,
    pub name: String,
    pub is_free: bool,
    pub price: Option<StorePrice>,
    pub linux: bool,
    pub deck: Deck,
    /// Full URLs.
    pub header_url: Option<String>,
    pub cover_url: Option<String>,
}

impl StoreItem {
    pub fn price_label(&self) -> Option<String> {
        if self.is_free {
            return Some("Free".into());
        }
        self.price.as_ref().map(|p| p.formatted_final.clone())
    }
}

#[derive(Deserialize)]
struct RawItems {
    #[serde(default)]
    response: RawItemsResponse,
}

#[derive(Deserialize, Default)]
struct RawItemsResponse {
    #[serde(default)]
    store_items: Vec<RawItem>,
}

#[derive(Deserialize)]
struct RawItem {
    #[serde(default)]
    appid: u32,
    #[serde(default)]
    success: u32,
    #[serde(default)]
    name: String,
    #[serde(default)]
    is_free: bool,
    best_purchase_option: Option<RawPurchase>,
    assets: Option<RawAssets>,
    platforms: Option<RawPlatforms>,
}

#[derive(Deserialize)]
struct RawPurchase {
    final_price_in_cents: Option<String>,
    original_price_in_cents: Option<String>,
    #[serde(default)]
    discount_pct: u8,
    #[serde(default)]
    formatted_final_price: String,
    formatted_original_price: Option<String>,
}

#[derive(Deserialize)]
struct RawAssets {
    asset_url_format: Option<String>,
    header: Option<String>,
    library_capsule: Option<String>,
}

#[derive(Deserialize)]
struct RawPlatforms {
    #[serde(default)]
    steamos_linux: bool,
    #[serde(default)]
    steam_deck_compat_category: u8,
}

pub fn parse_items(body: &str) -> Result<Vec<StoreItem>, serde_json::Error> {
    let raw: RawItems = serde_json::from_str(body)?;
    Ok(raw
        .response
        .store_items
        .into_iter()
        .filter(|i| i.success == 1 && i.appid != 0)
        .map(|i| {
            let url = |file: &Option<String>| {
                let format = i.assets.as_ref()?.asset_url_format.as_ref()?;
                let file = file.as_ref()?;
                Some(format!("{ASSET_BASE}{}", format.replace("${FILENAME}", file)))
            };
            let (header_url, cover_url) = match &i.assets {
                Some(a) => (url(&a.header), url(&a.library_capsule)),
                None => (None, None),
            };
            let price = i.best_purchase_option.and_then(|p| {
                Some(StorePrice {
                    final_cents: p.final_price_in_cents?.parse().ok()?,
                    original_cents: p.original_price_in_cents.and_then(|c| c.parse().ok()),
                    discount_pct: p.discount_pct,
                    formatted_final: p.formatted_final_price,
                    formatted_original: p.formatted_original_price,
                })
            });
            let (linux, deck) = match &i.platforms {
                Some(p) => (
                    p.steamos_linux,
                    match p.steam_deck_compat_category {
                        1 => Deck::Unsupported,
                        2 => Deck::Playable,
                        3 => Deck::Verified,
                        _ => Deck::Unknown,
                    },
                ),
                None => (false, Deck::Unknown),
            };
            StoreItem { appid: i.appid, name: i.name, is_free: i.is_free, price, linux, deck, header_url, cover_url }
        })
        .collect())
}

// ---- wishlist -----------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WishlistEntry {
    pub appid: u32,
    pub priority: u32,
    pub date_added: u64,
}

#[derive(Deserialize)]
struct RawWishlist {
    #[serde(default)]
    response: RawWishlistResponse,
}

#[derive(Deserialize, Default)]
struct RawWishlistResponse {
    #[serde(default)]
    items: Vec<WishlistEntry>,
}

/// Wishlist in the user's order. Empty for an empty *or private* wishlist (Steam
/// answers both the same way).
pub fn parse_wishlist(body: &str) -> Result<Vec<WishlistEntry>, serde_json::Error> {
    let mut items = serde_json::from_str::<RawWishlist>(body)?.response.items;
    items.sort_by_key(|i| (i.priority == 0, i.priority, std::cmp::Reverse(i.date_added)));
    Ok(items)
}

// ---- client -------------------------------------------------------------------------

#[derive(Clone)]
pub struct StorefrontClient {
    http: reqwest::Client,
    store_base: String,
    api_base: String,
    cache: Option<JsonCache>,
    limiter: Arc<RateLimiter>,
}

impl StorefrontClient {
    pub fn new(http: reqwest::Client, cache: Option<JsonCache>) -> Self {
        Self::with_bases(http, cache, STORE_BASE, API_BASE)
    }

    pub fn with_bases(
        http: reqwest::Client,
        cache: Option<JsonCache>,
        store_base: impl Into<String>,
        api_base: impl Into<String>,
    ) -> Self {
        Self {
            http,
            store_base: store_base.into(),
            api_base: api_base.into(),
            cache,
            limiter: Arc::new(RateLimiter::new(Duration::from_millis(500))),
        }
    }

    async fn get_text(&self, url: String, query: &[(&str, &str)]) -> Result<String, HttpError> {
        self.limiter.acquire().await;
        let resp = self.http.get(url).query(query).send().await?;
        if !resp.status().is_success() {
            return Err(HttpError::Status(resp.status()));
        }
        Ok(resp.text().await?)
    }

    /// Home page lists (cached 1 h).
    pub async fn featured(&self, cc: &str) -> Result<Featured, HttpError> {
        if let Some(c) = &self.cache
            && let Some(f) = c.get::<Featured>("featured", cc, FEATURED_TTL).await
        {
            return Ok(f);
        }
        let body =
            self.get_text(format!("{}/api/featuredcategories", self.store_base), &[("cc", cc), ("l", "english")]).await?;
        let f = parse_featured(&body).map_err(HttpError::from)?;
        if let Some(c) = &self.cache {
            c.put("featured", cc, &f).await;
        }
        Ok(f)
    }

    /// Store data for apps (each cached 6 h). Unknown apps are left out.
    pub async fn items(&self, appids: &[u32], cc: &str) -> Result<Vec<StoreItem>, HttpError> {
        let mut out = Vec::new();
        let mut missing = Vec::new();
        for &id in appids {
            let key = format!("{cc}-{id}");
            match &self.cache {
                Some(c) => match c.get::<StoreItem>("storeitem", &key, APPDETAILS_TTL).await {
                    Some(i) => out.push(i),
                    None => missing.push(id),
                },
                None => missing.push(id),
            }
        }
        for chunk in missing.chunks(BATCH) {
            let input = serde_json::json!({
                "ids": chunk.iter().map(|id| serde_json::json!({ "appid": id })).collect::<Vec<_>>(),
                "context": { "language": "english", "country_code": cc.to_uppercase() },
                "data_request": { "include_assets": true, "include_platforms": true },
            })
            .to_string();
            let body = self
                .get_text(format!("{}/IStoreBrowseService/GetItems/v1/", self.api_base), &[("input_json", &input)])
                .await?;
            for item in parse_items(&body).map_err(HttpError::from)? {
                if let Some(c) = &self.cache {
                    c.put("storeitem", &format!("{cc}-{}", item.appid), &item).await;
                }
                out.push(item);
            }
        }
        Ok(out)
    }

    /// The user's wishlist (cached 30 min). Needs a public profile.
    pub async fn wishlist(&self, steam_id: u64, fresh: bool) -> Result<Vec<WishlistEntry>, HttpError> {
        let key = steam_id.to_string();
        if !fresh
            && let Some(c) = &self.cache
            && let Some(w) = c.get::<Vec<WishlistEntry>>("wishlist", &key, WISHLIST_TTL).await
        {
            return Ok(w);
        }
        let body = self
            .get_text(format!("{}/IWishlistService/GetWishlist/v1/", self.api_base), &[("steamid", &key)])
            .await?;
        let w = parse_wishlist(&body).map_err(HttpError::from)?;
        if let Some(c) = &self.cache {
            c.put("wishlist", &key, &w).await;
        }
        Ok(w)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    #[test]
    fn featured() {
        let f = parse_featured(&fixture("featuredcategories.json")).unwrap();
        assert_eq!(f.specials.len(), 4);
        // The recording's top sellers: Steam Deck (hardware), two games, a duplicate.
        assert_eq!(f.top_sellers.len(), 2, "hardware and duplicates removed");
        assert_eq!(f.coming_soon.len(), 4);
        let s = &f.specials[0];
        assert_eq!((s.appid, s.discount_percent), (3797790, 12));
        assert_eq!(s.price_label().as_deref(), Some("$15.83"));
        assert_eq!(s.original_label().as_deref(), Some("$17.99"));
        assert!(s.header_image.starts_with("https://"));
        assert_eq!(format_money(500, "EUR"), "5.00€");
        let hw = r#"{"top_sellers":{"items":[
            {"id":1675200,"type":0,"name":"Steam Deck"},
            {"id":4165910,"type":0,"name":"Steam Machine"},
            {"id":413150,"type":0,"name":"Stardew Valley"}]}}"#;
        let f = parse_featured(hw).unwrap();
        assert_eq!(f.top_sellers.iter().map(|i| i.appid).collect::<Vec<_>>(), [413150]);
    }

    #[test]
    fn items() {
        let items = parse_items(&fixture("storebrowse_getitems.json")).unwrap();
        let by = |id| items.iter().find(|i| i.appid == id).unwrap();
        let abyssal = by(3797790);
        assert_eq!(abyssal.price.as_ref().unwrap().discount_pct, 12);
        assert_eq!(abyssal.price_label().as_deref(), Some("$15.83"));
        assert!(abyssal.header_url.as_ref().unwrap().contains("/0317f192a4788b0e304605f2c5eae13b04deb011/header.jpg"));
        assert!(abyssal.header_url.as_ref().unwrap().starts_with(ASSET_BASE));
        let sdv = by(413150);
        assert!(sdv.linux);
        assert_eq!(sdv.deck, Deck::Verified);
        assert!(sdv.cover_url.as_ref().unwrap().ends_with("steam/apps/413150/library_600x900.jpg?t=1786554168"));
        assert!(sdv.price.as_ref().unwrap().original_cents.is_none());
        let dota = by(570);
        assert!(dota.is_free);
        assert_eq!(dota.price_label().as_deref(), Some("Free"));
    }

    #[test]
    fn wishlist() {
        let w = parse_wishlist(&fixture("wishlist.json")).unwrap();
        // Ranked first (priority 1, 2…), unranked (0) last.
        assert_eq!(w.iter().map(|e| e.appid).collect::<Vec<_>>(), [413150, 1145360, 570]);
        assert!(parse_wishlist(&fixture("wishlist_empty.json")).unwrap().is_empty());
    }
}
