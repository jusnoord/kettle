//! Exercise the HTTP clients against a tiny local server serving recorded fixtures.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use kettle_core::cache::JsonCache;
use kettle_core::steam::protondb::{ProtonDbClient, Tier};
use kettle_core::steam::store::StoreClient;
use kettle_core::steam::storefront::StorefrontClient;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Serve fixtures by path prefix; anything else is a 404. Returns base URL and hit counter.
async fn serve() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            counter.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("").to_string();
                let (status, body) = if path.to_lowercase().starts_with("/api/storesearch/?term=hades") {
                    ("200 OK", include_str!("fixtures/storesearch_hades.json"))
                } else if path.starts_with("/api/featuredcategories?cc=us") {
                    ("200 OK", include_str!("fixtures/featuredcategories.json"))
                } else if path.starts_with("/IStoreBrowseService/GetItems/v1/?input_json=") {
                    ("200 OK", include_str!("fixtures/storebrowse_getitems.json"))
                } else if path == "/IWishlistService/GetWishlist/v1/?steamid=76561197960287930" {
                    ("200 OK", include_str!("fixtures/wishlist.json"))
                } else if path == "/api/v1/reports/summaries/1145360.json" {
                    ("200 OK", include_str!("fixtures/protondb_1145360.json"))
                } else {
                    ("404 Not Found", "")
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    (base, hits)
}

fn tmp_cache(name: &str) -> JsonCache {
    let dir = std::env::temp_dir().join(format!("kettle-it-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    JsonCache::new(dir)
}

#[tokio::test]
async fn store_search_and_cache() {
    let (base, hits) = serve().await;
    let client = StoreClient::with_base(kettle_core::http::client(), Some(tmp_cache("store")), &base);
    let items = client.search("Hades", "us").await.unwrap();
    assert_eq!(items.len(), 10);
    // Second call is served from the cache.
    let again = client.search("hades", "us").await.unwrap();
    assert_eq!(items, again);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    // Empty query never hits the network.
    assert!(client.search("  ", "us").await.unwrap().is_empty());
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn protondb_found_missing_and_cached() {
    let (base, hits) = serve().await;
    let client = ProtonDbClient::with_base(kettle_core::http::client(), Some(tmp_cache("pdb")), &base);
    let s = client.summary(1145360).await.unwrap().unwrap();
    assert_eq!(s.tier, Tier::Platinum);
    assert_eq!(client.summary(42).await.unwrap(), None);
    // Both results (including the 404) are cached.
    assert!(client.summary(1145360).await.unwrap().is_some());
    assert_eq!(client.summary(42).await.unwrap(), None);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn storefront_featured_items_wishlist() {
    let (base, hits) = serve().await;
    let client = StorefrontClient::with_bases(kettle_core::http::client(), Some(tmp_cache("front")), &base, &base);
    let f = client.featured("us").await.unwrap();
    assert_eq!(f.specials.len(), 4);
    assert_eq!(client.featured("us").await.unwrap(), f, "cached");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let items = client.items(&[413150, 3797790, 570], "us").await.unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(hits.load(Ordering::SeqCst), 2, "one batched request");
    let again = client.items(&[413150], "us").await.unwrap();
    assert_eq!(again[0].name, "Stardew Valley");
    assert_eq!(hits.load(Ordering::SeqCst), 2, "items are cached per app");

    let w = client.wishlist(76561197960287930, false).await.unwrap();
    assert_eq!(w.len(), 3);
    client.wishlist(76561197960287930, false).await.unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 3);
}
