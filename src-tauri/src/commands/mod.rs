pub mod acp;
pub mod cache;

pub mod chat;
pub mod files;
pub mod history;
pub mod integrations;
pub mod misc;
pub mod project;
pub mod remote_control;
pub mod screenshot;
pub mod settings_local_ai;
pub mod settings_remote;
pub mod sso;
pub mod state;
pub mod symbols;
pub mod tools;
pub mod uncommitted;

/// Defense-in-depth window guard ensuring privileged administration commands
/// can only be invoked from the primary desktop webview window (`"main"`).
pub(crate) fn require_main_window(window: &tauri::WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("This operation is only available from the main desktop window.".to_string());
    }
    Ok(())
}
