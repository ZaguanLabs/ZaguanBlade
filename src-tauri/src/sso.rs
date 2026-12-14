use reqwest::header::RETRY_AFTER;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use std::time::Duration;

const DEFAULT_WEBSITE_URL: &str = "https://zaguanai.com";
const MAX_ERROR_BODY_BYTES: usize = 4096;

#[derive(Clone, Debug, Serialize)]
pub struct SsoProgressEvent {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct DeviceStartResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct PollResponse {
    pub status: String,
    pub api_key: Option<String>,
    pub user_id: Option<String>,
    pub email: Option<String>,
    pub tier: Option<String>,
    #[allow(dead_code)]
    pub key_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SsoLoginResult {
    pub user_id: String,
    pub email: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ApprovedLogin {
    pub api_key: String,
    pub user_id: String,
    pub email: String,
    pub tier: Option<String>,
}

#[derive(Debug)]
pub enum PollOutcome {
    RateLimited(Duration),
    TransientError(String),
    Status(PollResponse),
}

#[derive(Serialize)]
struct DeviceStartRequest {
    device_name: String,
    platform: String,
    app_version: String,
}

#[derive(Serialize)]
struct DevicePollRequest<'a> {
    device_code: &'a str,
}

pub fn build_sso_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| format!("Failed to initialize sign-in client: {error}"))
}

pub fn website_base_url() -> String {
    for var in ["ZAGUAN_WEBSITE_URL", "BLADE_WEBSITE_URL"] {
        if let Ok(value) = std::env::var(var) {
            let normalized = normalize_base_url(&value);
            if !normalized.is_empty() {
                return normalized;
            }
        }
    }
    DEFAULT_WEBSITE_URL.to_string()
}

/// Validate that the SSO website base URL uses HTTPS (or loopback HTTP for local development)
/// with no embedded credentials, query string, or fragment.
pub fn validate_website_base_url_str(raw: &str) -> Result<reqwest::Url, String> {
    let normalized = normalize_base_url(raw);
    let parsed = crate::config::validate_http_endpoint_url(&normalized, "Zaguán sign-in website")?;
    if !crate::config::can_send_bearer_over_url(&parsed) {
        return Err(
            "Zaguán sign-in website URL must use https:// (http:// is allowed only on localhost/loopback)."
                .to_string(),
        );
    }
    Ok(parsed)
}

pub fn validated_website_base_url() -> Result<reqwest::Url, String> {
    validate_website_base_url_str(&website_base_url())
}

/// Validate a server-returned SSO verification URI before opening it via the OS opener
/// or emitting it to the frontend. Enforces exact origin match (scheme + host + port)
/// against the trusted `website_base_url` and rejects embedded credentials.
pub fn validate_verification_uri(
    base_url: &reqwest::Url,
    candidate: &str,
) -> Result<String, String> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return Err("Sign-in server returned an empty verification URL.".to_string());
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|e| format!("Sign-in server returned an invalid verification URL: {e}"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Sign-in verification URL must not contain credentials.".to_string());
    }
    if parsed.scheme() != base_url.scheme() || parsed.origin() != base_url.origin() {
        return Err(
            "Sign-in verification URL origin does not match the Zaguán sign-in server.".to_string(),
        );
    }
    Ok(parsed.to_string())
}

pub async fn start_device_auth(
    client: &reqwest::Client,
    base_url: &reqwest::Url,
) -> Result<DeviceStartResponse, String> {
    let request = DeviceStartRequest {
        device_name: device_name(),
        platform: std::env::consts::OS.to_string(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
    };
    let url = format!("{}/api/blade/auth/start", normalize_base_url(base_url.as_str()));
    let response = client
        .post(url)
        .header("Content-Type", "application/json")
        .json(&request)
        .send()
        .await
        .map_err(|error| format!("Failed to start sign-in: {}", error.without_url()))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = crate::config::read_capped_response_body(response, MAX_ERROR_BODY_BYTES).await;
        return Err(format!("Sign-in start failed ({status}): {body}"));
    }

    let mut payload = response
        .json::<DeviceStartResponse>()
        .await
        .map_err(|error| format!("Failed to read sign-in response: {error}"))?;

    payload.verification_uri = validate_verification_uri(base_url, &payload.verification_uri)?;
    payload.verification_uri_complete =
        validate_verification_uri(base_url, &payload.verification_uri_complete)?;
    Ok(payload)
}

