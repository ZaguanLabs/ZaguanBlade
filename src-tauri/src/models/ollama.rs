use super::cache::ModelCache;
use crate::config::{
    can_send_bearer_over_url, read_capped_response_body, validate_http_endpoint_url,
};
use crate::models::registry::ModelInfo;
use serde::Deserialize;
use std::sync::LazyLock;
use std::time::Duration;

const MAX_ERROR_BODY_BYTES: usize = 4096;

#[derive(Deserialize)]
struct OllamaTagsResponse {
    models: Vec<OllamaModelTag>,
}

#[derive(Deserialize)]
struct OllamaModelTag {
    name: String,
}

static MODEL_CACHE: LazyLock<ModelCache> = LazyLock::new(ModelCache::default);

async fn fetch_models_from_server(
    ollama_url: &str,
    cloud_enabled: bool,
    cloud_api_key: &str,
) -> Result<Vec<ModelInfo>, Box<dyn std::error::Error + Send + Sync>> {
    let parsed_base = validate_http_endpoint_url(ollama_url, "Ollama")
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let url = format!("{}/api/tags", parsed_base.as_str().trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;

    let mut request = client.get(&url);

    // Add Authorization header only when cloud is enabled, key is present,
    // and transport is HTTPS or loopback HTTP (never send bearer over cleartext remote HTTP).
    if cloud_enabled && !cloud_api_key.trim().is_empty() {
        if !can_send_bearer_over_url(&parsed_base) {
            return Err(Box::new(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "Refusing to send Ollama Cloud API key over unencrypted remote HTTP; use https://",
            )));
        }
        request = request.header("Authorization", format!("Bearer {}", cloud_api_key.trim()));
    }

    let response = request.send().await?;
    if !response.status().is_success() {
        let status = response.status();
        let text = read_capped_response_body(response, MAX_ERROR_BODY_BYTES).await;
        return Err(Box::new(std::io::Error::other(format!(
            "Ollama returned {}: {}",
            status, text
        ))));
    }
    let response_text = response.text().await?;

    let tags_response: OllamaTagsResponse = match serde_json::from_str(&response_text) {
        Ok(res) => res,
        Err(e) => {
            eprintln!("[OLLAMA MODELS] Failed to deserialize response: {}", e);
            eprintln!(
                "[OLLAMA MODELS] Raw response preview: {:.1000}",
                response_text
            );
            return Err(Box::new(e));
        }
    };

    let models = tags_response
        .models
        .into_iter()
        .map(|m| ModelInfo {
            id: format!("ollama/{}", m.name),
            name: m.name.clone(),
            description: "Ollama".to_string(),
            provider: Some("ollama".to_string()),
            reasoning_effort: None,
            api_id: None,
        })
        .collect();

    Ok(models)
}

pub async fn get_models(
    ollama_url: &str,
    cloud_enabled: bool,
    cloud_api_key: &str,
) -> Vec<ModelInfo> {
    MODEL_CACHE
        .get(
            "Ollama",
            &[
                ollama_url,
                if cloud_enabled { "cloud" } else { "local" },
                cloud_api_key,
            ],
            2,
            || fetch_models_from_server(ollama_url, cloud_enabled, cloud_api_key),
        )
        .await
}

pub async fn test_connection(
    ollama_url: &str,
    cloud_enabled: bool,
    cloud_api_key: &str,
) -> Result<(), String> {
    let parsed_base = validate_http_endpoint_url(ollama_url, "Ollama")?;
    let url = format!("{}/api/tags", parsed_base.as_str().trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;

    let mut request = client.get(&url);
    if cloud_enabled && !cloud_api_key.trim().is_empty() {
        if !can_send_bearer_over_url(&parsed_base) {
            return Err(
                "Refusing to send Ollama Cloud API key over unencrypted remote HTTP. Use https://."
                    .to_string(),
            );
        }
        request = request.header("Authorization", format!("Bearer {}", cloud_api_key.trim()));
    }

    let response = request
        .send()
        .await
        .map_err(|e| format!("Failed to connect to Ollama: {}", e.without_url()))?;

    if response.status().is_success() {
        Ok(())
    } else {
        let status = response.status();
        let text = read_capped_response_body(response, MAX_ERROR_BODY_BYTES).await;
        Err(format!("Ollama returned {}: {}", status, text))
    }
}

pub fn clear_cache() {
    MODEL_CACHE.clear();
}
