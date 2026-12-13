use super::cache::ModelCache;
use crate::config::normalize_openai_compat_url;
use crate::models::registry::ModelInfo;
use serde::Deserialize;
use std::sync::LazyLock;
use std::time::Duration;

#[derive(Deserialize)]
struct OpenAIModelsResponse {
    data: Vec<OpenAIModel>,
}

#[derive(Deserialize)]
struct OpenAIModel {
    id: String,
    #[serde(default)]
    owned_by: Option<String>,
}

static MODEL_CACHE: LazyLock<ModelCache> = LazyLock::new(ModelCache::default);

async fn fetch_models_from_server(
    server_url: &str,
) -> Result<Vec<ModelInfo>, Box<dyn std::error::Error + Send + Sync>> {
    let base_url = normalize_openai_compat_url(server_url);
    let url = format!("{}/v1/models", base_url);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()?;

    // CRITICAL: No API key - these are keyless local servers
    let response = client.get(&url).send().await?;
    let response_text = response.text().await?;

    let models_response: OpenAIModelsResponse = match serde_json::from_str(&response_text) {
        Ok(res) => res,
        Err(e) => {
            eprintln!(
                "[OPENAI-COMPAT MODELS] Failed to deserialize response: {}",
                e
            );
            eprintln!(
                "[OPENAI-COMPAT MODELS] Raw response preview: {:.1000}",
                response_text
            );
            return Err(Box::new(e));
        }
    };

    let models = models_response
        .data
        .into_iter()
        .map(|m| {
            let description = m
                .owned_by
                .map(|owner| format!("OpenAI-compatible ({})", owner))
                .unwrap_or_else(|| "OpenAI-compatible".to_string());

            ModelInfo {
                id: format!("openai-compat/{}", m.id),
                name: m.id,
                description,
                provider: Some("openai-compat".to_string()),
                reasoning_effort: None,
                api_id: None,
            }
        })
        .collect();

    Ok(models)
}

pub async fn get_models(server_url: &str) -> Vec<ModelInfo> {
    MODEL_CACHE
        .get("OpenAI-compatible", &[server_url], 2, || {
            fetch_models_from_server(server_url)
        })
        .await
}

pub async fn test_connection(server_url: &str) -> Result<(), String> {
    let base_url = normalize_openai_compat_url(server_url);
    let url = format!("{}/v1/models", base_url);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| e.to_string())?;

    // CRITICAL: No API key - these are keyless local servers
    let response = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Failed to connect to OpenAI-compatible server: {}", e))?;

    if response.status().is_success() {
        Ok(())
    } else {
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        Err(format!("Server returned {}: {}", status, text))
    }
}

pub fn clear_cache() {
    MODEL_CACHE.clear();
}
