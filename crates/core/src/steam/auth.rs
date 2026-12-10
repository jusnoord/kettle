//! Secrets in the system keyring (Secret Service via zbus), plus login types.
//!
//! The Steam password is never stored by kettle: DepotDownloader keeps its own
//! refresh token (`-remember-password`). The keyring holds only the Steam Web API key.

use std::sync::{Arc, OnceLock};

use keyring_core::Entry;

const SERVICE: &str = "kettle";
const API_KEY_USER: &str = "steam-web-api-key";

#[derive(Debug, Clone, thiserror::Error)]
pub enum KeyringError {
    #[error("system keyring unavailable: {0}")]
    Unavailable(String),
    #[error("keyring error: {0}")]
    Other(String),
}

fn init_store() -> Result<(), KeyringError> {
    static INIT: OnceLock<Result<(), KeyringError>> = OnceLock::new();
    INIT.get_or_init(|| {
        let store = zbus_secret_service_keyring_store::Store::new()
            .map_err(|e| KeyringError::Unavailable(e.to_string()))?;
        keyring_core::set_default_store(store as Arc<_>);
        Ok(())
    })
    .clone()
}

fn entry() -> Result<Entry, KeyringError> {
    init_store()?;
    Entry::new(SERVICE, API_KEY_USER).map_err(|e| KeyringError::Other(e.to_string()))
}

/// Read the Web API key. `Ok(None)` if none is stored.
pub async fn load_api_key() -> Result<Option<String>, KeyringError> {
    blocking(|| match entry()?.get_password() {
        Ok(k) => Ok(Some(k)),
        Err(keyring_core::Error::NoEntry) => Ok(None),
        Err(e) => Err(KeyringError::Other(e.to_string())),
    })
    .await
}

pub async fn store_api_key(key: String) -> Result<(), KeyringError> {
    blocking(move || entry()?.set_password(&key).map_err(|e| KeyringError::Other(e.to_string()))).await
}

pub async fn delete_api_key() -> Result<(), KeyringError> {
    blocking(|| match entry()?.delete_credential() {
        Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
        Err(e) => Err(KeyringError::Other(e.to_string())),
    })
    .await
}

/// The keyring API is synchronous (D-Bus round trips): keep it off the UI/async threads.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, KeyringError> + Send + 'static,
) -> Result<T, KeyringError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| KeyringError::Other(e.to_string()))?
}

/// Steam Web API keys are 32 hex characters.
pub fn normalize_api_key(input: &str) -> Option<String> {
    let k = input.trim();
    (k.len() == 32 && k.chars().all(|c| c.is_ascii_hexdigit())).then(|| k.to_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_key_format() {
        assert_eq!(
            normalize_api_key(" 0123456789abcdef0123456789ABCDEF\n").as_deref(),
            Some("0123456789ABCDEF0123456789ABCDEF")
        );
        assert_eq!(normalize_api_key("short"), None);
        assert_eq!(normalize_api_key("0123456789abcdef0123456789abcdeg"), None);
    }
}

/// A QR code as a square grid of modules (quiet zone included), row-major.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct QrCode {
    pub size: usize,
    pub modules: Vec<bool>,
}

impl QrCode {
    /// Whether the module at column `x`, row `y` is dark.
    pub fn get(&self, x: usize, y: usize) -> bool {
        self.modules.get(y * self.size + x).copied().unwrap_or(false)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LoginMethod {
    /// Scan a QR code with the Steam mobile app.
    Qr,
    /// Account name + password (sent to DepotDownloader over stdin when it asks).
    Password { account: String },
}

/// Sends a line (password or Steam Guard code) to the login process's stdin.
/// Its `Debug` output never shows what is sent.
#[derive(Clone)]
pub struct LoginInput(pub tokio::sync::mpsc::Sender<String>);

impl std::fmt::Debug for LoginInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LoginInput(..)")
    }
}

impl LoginInput {
    /// Send a secret line. Returns false if the login process is gone.
    pub async fn send(&self, line: String) -> bool {
        self.0.send(line).await.is_ok()
    }
}

#[derive(Debug, Clone)]
pub enum LoginEvent {
    /// First event: a handle for answering prompts.
    Started(LoginInput),
    Status(String),
    Qr(QrCode),
    NeedPassword,
    NeedAuthenticatorCode,
    NeedEmailCode { email: Option<String> },
    CodeRejected,
    WaitingForMobileConfirmation,
    /// Logged in; DepotDownloader has stored its refresh token. The account name is
    /// known for password logins and sometimes for QR logins.
    Success { account: Option<String> },
    Failed(String),
}
