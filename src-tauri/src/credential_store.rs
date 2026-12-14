use std::fmt;

#[cfg(not(test))]
const SERVICE: &str = "ZaguanBlade";
#[cfg(not(test))]
const API_KEY_USERNAME: &str = "zaguan-cloud-api-key";
#[cfg(not(test))]
const TELEGRAM_TOKEN_USERNAME: &str = "zaguan-telegram-bot-token";
#[cfg(not(test))]
const OLLAMA_CLOUD_KEY_USERNAME: &str = "zaguan-ollama-cloud-api-key";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyringError {
    Unavailable(String),
}

impl fmt::Display for KeyringError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyringError::Unavailable(msg) => write!(f, "OS keyring unavailable: {msg}"),
        }
    }
}

impl std::error::Error for KeyringError {}

// Unit tests must never touch the user's real OS keyring: any test that saves
// a config with a fixture API key would silently replace the user's live
// credential. This actually happened in production — a 24-char test fixture
// overwrote a valid SSO key (docs/internal/2026-07-13-keyring-clobbered-by-tests.md).
// Tests operate on an in-memory store instead.
#[cfg(test)]
static TEST_API_KEY: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
#[cfg(test)]
static TEST_TELEGRAM_TOKEN: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
#[cfg(test)]
static TEST_OLLAMA_CLOUD_KEY: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

#[cfg(not(test))]
fn entry(username: &str) -> Result<keyring::Entry, KeyringError> {
    keyring::Entry::new(SERVICE, username).map_err(|e| KeyringError::Unavailable(e.to_string()))
}

#[cfg(not(test))]
fn load_secret(username: &str) -> Result<Option<String>, KeyringError> {
    let entry = entry(username)?;
    match entry.get_password() {
        Ok(value) if !value.trim().is_empty() => Ok(Some(value)),
        Ok(_) => Ok(None),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(KeyringError::Unavailable(error.to_string())),
    }
}

#[cfg(not(test))]
fn store_secret(username: &str, value: &str) -> Result<(), String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        delete_secret(username)?;
        return Ok(());
    }
    entry(username)
        .map_err(|e| e.to_string())?
        .set_password(trimmed)
        .map_err(|error| error.to_string())
}

#[cfg(not(test))]
fn delete_secret(username: &str) -> Result<(), String> {
    let entry = entry(username).map_err(|e| e.to_string())?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(not(test))]
pub fn load_api_key_result() -> Result<Option<String>, KeyringError> {
    load_secret(API_KEY_USERNAME)
}

#[cfg(not(test))]
pub fn load_api_key() -> Option<String> {
    load_api_key_result().ok().flatten()
}

#[cfg(not(test))]
pub fn store_api_key(api_key: &str) -> Result<(), String> {
    store_secret(API_KEY_USERNAME, api_key)
}

#[cfg(not(test))]
pub fn delete_api_key() {
    let _ = delete_secret(API_KEY_USERNAME);
}

#[cfg(not(test))]
pub fn delete_api_key_result() -> Result<(), String> {
    delete_secret(API_KEY_USERNAME)
}

#[cfg(not(test))]
pub fn load_telegram_bot_token() -> Result<Option<String>, KeyringError> {
    load_secret(TELEGRAM_TOKEN_USERNAME)
}

#[cfg(not(test))]
pub fn store_telegram_bot_token(token: &str) -> Result<(), String> {
    store_secret(TELEGRAM_TOKEN_USERNAME, token)
}

#[cfg(not(test))]
pub fn delete_telegram_bot_token() -> Result<(), String> {
    delete_secret(TELEGRAM_TOKEN_USERNAME)
}

#[cfg(not(test))]
pub fn load_ollama_cloud_api_key() -> Result<Option<String>, KeyringError> {
    load_secret(OLLAMA_CLOUD_KEY_USERNAME)
}

#[cfg(not(test))]
pub fn store_ollama_cloud_api_key(key: &str) -> Result<(), String> {
    store_secret(OLLAMA_CLOUD_KEY_USERNAME, key)
}

#[cfg(not(test))]
pub fn delete_ollama_cloud_api_key() -> Result<(), String> {
    delete_secret(OLLAMA_CLOUD_KEY_USERNAME)
}

#[cfg(test)]
pub fn load_api_key_result() -> Result<Option<String>, KeyringError> {
    Ok(TEST_API_KEY
        .lock()
        .unwrap()
        .clone()
        .filter(|api_key| !api_key.trim().is_empty()))
}

#[cfg(test)]
pub fn load_api_key() -> Option<String> {
    load_api_key_result().ok().flatten()
}

#[cfg(test)]
pub fn store_api_key(api_key: &str) -> Result<(), String> {
    let trimmed = api_key.trim();
    let mut stored = TEST_API_KEY.lock().unwrap();
    *stored = if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    };
    Ok(())
}

#[cfg(test)]
pub fn delete_api_key() {
    *TEST_API_KEY.lock().unwrap() = None;
}

#[cfg(test)]
pub fn delete_api_key_result() -> Result<(), String> {
    *TEST_API_KEY.lock().unwrap() = None;
    Ok(())
}

#[cfg(test)]
pub fn load_telegram_bot_token() -> Result<Option<String>, KeyringError> {
    Ok(TEST_TELEGRAM_TOKEN
        .lock()
        .unwrap()
        .clone()
        .filter(|v| !v.trim().is_empty()))
}

#[cfg(test)]
pub fn store_telegram_bot_token(token: &str) -> Result<(), String> {
    let trimmed = token.trim();
    let mut stored = TEST_TELEGRAM_TOKEN.lock().unwrap();
    *stored = if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    };
    Ok(())
}

#[cfg(test)]
pub fn delete_telegram_bot_token() -> Result<(), String> {
    *TEST_TELEGRAM_TOKEN.lock().unwrap() = None;
    Ok(())
}

#[cfg(test)]
pub fn load_ollama_cloud_api_key() -> Result<Option<String>, KeyringError> {
    Ok(TEST_OLLAMA_CLOUD_KEY
        .lock()
        .unwrap()
        .clone()
        .filter(|v| !v.trim().is_empty()))
}

#[cfg(test)]
pub fn store_ollama_cloud_api_key(key: &str) -> Result<(), String> {
    let trimmed = key.trim();
    let mut stored = TEST_OLLAMA_CLOUD_KEY.lock().unwrap();
    *stored = if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    };
    Ok(())
}

#[cfg(test)]
pub fn delete_ollama_cloud_api_key() -> Result<(), String> {
    *TEST_OLLAMA_CLOUD_KEY.lock().unwrap() = None;
    Ok(())
}
