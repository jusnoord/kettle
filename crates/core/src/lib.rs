//! Non-UI logic for kettle: Steam/ProtonDB web clients, caching, config.

pub mod cache;
pub mod config;
pub mod launch;
pub mod playtime;
pub mod http;
pub mod steam;

pub use http::HttpError;
pub mod backends;
