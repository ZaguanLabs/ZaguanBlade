use super::registry::ModelInfo;
use sha2::{Digest, Sha256};
use std::future::Future;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const CACHE_TTL: Duration = Duration::from_secs(300);

struct Entry {
    key: [u8; 32],
    models: Vec<ModelInfo>,
    fetched: Instant,
}

#[derive(Default)]
pub(super) struct ModelCache {
    entry: Mutex<Option<Entry>>,
    fetch: tokio::sync::Mutex<()>,
}

impl ModelCache {
    pub fn clear(&self) {
        *self.entry.lock().unwrap() = None;
    }

    fn lookup(&self, key: &[u8; 32], allow_expired: bool) -> Option<Vec<ModelInfo>> {
        let cache = self.entry.lock().unwrap();
        let entry = cache.as_ref()?;
        (entry.key == *key && (allow_expired || entry.fetched.elapsed() < CACHE_TTL))
            .then(|| entry.models.clone())
    }

    pub async fn get<F>(
        &self,
        provider: &str,
        source: &[&str],
        retries: u32,
        fetch: impl Fn() -> F,
    ) -> Vec<ModelInfo>
    where
        F: Future<Output = Result<Vec<ModelInfo>, Box<dyn std::error::Error + Send + Sync>>>,
    {
        // Scope even offline fallbacks to this endpoint and account without retaining credentials.
        let mut digest = Sha256::new();
        for part in source {
            digest.update(part.len().to_le_bytes());
            digest.update(part.as_bytes());
        }
        let key = digest.finalize().into();
        if let Some(models) = self.lookup(&key, false) {
            return models;
        }
        let _guard = self.fetch.lock().await;
        if let Some(models) = self.lookup(&key, false) {
            return models;
        }

        for attempt in 0..=retries {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(500 << (attempt - 1))).await;
            }
            match fetch().await {
                Ok(models) => {
                    *self.entry.lock().unwrap() = Some(Entry {
                        key,
                        models: models.clone(),
                        fetched: Instant::now(),
                    });
                    return models;
                }
                Err(error) => eprintln!("[{provider}] Model list fetch failed: {error}"),
            }
        }
        self.lookup(&key, true).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cache_and_offline_fallback_are_scoped_to_the_same_source() {
        let cache = ModelCache::default();
        let source = &["endpoint", "account"];
        let fetch = || async {
            Ok(vec![ModelInfo {
                id: "example".into(),
                name: String::new(),
                description: String::new(),
                provider: None,
                api_id: None,
                reasoning_effort: None,
            }])
        };
        let offline = || async { Err("offline".into()) };
        assert_eq!(cache.get("test", source, 0, fetch).await.len(), 1);
        assert_eq!(
            cache
                .get("test", source, 0, || async { panic!("cache miss") })
                .await
                .len(),
            1
        );
        assert!(cache
            .get("test", &["other", "account"], 0, offline)
            .await
            .is_empty());
        assert!(cache
            .get("test", &["endpoint", "other"], 0, offline)
            .await
            .is_empty());
        cache.entry.lock().unwrap().as_mut().unwrap().fetched -= CACHE_TTL;
        assert_eq!(cache.get("test", source, 0, offline).await.len(), 1);
        cache.clear();
        assert!(cache.get("test", source, 0, offline).await.is_empty());
    }
}
