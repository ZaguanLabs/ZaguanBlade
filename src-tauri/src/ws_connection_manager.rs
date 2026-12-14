//! Persistent WebSocket Connection Manager
//!
//! Manages a single, reusable WebSocket connection to zcoderd.
//! Provides automatic reconnection and connection sharing across all operations.

use crate::blade_ws_client::{BladeWsClient, BladeWsEvent, ToolResult, WorkspaceInfo};
use serde_json::Value;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

const DISCONNECT_FLUSH_WINDOW: Duration = Duration::from_millis(500);
const DISCONNECT_CLOSE_TIMEOUT: Duration = Duration::from_millis(900);

/// Connection state
#[derive(Debug, Clone, PartialEq)]
pub enum ConnectionState {
    Disconnected,
    Connecting,
    Connected,
    Reconnecting,
}

#[derive(Debug, Clone)]
struct AuthState {
    user_id: String,
    server_version: String,
    capabilities: Vec<String>,
}

#[derive(Default)]
struct SubscriberState {
    auth_state: Option<AuthState>,
    subscribers: Vec<mpsc::UnboundedSender<BladeWsEvent>>,
}

/// Manages a persistent WebSocket connection to zcoderd
pub struct WsConnectionManager {
    blade_url: RwLock<String>,
    api_key: RwLock<String>,
    connect_lock: Mutex<()>,
    connect_cancel: std::sync::Mutex<Option<CancellationToken>>,
    disconnect_waiters: AtomicUsize,
    active_connection_id: AtomicU64,
    client: Mutex<Option<(u64, BladeWsClient)>>,
    state: RwLock<ConnectionState>,
    subscribers: Mutex<SubscriberState>,
    session_id: RwLock<Option<String>>,
    storage_mode: RwLock<Option<String>>,
    /// Latched when the server rejects our credentials (HTTP 401/403 on the
    /// websocket upgrade). Redialing with the same key cannot succeed, so
    /// further connect attempts short-circuit until credentials change.
    auth_rejected: RwLock<bool>,
}

struct ActiveConnectCancel<'a> {
    slot: &'a std::sync::Mutex<Option<CancellationToken>>,
}

impl<'a> ActiveConnectCancel<'a> {
    fn arm(slot: &'a std::sync::Mutex<Option<CancellationToken>>) -> (Self, CancellationToken) {
        let token = CancellationToken::new();
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(token.clone());
        }
        (Self { slot }, token)
    }
}

impl Drop for ActiveConnectCancel<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.slot.lock() {
            *guard = None;
        }
    }
}

struct DisconnectWaiterGuard<'a> {
    counter: &'a AtomicUsize,
}

impl<'a> DisconnectWaiterGuard<'a> {
    fn enter(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self { counter }
    }
}

impl Drop for DisconnectWaiterGuard<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

impl WsConnectionManager {
    /// Create a new connection manager
    pub fn new(blade_url: String, api_key: String) -> Self {
        Self {
            blade_url: RwLock::new(blade_url),
            api_key: RwLock::new(api_key),
            connect_lock: Mutex::new(()),
            connect_cancel: std::sync::Mutex::new(None),
            disconnect_waiters: AtomicUsize::new(0),
            active_connection_id: AtomicU64::new(0),
            client: Mutex::new(None),
            state: RwLock::new(ConnectionState::Disconnected),
            subscribers: Mutex::new(SubscriberState::default()),
            session_id: RwLock::new(None),
            storage_mode: RwLock::new(None),
            auth_rejected: RwLock::new(false),
        }
    }

    fn cancel_in_flight_connect(&self) {
        if let Ok(guard) = self.connect_cancel.lock() {
            if let Some(token) = guard.as_ref() {
                token.cancel();
            }
        }
    }

    fn is_active_connection(&self, connection_id: u64) -> bool {
        self.active_connection_id.load(Ordering::SeqCst) == connection_id
    }

    /// Update credentials (e.g., when user changes API key in settings)
    pub async fn update_credentials(&self, blade_url: String, api_key: String) {
        let _waiter = DisconnectWaiterGuard::enter(&self.disconnect_waiters);
        self.cancel_in_flight_connect();
        let _connect_guard = self.connect_lock.lock().await;
        {
            let mut url = self.blade_url.write().await;
            *url = blade_url;
        }
        {
            let mut key = self.api_key.write().await;
            *key = api_key;
        }
        {
            let mut auth_rejected = self.auth_rejected.write().await;
            *auth_rejected = false;
        }
        // Force reconnect with new credentials
        self.disconnect_locked().await;
    }

