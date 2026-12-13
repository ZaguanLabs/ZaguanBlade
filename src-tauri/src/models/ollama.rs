use super::cache::ModelCache;
use crate::models::registry::ModelInfo;
use serde::Deserialize;
use std::sync::LazyLock;
use std::time::Duration;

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
    let url = format!("{}/api/tags", ollama_url.trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()?;

    let mut request = client.get(&url);

    // Add Authorization header if cloud is enabled and we have an API key
    if cloud_enabled && !cloud_api_key.is_empty() {
        request = request.header("Authorization", format!("Bearer {}", cloud_api_key));
    }

    let response = request.send().await?;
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

pub async fn test_connection(ollama_url: &str) -> Result<(), String> {
    let url = format!("{}/api/tags", ollama_url.trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| e.to_string())?;

    let response = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Failed to connect to Ollama: {}", e))?;

    if response.status().is_success() {
        Ok(())
    } else {
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        Err(format!("Ollama returned {}: {}", status, text))
    }
}

pub fn clear_cache() {
    MODEL_CACHE.clear();
}