pub async fn poll_device_auth(
    client: &reqwest::Client,
    base_url: &reqwest::Url,
    device_code: &str,
) -> Result<PollOutcome, String> {
    let url = format!("{}/api/blade/auth/poll", normalize_base_url(base_url.as_str()));
    let response = match client
        .post(url)
        .header("Content-Type", "application/json")
        .json(&DevicePollRequest { device_code })
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(error) => {
            return Ok(PollOutcome::TransientError(format!(
                "Temporary sign-in network error: {}",
                error.without_url()
            )));
        }
    };

    let status = response.status();
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Ok(PollOutcome::RateLimited(retry_after(&response)));
    }

    if status.is_server_error() {
        let body = crate::config::read_capped_response_body(response, MAX_ERROR_BODY_BYTES).await;
        return Ok(PollOutcome::TransientError(format!(
            "Sign-in server temporarily unavailable ({status}): {body}"
        )));
    }

    if !status.is_success() {
        let body = crate::config::read_capped_response_body(response, MAX_ERROR_BODY_BYTES).await;
        return Err(format!("Sign-in poll failed ({status}): {body}"));
    }

    let payload = response
        .json::<PollResponse>()
        .await
        .map_err(|error| format!("Failed to read sign-in poll response: {error}"))?;
    Ok(PollOutcome::Status(payload))
}

pub fn approved_login(response: PollResponse) -> Result<ApprovedLogin, String> {
    let api_key = response
        .api_key
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "Approved sign-in did not include an API key.".to_string())?;
    let user_id = response
        .user_id
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "Approved sign-in did not include a user ID.".to_string())?;
    let email = response
        .email
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "Approved sign-in did not include an email address.".to_string())?;

    Ok(ApprovedLogin {
        api_key,
        user_id,
        email,
        tier: response.tier.filter(|value| !value.trim().is_empty()),
    })
}

fn retry_after(response: &reqwest::Response) -> Duration {
    response
        .headers()
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .map(|secs| Duration::from_secs(secs.clamp(1, 60)))
        .unwrap_or_else(|| Duration::from_secs(5))
}

fn normalize_base_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_string()
}

fn device_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .map(|value| value.trim().to_string())
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| format!("ZaguanBlade {}", std::env::consts::OS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn website_base_url_requires_https_or_loopback() {
        assert!(validate_website_base_url_str("https://zaguanai.com").is_ok());
        assert!(validate_website_base_url_str("http://127.0.0.1:3000").is_ok());
        assert!(validate_website_base_url_str("http://localhost:3000").is_ok());
        assert!(validate_website_base_url_str("http://zaguanai.com").is_err());
        assert!(validate_website_base_url_str("file:///etc/passwd").is_err());
        assert!(validate_website_base_url_str("https://user:pass@zaguanai.com").is_err());
    }

    #[test]
    fn verification_uri_must_match_exact_origin() {
        let base = validate_website_base_url_str("https://zaguanai.com").unwrap();
        assert!(validate_verification_uri(&base, "https://zaguanai.com/device?code=ABC").is_ok());
        assert!(validate_verification_uri(&base, "https://evil.example/device?code=ABC").is_err());
        assert!(validate_verification_uri(&base, "http://zaguanai.com/device?code=ABC").is_err());
        assert!(validate_verification_uri(&base, "file:///bin/sh").is_err());
        assert!(validate_verification_uri(&base, "javascript:alert(1)").is_err());
        assert!(validate_verification_uri(&base, "https://zaguanai.com:8443/device").is_err());
    }
}