    /// Get current session ID
    pub async fn get_session_id(&self) -> Option<String> {
        self.session_id.read().await.clone()
    }

    /// Set session ID (called when server assigns one)
    pub async fn set_session_id(&self, session_id: Option<String>) {
        let mut sid = self.session_id.write().await;
        *sid = session_id;
    }

    /// Ensure connection is established, connecting if necessary
    /// Returns a receiver for events from this connection
    pub async fn ensure_connected(
        self: &Arc<Self>,
    ) -> Result<mpsc::UnboundedReceiver<BladeWsEvent>, String> {
        if self.disconnect_waiters.load(Ordering::SeqCst) > 0 {
            return Err("WebSocket disconnect in progress".to_string());
        }
        let _connect_guard = self.connect_lock.lock().await;
        if self.disconnect_waiters.load(Ordering::SeqCst) > 0 {
            return Err("WebSocket disconnect in progress".to_string());
        }
        if *self.auth_rejected.read().await {
            return Err(crate::blade_ws_client::WS_AUTH_REJECTED_MESSAGE.to_string());
        }
        let current_client = {
            let client_lock = self.client.lock().await;
            client_lock.as_ref().map(|(_, client)| client.clone())
        };
        let has_client = current_client.is_some();

        let state = self.state.read().await.clone();
        let should_return_to_primary = if matches!(state, ConnectionState::Connected) {
            if let Some(client) = current_client {
                client.connected_role().await
                    == Some(crate::blade_endpoint::BladeEndpointRole::Backup)
                    && crate::blade_endpoint::preferred_managed_role().await
                        == crate::blade_endpoint::BladeEndpointRole::Primary
            } else {
                false
            }
        } else {
            false
        };

        if !has_client || matches!(state, ConnectionState::Disconnected) || should_return_to_primary
        {
            self.connect_locked().await?;
        }

        Ok(self.add_subscriber().await)
    }

    /// Connect to the WebSocket server (caller must hold `self.connect_lock`).
    async fn connect_locked(self: &Arc<Self>) -> Result<(), String> {
        // Advance the active connection ID before closing the prior socket so the
        // old fanout task cannot overwrite state or broadcast Disconnected onto
        // this new connection.
        let connection_id = self.active_connection_id.fetch_add(1, Ordering::SeqCst) + 1;

        // Set state to connecting
        {
            let mut state = self.state.write().await;
            *state = ConnectionState::Connecting;
        }

        // Ensure any previous client is closed before opening a new connection.
        // This prevents orphaned websocket tasks when reconnecting repeatedly.
        let previous_session_id = self.get_session_id().await;
        let previous_client = {
            let mut client_lock = self.client.lock().await;
            client_lock.take().map(|(_, client)| client)
        };
        {
            let mut sub_state = self.subscribers.lock().await;
            sub_state.auth_state = None;
            sub_state.subscribers.clear();
        }
        {
            let mut session_id = self.session_id.write().await;
            *session_id = None;
        }
        {
            let mut storage_mode = self.storage_mode.write().await;
            *storage_mode = None;
        }

        if let Some(client) = previous_client {
            if let Err(error) = client
                .close_with_session_disconnect(previous_session_id, DISCONNECT_FLUSH_WINDOW)
                .await
            {
                eprintln!(
                    "[WS MANAGER] Failed to send disconnect before reconnect: {}",
                    error
                );
            }
        }

        let blade_url = self.blade_url.read().await.clone();
        let api_key = self.api_key.read().await.clone();

        eprintln!("[WS MANAGER] Connecting to {}", blade_url);

        let client = BladeWsClient::new(blade_url, api_key);
        let (_cancel_guard, connect_cancel) = ActiveConnectCancel::arm(&self.connect_cancel);
        if self.disconnect_waiters.load(Ordering::SeqCst) > 0 {
            connect_cancel.cancel();
        }

        match client.connect_with_cancel(None, connect_cancel).await {
            Ok(event_rx) => {
                // Store the client tagged with this connection's monotonic ID
                {
                    let mut client_lock = self.client.lock().await;
                    *client_lock = Some((connection_id, client.clone()));
                }

                eprintln!("[WS MANAGER] Connected successfully");

                let manager = Arc::clone(self);
                tokio::spawn(async move {
                    manager.run_event_fanout(connection_id, event_rx).await;
                });

                Ok(())
            }
            Err(e) => {
                if e == crate::blade_ws_client::WS_AUTH_REJECTED_MESSAGE {
                    let mut auth_rejected = self.auth_rejected.write().await;
                    *auth_rejected = true;
                }
                // Reset state
                {
                    let mut state = self.state.write().await;
                    *state = ConnectionState::Disconnected;
                }
                Err(e)
            }
        }
    }

