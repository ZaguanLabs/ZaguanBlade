#![deny(clippy::disallowed_methods, clippy::disallowed_types)]

// M5.6 — mimalloc global allocator. glibc malloc retains freed memory (it does not
// return it to the OS), which inflated peak RSS during large indexes; mimalloc
// returns memory promptly, lowering steady-state RSS on huge repos (validated by
// the inspiration project). Defined in the library so the app, examples and tests
// all share it. Cross-platform (Linux/macOS/Windows); the Tauri-bundle build spike
// on macOS/Windows is unverified here (Linux only).
#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

pub mod agent_instructions;
pub mod agent_skills;
pub mod agentic_loop;
pub mod ai_workflow;
pub mod app_state;
pub mod blade_endpoint;
pub mod blade_event_scheduler;
pub mod blade_protocol;
pub mod blade_ws_client;
pub mod buffer_snapshot;
pub mod chat_manager;
pub mod chat_orchestrator;
pub mod commands;
pub mod config;
pub mod context_pack;
pub mod conversation;
pub mod conversation_memory;
pub mod conversation_store;
pub mod core_state;
pub mod credential_store;
pub mod document_service;
pub mod integrations;
mod index_policy;
pub mod environment;
pub mod ephemeral_commands;
pub mod ephemeral_documents;
pub mod events;
pub mod explorer;
pub mod feature_flags;
pub use zblade_ast::{file_lang, stable_hash, tree_sitter};
pub use zblade_index as symbol_index;
pub mod file_state_sync;
pub mod fs_watcher;
pub mod git;
pub mod gitignore_filter;
pub mod history;
pub mod language_service;
pub mod linux_webkit_workaround;
pub mod local_artifacts;
pub mod local_index;

pub mod models;
pub mod post_edit_validation;
pub mod project;
pub mod project_settings;
pub mod project_state;
pub mod protocol;
pub mod protocol_dispatcher;
pub mod providers;
pub mod reasoning_parser;
pub mod remote_control;
pub mod screenshot;
pub mod secrets;
pub mod semantic_patch;
pub mod sso;
pub mod startup;
pub mod startup_marks;
mod symbol_wire;
pub mod telegram_service;
pub mod terminal;
pub mod tool_execution;
pub mod tools;
pub mod uncommitted_changes;
pub mod utils;
pub mod warmup;
pub mod warmup_bundle;
pub mod workflow_controller;
pub mod workspace_manager;
pub mod worktree;
pub mod ws_connection_manager;
pub mod xml_parser;

pub use app_state::AppState;

/// ZaguanBlade - AI-Native Intelligent Code Editor
#[derive(Debug)]
pub struct Cli {
    /// Optional path to open as workspace root
    pub path: Option<String>,
}

impl Cli {
    pub fn parse() -> Self {
        let mut args = std::env::args().skip(1);
        let mut path = None;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "-h" | "--help" => {
                    println!(
                        "{} {}\n{}\n\nUsage: zblade [PATH]",
                        env!("CARGO_PKG_NAME"),
                        env!("CARGO_PKG_VERSION"),
                        env!("CARGO_PKG_DESCRIPTION")
                    );
                    std::process::exit(0);
                }
                "-V" | "--version" => {
                    println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
                    std::process::exit(0);
                }
                "--" => {
                    if path.is_none() {
                        path = args.next();
                    }
                    break;
                }
                _ if arg.starts_with('-') => {}
                _ => {
                    if path.is_none() {
                        path = Some(arg);
                    }
                }
            }
        }
        Self { path }
    }
}

