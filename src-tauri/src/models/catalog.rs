use crate::config::ApiConfig;
use crate::models::registry::ModelInfo;

pub async fn list_all_models(config: &ApiConfig) -> Vec<ModelInfo> {
    let cloud = async {
        if config.api_key.trim().is_empty() {
            return Vec::new();
        }
        super::registry::get_models(&crate::config::default_blade_url(), &config.api_key).await
    };
    let ollama = async {
        if !config.ollama_enabled {
            return Vec::new();
        }
        super::ollama::get_models(
            &config.ollama_url,
            config.ollama_cloud_enabled,
            &config.ollama_cloud_api_key,
        )
        .await
    };
    let compat = async {
        if !config.openai_compat_enabled {
            return Vec::new();
        }
        super::openai_compat::get_models(&config.openai_compat_url).await
    };

    // Preserve catalog order regardless of which server responds first.
    let (mut models, ollama, compat) = tokio::join!(cloud, ollama, compat);
    models.extend(ollama);
    models.extend(compat);
    models
}

pub fn resolve_model<'a>(models: &'a [ModelInfo], id: &str) -> Result<&'a ModelInfo, String> {
    models
        .iter()
        .find(|m| m.id == id)
        .or_else(|| models.iter().find(|m| m.api_id.as_deref() == Some(id)))
        .or_else(|| {
            let lower = id.to_lowercase();
            models
                .iter()
                .find(|m| m.id.to_lowercase() == lower)
                .or_else(|| {
                    models.iter().find(|m| {
                        m.api_id
                            .as_ref()
                            .is_some_and(|alias| alias.to_lowercase() == lower)
                    })
                })
        })
        .ok_or_else(|| format!("Model not found: {id}"))
}

/// Prefer the saved registry ID (or API alias). Hidden local models can only
/// be restored explicitly, never picked as an automatic default.
pub fn select_model<'a>(
    models: &'a [ModelInfo],
    preferred: Option<&str>,
    hidden_local_models: &[String],
) -> Option<&'a ModelInfo> {
    preferred
        .and_then(|id| resolve_model(models, id).ok())
        .or_else(|| {
            models.iter().find(|model| {
                !matches!(model.provider.as_deref(), Some("ollama" | "openai-compat"))
                    || !hidden_local_models.contains(&model.id)
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{ModelSelection, ProviderId};

    fn model(id: &str, provider: &str) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            provider: Some(provider.into()),
            name: id.into(),
            description: String::new(),
            reasoning_effort: None,
            api_id: None,
        }
    }

    #[test]
    fn selects_in_catalog_order_and_restores_by_id_after_reordering() {
        let mut models = [model("first", "ollama"), model("second", "zaguan")];
        assert_eq!(select_model(&models, None, &[]).unwrap().id, "first");
        models.reverse();
        assert_eq!(
            select_model(&models, Some("first"), &[]).unwrap().id,
            "first"
        );
        assert_eq!(
            select_model(&models, Some("removed"), &[]).unwrap().id,
            "second"
        );
        assert!(resolve_model(&models, "removed").is_err());
    }

    #[test]
    fn no_implicit_choice_for_empty_or_hidden_catalogs() {
        assert!(select_model(&[], None, &[]).is_none());
        let models = [model("hidden", "openai-compat")];
        let hidden = vec!["hidden".to_owned()];
        assert!(select_model(&models, None, &hidden).is_none());
        let selected = select_model(&models, Some("hidden"), &hidden).unwrap();
        assert!(ModelSelection::from_model(selected).is_local());
    }

    #[test]
    fn resolves_registry_ids_before_aliases_and_routes_to_the_api_id() {
        let mut variant = model("example-high", "zaguan");
        variant.api_id = Some("example".into());
        let models = [variant, model("example", "zaguan")];
        assert_eq!(resolve_model(&models, "example").unwrap().id, "example");
        let alias = resolve_model(&models[..1], "EXAMPLE").unwrap();
        let selection = ModelSelection::from_model(alias);
        assert_eq!(selection.provider, ProviderId::Zaguan);
        assert_eq!(selection.registry_id, "example-high");
        assert_eq!(selection.model_id_for_request, "example");
    }
}