    async fn add_subscriber(&self) -> mpsc::UnboundedReceiver<BladeWsEvent> {
        let (tx, rx) = mpsc::unbounded_channel();

        // Atomically inspect auth_state and register the subscriber so a
        // concurrent Connected event can neither be missed nor delivered twice.
        let mut sub_state = self.subscribers.lock().await;
        if let Some(auth_state) = sub_state.auth_state.as_ref() {
            let _ = tx.send(BladeWsEvent::Connected {
                user_id: auth_state.user_id.clone(),
                server_version: auth_state.server_version.clone(),
                capabilities: auth_state.capabilities.clone(),
            });
        }
        sub_state.subscribers.push(tx);
        rx
    }

    async fn broadcast_event(&self, connection_id: u64, event: BladeWsEvent) {
        let mut sub_state = self.subscribers.lock().await;
        if !self.is_active_connection(connection_id) {
            return;
        }
        sub_state
            .subscribers
            .retain(|subscriber| subscriber.send(event.clone()).is_ok());
    }

    async fn clear_connection_if_active(&self, connection_id: u64) -> bool {
        let mut client_lock = self.client.lock().await;
        if !self.is_active_connection(connection_id) {
            return false;
        }
        if client_lock
            .as_ref()
            .is_some_and(|(active_id, _)| *active_id == connection_id)
        {
            client_lock.take();
        }
        drop(client_lock);

        {
            let mut sub_state = self.subscribers.lock().await;
            if !self.is_active_connection(connection_id) {
                return false;
            }
            sub_state.auth_state = None;
        }
        {
            let mut state = self.state.write().await;
            if !self.is_active_connection(connection_id) {
                return false;
            }
            *state = ConnectionState::Disconnected;
        }
        {
            let mut session_id = self.session_id.write().await;
            *session_id = None;
        }
        {
            let mut storage_mode = self.storage_mode.write().await;
            *storage_mode = None;
        }
        true
    }

    async fn run_event_fanout(
        self: Arc<Self>,
        connection_id: u64,
        mut event_rx: mpsc::UnboundedReceiver<BladeWsEvent>,
    ) {
        let mut disconnected_broadcast = false;
        while let Some(event) = event_rx.recv().await {
            if !self.is_active_connection(connection_id) {
                return;
            }

            match &event {
                BladeWsEvent::Connected {
                    user_id,
                    server_version,
                    capabilities,
                } => {
                    // Hold subscribers lock while setting auth_state and broadcasting
                    // Connected so add_subscriber() sees a consistent atomic snapshot.
                    let mut sub_state = self.subscribers.lock().await;
                    if !self.is_active_connection(connection_id) {
                        return;
                    }
                    sub_state.auth_state = Some(AuthState {
                        user_id: user_id.clone(),
                        server_version: server_version.clone(),
                        capabilities: capabilities.clone(),
                    });
                    {
                        let mut state = self.state.write().await;
                        *state = ConnectionState::Connected;
                    }
                    sub_state
                        .subscribers
                        .retain(|subscriber| subscriber.send(event.clone()).is_ok());
                    continue;
                }
                BladeWsEvent::Session { session_id, .. }
                    if self.is_active_connection(connection_id) =>
                {
                    let mut current_session = self.session_id.write().await;
                    *current_session = Some(session_id.clone());
                }
                BladeWsEvent::Disconnected => {
                    if self.clear_connection_if_active(connection_id).await {
                        self.broadcast_event(connection_id, BladeWsEvent::Disconnected)
                            .await;
                        disconnected_broadcast = true;
                    }
                    break;
                }
                _ => {}
            }

            self.broadcast_event(connection_id, event).await;
        }

        if !disconnected_broadcast && self.clear_connection_if_active(connection_id).await {
            self.broadcast_event(connection_id, BladeWsEvent::Disconnected)
                .await;
        }
    }