/// Maps persisted theme IDs to their exact `--bg-app` RGBA surface color so
/// the native window frame matches the webview before first paint.
pub(crate) fn theme_background_color(theme_id: &str) -> tauri::window::Color {
    match theme_id.trim() {
        "blade-coder" => tauri::window::Color(18, 15, 12, 255),
        "blade-cream" => tauri::window::Color(249, 248, 246, 255),
        "blade-robot" => tauri::window::Color(213, 217, 224, 255),
        "nebula-dust" => tauri::window::Color(22, 11, 31, 255),
        "alpine-frost" => tauri::window::Color(237, 242, 247, 255),
        _ => tauri::window::Color(16, 19, 26, 255), // zaguan-dark (#10131a)
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    crate::startup_marks::record("process_entry");
    crate::linux_webkit_workaround::apply();

    let cli = Cli::parse();

    // Resolve relative paths (like "." or "..") to absolute paths
    let resolved_path = cli.path.map(|p| {
        let path = std::path::PathBuf::from(&p);
        if path.is_relative() {
            // For AppImage: Use OWD (Original Working Directory) if available
            // AppImages change CWD to their mount point, but preserve the original in OWD
            let cwd = std::env::var("OWD")
                .ok()
                .map(std::path::PathBuf::from)
                .or_else(|| std::env::current_dir().ok());

            cwd.map(|dir| dir.join(&path))
                .and_then(|full| std::fs::canonicalize(&full).ok())
                .map(|abs| abs.to_string_lossy().to_string())
                .unwrap_or_else(|| {
                    eprintln!("[WARN] Failed to resolve relative path: {}", p);
                    p
                })
        } else {
            // Already absolute, just canonicalize if possible
            std::fs::canonicalize(&path)
                .map(|abs| abs.to_string_lossy().to_string())
                .unwrap_or(p)
        }
    });

    tauri::Builder::default()
        .manage(AppState::new(resolved_path))
        .manage(terminal::TerminalManager::new())
        .setup(|app| {
            crate::startup_marks::record("tauri_setup");
            {
                use tauri::Manager;
                let state = app.state::<AppState>();
                let saved_theme = state.config.lock().unwrap().theme.clone();
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.set_background_color(Some(theme_background_color(&saved_theme)));
                }
            }
            // Safety fallback: if frontend initialization stalls or throws before calling
            // show_main_window, ensure the main window does not remain permanently hidden.
            let reveal_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                use tauri::Manager;
                tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
                if let Some(window) = reveal_handle.get_webview_window("main") {
                    if !window.is_visible().unwrap_or(true) {
                        eprintln!(
                            "[STARTUP] Main window still hidden after 2.5s; revealing via Rust fallback"
                        );
                        let _ = window.show();
                    }
                }
            });
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                use std::sync::atomic::Ordering;
                use tauri::{Emitter, Manager};
                let state = handle.state::<AppState>();
                let config_path = crate::config::default_api_config_path();

                // Hydrate all OS keyring secrets (and migrate any legacy plaintext api.json secrets)
                // concurrently with WebView startup (never blocking window creation).
                let mut legacy_disk_cfg = state.config.lock().unwrap().clone();
                if state.api_key_from_env.load(Ordering::Relaxed) {
                    // Never treat an ephemeral BLADE_API_KEY env override as a legacy disk secret.
                    legacy_disk_cfg.api_key.clear();
                }
                let hydrate_path = config_path.clone();
                let hydrated = tokio::task::spawn_blocking(move || {
                    crate::config::hydrate_and_migrate_secrets(&hydrate_path, &legacy_disk_cfg)
                })
                .await
                .unwrap_or_default();

                let mut remote_changed = false;
                let mut local_changed = false;
                let mut ws_api_key_update: Option<(String, String)> = None;
                {
                    let mut cfg = state.config.lock().unwrap();
                    if !state.api_key_from_env.load(Ordering::Relaxed) && cfg.api_key.trim().is_empty()
                    {
                        if let Some(api_key) = hydrated.api_key {
                            cfg.api_key = api_key.clone();
                            ws_api_key_update = Some((api_key, cfg.user_id.clone()));
                            remote_changed = true;
                        }
                    }
                    if cfg.telegram_bot_token.trim().is_empty() {
                        if let Some(token) = hydrated.telegram_bot_token {
                            cfg.telegram_bot_token = token;
                        }
                    }
                    if cfg.ollama_cloud_api_key.trim().is_empty() {
                        if let Some(cloud_key) = hydrated.ollama_cloud_api_key {
                            cfg.ollama_cloud_api_key = cloud_key;
                            local_changed = true;
                        }
                    }
                }
                if let Some((api_key, user_id)) = ws_api_key_update {
                    let blade_url = crate::config::default_blade_url();
                    state
                        .warmup_client
                        .update_credentials(blade_url.clone(), api_key.clone(), user_id);
                    state
                        .ws_connection
                        .update_credentials(blade_url, api_key)
                        .await;
                }
                state.mark_keyring_hydrated();
                if remote_changed {
                    let _ = handle.emit("remote-settings-changed", ());
                }
                if local_changed {
                    let _ = handle.emit("local-ai-settings-changed", ());
                }

                // Ensure prompts dir in background instead of blocking AppState::new().
                let _ = tokio::task::spawn_blocking(crate::config::ensure_global_prompts_dir).await;

                let default_ollama_url = crate::config::default_ollama_url();
                let (should_detect_local_ollama, telegram_bot_token, persisted_chat_id) = {
                    let config = state.config.lock().unwrap();
                    let detect = !config.ollama_enabled
                        && (config.ollama_url.trim().is_empty()
                            || config.ollama_url.trim_end_matches('/')
                                == default_ollama_url.trim_end_matches('/'));
                    (
                        detect,
                        config.telegram_bot_token.trim().to_string(),
                        config.telegram_chat_id.clone(),
                    )
                };

                if should_detect_local_ollama
                    && crate::models::ollama::test_connection(&default_ollama_url, false, "")
                        .await
                        .is_ok()
                {
                    let _write_guard = state.config_write_lock.lock().await;
                    let save_path = config_path.clone();
                    let url_to_save = default_ollama_url.clone();
                    if let Err(e) = tokio::task::spawn_blocking(move || {
                        crate::config::save_ollama_auto_detected(&save_path, &url_to_save)
                    })
                    .await
                    .map_err(|e| format!("auto-save Ollama settings task failed: {}", e))
                    .and_then(|result| result)
                    {
                        eprintln!("[CONFIG] Failed to persist detected Ollama settings: {}", e);
                    } else {
                        {
                            let mut config = state.config.lock().unwrap();
                            config.ollama_enabled = true;
                            config.ollama_url = default_ollama_url.clone();
                        }
                        crate::models::ollama::clear_cache();
                        eprintln!(
                            "[CONFIG] Detected local Ollama at {}; enabled local AI settings",
                            default_ollama_url
                        );
                        let _ = handle.emit("local-ai-settings-changed", ());
                    }
                }

                if !telegram_bot_token.is_empty() {
                    match crate::telegram_service::fetch_bot_username(&telegram_bot_token).await {
                        Ok(bot_username) => {
                            state
                                .remote_control
                                .set_configured_with_chat(bot_username.clone(), persisted_chat_id)
                                .await;
                            crate::telegram_service::start_polling(
                                handle.clone(),
                                telegram_bot_token,
                                bot_username,
                            )
                            .await;
                        }
                        Err(e) => {
                            eprintln!("[Telegram] Failed to verify saved bot token at startup: {}", e);
                        }
                    }
                }
            });

            Ok(())
        })
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .invoke_handler(tauri::generate_handler![
            // Misc
            commands::misc::toggle_devtools,
            commands::misc::log_frontend,
            commands::misc::frontend_shell_ready,
            commands::misc::set_window_title,
            commands::misc::get_runtime_debug_flags,
            // Startup marks (P0 performance baseline)
            crate::startup_marks::record_startup_mark,
            crate::startup_marks::get_startup_marks,
            // Files
            commands::files::open_workspace,
            commands::files::list_files,
            commands::files::search_workspace_paths,
            commands::files::write_file_content,
            commands::files::open_file_in_editor,
            commands::files::read_workspace_binary_file,
            commands::files::workspace_paths_exist,
            // Project
            commands::project::get_current_workspace,
            commands::project::load_project_state,
            commands::project::save_project_state,
            commands::project::graceful_shutdown_with_state,
            commands::project::get_project_id,
            commands::project::load_project_settings,
            commands::project::save_project_settings,
            commands::project::get_skill_diagnostics,
            commands::project::init_zblade_directory,
            commands::project::has_zblade_directory,
            // Screenshot
            commands::screenshot::list_capturable_windows,
            commands::screenshot::capture_window,
            commands::screenshot::capture_window_region,
            // Settings
            commands::integrations::get_integration_settings,
            commands::integrations::get_symbols_index_status,
            commands::integrations::save_integration_settings,
            commands::integrations::prepare_integration_test,
            commands::integrations::prepare_mcp_connection,
            commands::integrations::connect_mcp,
            commands::integrations::get_remembered_mcp_launches,
            commands::integrations::forget_mcp_launch,
            commands::integrations::get_mcp_connections,
            commands::integrations::disconnect_mcp,
            commands::integrations::refresh_mcp_catalog,
            commands::integrations::get_mcp_catalog,
            commands::integrations::get_mcp_resource_servers,
            commands::integrations::list_mcp_resources,
            commands::integrations::read_mcp_resource,
            commands::integrations::get_mcp_prompt_servers,
            commands::integrations::list_mcp_prompts,
            commands::integrations::get_mcp_prompt,
            commands::integrations::sign_in_mcp_server,
            commands::integrations::cancel_mcp_sign_in,
            commands::integrations::sign_out_mcp_server,
            commands::integrations::get_mcp_sign_in_status,
            commands::integrations::get_mcp_turn_state,
            commands::integrations::respond_mcp_tool_call,
            commands::integrations::respond_mcp_elicitation,
            commands::integrations::get_mcp_result_artifact,
            commands::integrations::run_integration_test,
            commands::integrations::cancel_integration_test,
            commands::integrations::set_integration_secret,
            commands::acp::prepare_acp_conversation,
            commands::acp::start_acp_conversation,
            commands::acp::get_acp_conversation,
            commands::acp::send_acp_prompt,
            commands::acp::cancel_acp_turn,
            commands::acp::respond_acp_permission,
            commands::acp::set_acp_config,
            commands::acp::authenticate_acp_agent,
            commands::acp::respond_acp_elicitation,
            commands::acp::sign_in_acp_agent_in_terminal,
            commands::acp::close_acp_conversation,
            commands::settings_remote::get_remote_ai_settings,
            commands::settings_remote::save_remote_ai_settings,
            commands::settings_remote::save_display_settings,
            commands::sso::start_sso_login,
            commands::sso::cancel_sso_login,
            commands::sso::sign_out_zaguan,
            commands::settings_local_ai::get_local_ai_settings,
            commands::settings_local_ai::save_local_ai_settings,
            commands::settings_local_ai::test_local_ollama_connection,
            commands::settings_local_ai::refresh_local_ollama_models,
            commands::settings_local_ai::test_local_openai_compat_connection,
            commands::settings_local_ai::refresh_local_openai_compat_models,
            commands::settings_local_ai::list_local_models_with_prompt_status,
            // Chat
            commands::chat::list_models,
            commands::chat::get_conversation,
            commands::chat::get_conversation_page,
            commands::chat::get_conversation_tail,
            commands::chat::get_conversation_metadata,
            commands::chat::load_conversation_page,
            commands::chat::truncate_conversation,
            commands::chat::list_conversations,
            commands::chat::load_conversation,
            commands::chat::get_chat_status,
            commands::chat::is_local_model_active,
            // Tools & Changes
            commands::tools::submit_command_result,
            commands::tools::approve_tool_decision,
            commands::tools::send_approval_response,
            commands::tools::approve_single_command,
            crate::terminal::execute_terminal_command,
            crate::terminal::execute_native_command,
            crate::terminal::cancel_command_execution,
            // History
            commands::history::get_file_history,
            commands::history::revert_file_to_snapshot,
            commands::history::undo_batch,
            // Uncommitted Changes (Accept/Reject)
            commands::uncommitted::get_uncommitted_changes,
            commands::uncommitted::get_uncommitted_change_for_file,
            commands::uncommitted::accept_change,
            commands::uncommitted::accept_file_changes,
            commands::uncommitted::accept_all_changes,
            commands::uncommitted::reject_change,
            commands::uncommitted::reject_file_changes,
            commands::uncommitted::reject_all_changes,
            // Cache
            commands::cache::warmup_cache,
            commands::cache::should_rewarm_cache,
            // State (Headless Core)
            commands::state::bootstrap_state,
            commands::state::get_feature_flags,
            // Local Symbols Index
            commands::symbols::resolve_local_symbol_at,
            commands::symbols::get_local_symbol_graph,
            // Git commands
            git::git_status_summary,
            git::git_status_files,
            git::git_stage_file,
            git::git_unstage_file,
            git::git_stage_all,
            git::git_unstage_all,
            git::git_commit,
            git::git_commit_preflight,
            git::git_push,
            git::git_diff,
            git::git_generate_commit_message,
            git::git_generate_commit_message_ai,
            git::git_log,
            git::git_commit_stats,
            git::git_remote_url,
            // Remote Control
            commands::remote_control::get_remote_control_status,
            commands::remote_control::set_telegram_bot_token,
            commands::remote_control::regenerate_telegram_pairing_token,
            commands::remote_control::disconnect_remote_control,
            // Ephemeral
            ephemeral_commands::close_ephemeral_document,
            ephemeral_commands::save_ephemeral_document_to_workspace,
            // Protocol Dispatcher
            protocol_dispatcher::dispatch,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                use tauri::Manager;
                let state = app.state::<AppState>();
                // Terminate all active interactive terminals, blocking commands,
                // and background jobs so child processes never outlive the app.
                app.state::<crate::terminal::TerminalManager>()
                    .terminate_all();
                tauri::async_runtime::block_on(state.integrations.shutdown());
            }
        });
}
