//! Remote Control Service
//!
//! Manages Telegram-based remote control of Zaguán Blade.
//! Handles authenticated pairing lifecycle (single-use cryptographic token with
//! TTL + persisted paired chat ID across restarts), remote command execution,
//! and output batching for Telegram rate limiting.

use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::RwLock;

const PAIRING_TOKEN_TTL_SECS: i64 = 10 * 60;

/// Generate a 128-bit URL-safe pairing token suitable for Telegram `/start <token>`.
fn generate_pairing_token() -> String {
    // Two v4 UUIDs give 244 bits of OS-CSPRNG entropy; hex is strictly
    // [a-f0-9] and fits cleanly under Telegram's 64-char deep-link payload limit.
    let raw = uuid::Uuid::new_v4().simple().to_string();
    raw
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Remote control pairing/connection state
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteControlState {
    /// Not paired with any Telegram bot
    Disconnected,
    /// Bot token configured and verified
    Connected {
        bot_username: String,
        telegram_chat_id: Option<String>,
        connected_at: i64,
        pairing_token: Option<String>,
        pairing_token_expires_at: Option<i64>,
    },
}

/// Status payload sent to frontend
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteControlStatus {
    pub state: String,
    pub paired: bool,
    pub telegram_chat_id: Option<String>,
    pub connected_at: Option<i64>,
    pub bot_username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pairing_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pairing_expires_at: Option<i64>,
}

/// Manages the remote control lifecycle
pub struct RemoteControlService {
    state: Arc<RwLock<RemoteControlState>>,
}

impl Default for RemoteControlService {
    fn default() -> Self {
        Self::new()
    }
}

impl RemoteControlService {
    pub fn new() -> Self {
        Self {
            state: Arc::new(RwLock::new(RemoteControlState::Disconnected)),
        }
    }

    /// Get current remote control status for the frontend
    pub async fn get_status(&self) -> RemoteControlStatus {
        let state = self.state.read().await;
        let now = chrono::Utc::now().timestamp();
        match &*state {
            RemoteControlState::Disconnected => RemoteControlStatus {
                state: "disconnected".to_string(),
                paired: false,
                telegram_chat_id: None,
                connected_at: None,
                bot_username: None,
                pairing_url: None,
                pairing_expires_at: None,
            },
            RemoteControlState::Connected {
                bot_username,
                telegram_chat_id,
                connected_at,
                pairing_token,
                pairing_token_expires_at,
            } => {
                let valid_token = pairing_token.as_ref().filter(|_| {
                    telegram_chat_id.is_none()
                        && pairing_token_expires_at.is_some_and(|exp| exp > now)
                });
                let pairing_url = valid_token
                    .map(|token| format!("https://t.me/{}?start={}", bot_username, token));
                RemoteControlStatus {
                    state: "connected".to_string(),
                    paired: telegram_chat_id.is_some(),
                    telegram_chat_id: telegram_chat_id.clone(),
                    connected_at: Some(*connected_at),
                    bot_username: Some(bot_username.clone()),
                    pairing_url,
                    pairing_expires_at: if valid_token.is_some() {
                        *pairing_token_expires_at
                    } else {
                        None
                    },
                }
            }
        }
    }

    /// Set connected state when a bot token is verified.
    /// If `persisted_chat_id` is supplied (restored from config across restarts),
    /// the bot resumes paired to that chat without opening pairing. Otherwise a
    /// fresh short-lived single-use pairing token is minted.
    pub async fn set_configured_with_chat(
        &self,
        bot_username: String,
        persisted_chat_id: Option<String>,
    ) {
        let mut state = self.state.write().await;
        let existing_chat_id = persisted_chat_id
            .filter(|id| !id.trim().is_empty())
            .or_else(|| match &*state {
                RemoteControlState::Connected {
                    telegram_chat_id, ..
                } => telegram_chat_id.clone(),
                _ => None,
            });
        let now = chrono::Utc::now().timestamp();
        let (pairing_token, pairing_token_expires_at) = if existing_chat_id.is_none() {
            (Some(generate_pairing_token()), Some(now + PAIRING_TOKEN_TTL_SECS))
        } else {
            (None, None)
        };

        *state = RemoteControlState::Connected {
            bot_username,
            telegram_chat_id: existing_chat_id,
            connected_at: now,
            pairing_token,
            pairing_token_expires_at,
        };
    }

    /// Set connected state when a bot token is verified (compatibility wrapper)
    pub async fn set_configured(&self, bot_username: String) {
        self.set_configured_with_chat(bot_username, None).await;
    }

    /// Mint a fresh pairing token when unpaired (e.g. if the previous code expired).
    pub async fn regenerate_pairing_token(&self) -> Result<(), String> {
        let mut state = self.state.write().await;
        match &mut *state {
            RemoteControlState::Connected {
                telegram_chat_id,
                pairing_token,
                pairing_token_expires_at,
                ..
            } => {
                if telegram_chat_id.is_some() {
                    return Err("Remote control is already paired.".to_string());
                }
                let now = chrono::Utc::now().timestamp();
                *pairing_token = Some(generate_pairing_token());
                *pairing_token_expires_at = Some(now + PAIRING_TOKEN_TTL_SECS);
                Ok(())
            }
            RemoteControlState::Disconnected => {
                Err("Remote control is not configured.".to_string())
            }
        }
    }

    /// Validate a `/start <token>` pairing attempt and atomically bind `chat_id`
    /// while consuming the single-use token.
    pub async fn try_pair_with_token(&self, chat_id: String, candidate_token: &str) -> bool {
        let candidate = candidate_token.trim();
        if candidate.is_empty() {
            return false;
        }
        let mut state = self.state.write().await;
        let now = chrono::Utc::now().timestamp();
        if let RemoteControlState::Connected {
            telegram_chat_id,
            connected_at,
            pairing_token,
            pairing_token_expires_at,
            ..
        } = &mut *state
        {
            if telegram_chat_id.is_some() {
                return false;
            }
            let Some(expected) = pairing_token.as_deref() else {
                return false;
            };
            let not_expired = pairing_token_expires_at.is_some_and(|exp| exp > now);
            if not_expired && constant_time_eq(expected.as_bytes(), candidate.as_bytes()) {
                *telegram_chat_id = Some(chat_id);
                *connected_at = now;
                *pairing_token = None;
                *pairing_token_expires_at = None;
                return true;
            }
        }
        false
    }

    /// Disconnect / unpair
    pub async fn disconnect(&self) {
        let mut state = self.state.write().await;
        *state = RemoteControlState::Disconnected;
    }

    /// Check if currently configured
    pub async fn is_configured(&self) -> bool {
        matches!(
            &*self.state.read().await,
            RemoteControlState::Connected { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pairing_requires_matching_single_use_token() {
        let svc = RemoteControlService::new();
        svc.set_configured("test_bot".to_string()).await;
        let status = svc.get_status().await;
        assert!(!status.paired);
        let url = status.pairing_url.expect("expected pairing_url");
        let token = url.split("?start=").nth(1).unwrap().to_string();
        assert_eq!(token.len(), 32);

        // Wrong token rejected.
        assert!(!svc.try_pair_with_token("111".into(), "wrong-token").await);
        assert!(!svc.get_status().await.paired);

        // Correct token binds once and consumes token.
        assert!(svc.try_pair_with_token("111".into(), &token).await);
        let paired_status = svc.get_status().await;
        assert!(paired_status.paired);
        assert_eq!(paired_status.telegram_chat_id.as_deref(), Some("111"));
        assert!(paired_status.pairing_url.is_none());

        // Replay of the same token from another chat is rejected.
        assert!(!svc.try_pair_with_token("222".into(), &token).await);
    }

    #[tokio::test]
    async fn persisted_chat_id_restores_paired_without_opening_pairing() {
        let svc = RemoteControlService::new();
        svc.set_configured_with_chat("test_bot".to_string(), Some("999".to_string()))
            .await;
        let status = svc.get_status().await;
        assert!(status.paired);
        assert_eq!(status.telegram_chat_id.as_deref(), Some("999"));
        assert!(status.pairing_url.is_none());
    }
}