    async fn wait_for_authenticated(
        &self,
        event_rx: &mut mpsc::UnboundedReceiver<BladeWsEvent>,
    ) -> Result<(), String> {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match event_rx.recv().await {
                    Some(BladeWsEvent::Connected { .. }) => return Ok(()),
                    Some(BladeWsEvent::Error { message, .. }) => {
                        return Err(format!("Authentication failed: {}", message));
                    }
                    Some(BladeWsEvent::Disconnected) => {
                        return Err("WebSocket disconnected before authentication".to_string());
                    }
                    Some(_) => {}
                    None => return Err("WebSocket closed before authentication".to_string()),
                }
            }
        })
        .await
        .map_err(|_| "WebSocket authentication timed out".to_string())?
    }

    async fn get_client(&self) -> Result<BladeWsClient, String> {
        let client_lock = self.client.lock().await;
        client_lock
            .as_ref()
            .map(|(_, client)| client.clone())
            .ok_or_else(|| "Not connected".to_string())
    }

    pub async fn request_history_list(
        self: &Arc<Self>,
        project_id: String,
    ) -> Result<Vec<crate::blade_protocol::ConversationSummary>, String> {
        let mut event_rx = self.ensure_connected().await?;
        self.wait_for_authenticated(&mut event_rx).await?;

        let request_id = format!("history-list-{}", uuid::Uuid::new_v4());
        let client = self.get_client().await?;
        client
            .send_history_list_request(request_id.clone(), project_id)
            .await?;

        tokio::time::timeout(Duration::from_secs(15), async move {
            loop {
                match event_rx.recv().await {
                    Some(BladeWsEvent::HistoryListResponse {
                        request_id: response_id,
                        conversations,
                    }) if response_id == request_id => return Ok(conversations),
                    Some(BladeWsEvent::Error {
                        request_id: error_request_id,
                        message,
                        ..
                    }) if error_request_id
                        .as_deref()
                        .is_none_or(|value| value == request_id) =>
                    {
                        return Err(message);
                    }
                    Some(BladeWsEvent::Disconnected) => {
                        return Err(
                            "WebSocket disconnected while waiting for history list response"
                                .to_string(),
                        );
                    }
                    Some(_) => {}
                    None => {
                        return Err(
                            "WebSocket closed while waiting for history list response".to_string()
                        );
                    }
                }
            }
        })
        .await
        .map_err(|_| "Timed out waiting for history list response".to_string())?
    }

    pub async fn request_history_detail(
        self: &Arc<Self>,
        session_id: String,
    ) -> Result<crate::blade_protocol::FullConversation, String> {
        let mut event_rx = self.ensure_connected().await?;
        self.wait_for_authenticated(&mut event_rx).await?;

        let request_id = format!("history-detail-{}", uuid::Uuid::new_v4());
        let client = self.get_client().await?;
        client
            .send_history_detail_request(request_id.clone(), session_id)
            .await?;

        tokio::time::timeout(Duration::from_secs(15), async move {
            loop {
                match event_rx.recv().await {
                    Some(BladeWsEvent::HistoryDetailResponse {
                        request_id: response_id,
                        conversation,
                    }) if response_id == request_id => return Ok(conversation),
                    Some(BladeWsEvent::Error {
                        request_id: error_request_id,
                        message,
                        ..
                    }) if error_request_id
                        .as_deref()
                        .is_none_or(|value| value == request_id) =>
                    {
                        return Err(message);
                    }
                    Some(BladeWsEvent::Disconnected) => {
                        return Err(
                            "WebSocket disconnected while waiting for history detail response"
                                .to_string(),
                        );
                    }
                    Some(_) => {}
                    None => {
                        return Err("WebSocket closed while waiting for history detail response"
                            .to_string());
                    }
                }
            }
        })
        .await
        .map_err(|_| "Timed out waiting for history detail response".to_string())?
    }

    pub async fn request_zlp(self: &Arc<Self>, payload: Value) -> Result<Value, String> {
        let mut event_rx = self.ensure_connected().await?;
        self.wait_for_authenticated(&mut event_rx).await?;

        let request_id = format!("zlp-{}", uuid::Uuid::new_v4());
        let client = self.get_client().await?;
        client.send_zlp_request(request_id.clone(), payload).await?;

        tokio::time::timeout(Duration::from_secs(15), async move {
            loop {
                match event_rx.recv().await {
                    Some(BladeWsEvent::ZlpResponse {
                        request_id: response_id,
                        response,
                    }) if response_id == request_id => return Ok(response),
                    Some(BladeWsEvent::Error {
                        request_id: error_request_id,
                        message,
                        ..
                    }) if error_request_id
                        .as_deref()
                        .is_none_or(|value| value == request_id) =>
                    {
                        return Err(message);
                    }
                    Some(BladeWsEvent::Disconnected) => {
                        return Err(
                            "WebSocket disconnected while waiting for ZLP response".to_string()
                        );
                    }
                    Some(_) => {}
                    None => {
                        return Err("WebSocket closed while waiting for ZLP response".to_string());
                    }
                }
            }
        })
        .await
        .map_err(|_| "Timed out waiting for ZLP response".to_string())?
    }

    /// Send a chat message with storage mode and an explicit request id.
    pub async fn send_message_with_storage_mode_and_id(
        &self,
        request_id: String,
        session_id: Option<String>,
        model_id: String,
        message: String,
        images: Option<Vec<crate::protocol::ChatImage>>,
        workspace: Option<WorkspaceInfo>,
        storage_mode: Option<String>,
        mode: Option<String>,
        local_conversation_state: Option<crate::blade_ws_client::LocalConversationState>,
        tools: Option<Vec<Value>>,
        tool_choice: Option<Value>,
        parallel_tool_calls: Option<bool>,
        tool_catalog: Option<Value>,
        tag: Option<String>,
        tags: Option<Vec<String>>,
    ) -> Result<(), String> {
        {
            let mut current_storage_mode = self.storage_mode.write().await;
            *current_storage_mode = storage_mode.clone();
        }

        let client = self.get_client().await?;
        client
            .send_message_with_storage_mode_and_id(
                request_id,
                session_id,
                model_id,
                message,
                images,
                workspace,
                storage_mode,
                mode,
                local_conversation_state,
                tools,
                tool_choice,
                parallel_tool_calls,
                tool_catalog,
                tag,
                tags,
            )
            .await
    }

    /// Send a tool result
    pub async fn send_tool_result(
        &self,
        session_id: String,
        tool_call_id: String,
        result: ToolResult,
        model_id: Option<String>,
    ) -> Result<(), String> {
        let client = self.get_client().await?;
        client
            .send_tool_result(session_id, tool_call_id, result, model_id)
            .await
    }

    pub async fn send_approval_response(
        &self,
        session_id: String,
        approval_id: String,
        tool_call_id: String,
        approved: bool,
    ) -> Result<(), String> {
        let client = self.get_client().await?;
        client
            .send_approval_response(session_id, approval_id, tool_call_id, approved)
            .await
    }

    pub async fn send_cancel_request(
        &self,
        request_id: Option<String>,
        session_id: Option<String>,
    ) -> Result<(), String> {
        let client = self.get_client().await?;
        client.send_cancel_request(request_id, session_id).await
    }

    /// Send conversation context
    pub async fn send_conversation_context(
        &self,
        request_id: String,
        session_id: String,
        messages: Vec<serde_json::Value>,
    ) -> Result<(), String> {
        let client = self.get_client().await?;
        client
            .send_conversation_context(request_id, session_id, messages)
            .await
    }

    pub async fn send_context_pack_response(
        &self,
        request_id: String,
        response_type: String,
        payload: crate::blade_protocol::ContextPackPayload,
    ) -> Result<(), String> {
        let client = self.get_client().await?;
        client
            .send_context_pack_response(request_id, response_type, payload)
            .await
    }

    /// Disconnect the WebSocket
    pub async fn disconnect(&self) {
        let _waiter = DisconnectWaiterGuard::enter(&self.disconnect_waiters);
        self.cancel_in_flight_connect();
        let _connect_guard = self.connect_lock.lock().await;
        self.disconnect_locked().await;
    }

    async fn disconnect_locked(&self) {
        // Invalidate any running fanout task before tearing down the socket.
        self.active_connection_id.fetch_add(1, Ordering::SeqCst);

        {
            let mut state = self.state.write().await;
            *state = ConnectionState::Disconnected;
        }

        // Close the client first, then drop it.
        let client_to_close = {
            let mut client_lock = self.client.lock().await;
            client_lock.take().map(|(_, client)| client)
        };
        let session_id = self.get_session_id().await;

        // Clear subscribers and auth_state atomically
        {
            let mut sub_state = self.subscribers.lock().await;
            sub_state.auth_state = None;
            sub_state.subscribers.clear();
        }

        // Clear session
        {
            let mut session = self.session_id.write().await;
            *session = None;
        }

        {
            let mut storage_mode = self.storage_mode.write().await;
            *storage_mode = None;
        }

        if let Some(client) = client_to_close {
            match tokio::time::timeout(
                DISCONNECT_CLOSE_TIMEOUT,
                client.close_with_session_disconnect(session_id, DISCONNECT_FLUSH_WINDOW),
            )
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    eprintln!("[WS MANAGER] Failed to send disconnect: {}", error);
                }
                Err(_) => {
                    eprintln!("[WS MANAGER] Timed out while sending disconnect");
                }
            }
        }

        eprintln!("[WS MANAGER] Disconnected");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stale_fanout_disconnect_does_not_wipe_newer_connection() {
        let manager = Arc::new(WsConnectionManager::new(
            "https://example.invalid".to_string(),
            "key".to_string(),
        ));

        // Simulate connection #1 becoming active, then replaced by connection #2.
        manager.active_connection_id.store(2, Ordering::SeqCst);
        {
            let mut client_lock = manager.client.lock().await;
            *client_lock = Some((
                2,
                BladeWsClient::new("https://example.invalid".to_string(), "key".to_string()),
            ));
        }
        {
            let mut state = manager.state.write().await;
            *state = ConnectionState::Connected;
        }
        {
            let mut sub = manager.subscribers.lock().await;
            sub.auth_state = Some(AuthState {
                user_id: "u2".to_string(),
                server_version: "1.0".to_string(),
                capabilities: vec![],
            });
        }
        let mut sub_rx = manager.add_subscriber().await;
        // Consume replayed Connected for connection #2.
        assert!(matches!(
            sub_rx.try_recv(),
            Ok(BladeWsEvent::Connected { user_id, .. }) if user_id == "u2"
        ));

        // Old fanout task for connection #1 receives Disconnected and exits.
        let (old_tx, old_rx) = mpsc::unbounded_channel();
        old_tx.send(BladeWsEvent::Disconnected).unwrap();
        drop(old_tx);
        Arc::clone(&manager).run_event_fanout(1, old_rx).await;

        // Connection #2 must remain intact and subscriber must NOT get a spurious Disconnected.
        assert_eq!(*manager.state.read().await, ConnectionState::Connected);
        assert!(manager.get_client().await.is_ok());
        assert!(sub_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn add_subscriber_receives_connected_once_without_race() {
        let manager = Arc::new(WsConnectionManager::new(
            "https://example.invalid".to_string(),
            "key".to_string(),
        ));
        manager.active_connection_id.store(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::unbounded_channel();

        let mut early_sub = manager.add_subscriber().await;
        tx.send(BladeWsEvent::Connected {
            user_id: "u1".to_string(),
            server_version: "1.0".to_string(),
            capabilities: vec!["cap".to_string()],
        })
        .unwrap();

        let fanout = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move { manager.run_event_fanout(1, rx).await }
        });

        assert!(matches!(
            early_sub.recv().await,
            Some(BladeWsEvent::Connected { user_id, .. }) if user_id == "u1"
        ));

        // Late subscriber added after Connected gets replayed Connected immediately.
        let mut late_sub = manager.add_subscriber().await;
        assert!(matches!(
            late_sub.try_recv(),
            Ok(BladeWsEvent::Connected { user_id, .. }) if user_id == "u1"
        ));
        assert!(late_sub.try_recv().is_err());

        drop(tx);
        let _ = fanout.await;
    }

    #[tokio::test]
    async fn disconnect_cancels_in_flight_connect_retry_promptly() {
        // Bind and immediately drop a loopback listener to obtain a port that
        // rejects connections so connect() enters its retry/backoff loop.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let manager = Arc::new(WsConnectionManager::new(
            format!("http://127.0.0.1:{}", port),
            "key".to_string(),
        ));

        let connect_task = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move { manager.ensure_connected().await }
        });

        // Wait until connect_locked() has armed connect_cancel.
        let armed = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if manager.connect_cancel.lock().unwrap().is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(armed.is_ok(), "connect attempt should arm cancellation token");

        // Disconnect must cancel the in-flight retry loop promptly instead of
        // waiting on connect_lock for the multi-minute backoff schedule.
        let disconnect_result =
            tokio::time::timeout(Duration::from_millis(500), manager.disconnect()).await;
        assert!(
            disconnect_result.is_ok(),
            "disconnect() should not block on in-flight connect retries"
        );

        let connect_result = tokio::time::timeout(Duration::from_millis(500), connect_task)
            .await
            .expect("connect task should exit promptly after cancellation")
            .expect("connect task should not panic");
        assert!(connect_result.is_err());
        assert_eq!(*manager.state.read().await, ConnectionState::Disconnected);
    }
}
