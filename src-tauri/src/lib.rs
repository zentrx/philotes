pub mod adapters;
pub mod notification;
pub mod platform;
pub mod runtime;
pub mod session_broker;
pub mod supervisor;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(runtime::setup_main_shell)
        .invoke_handler(tauri::generate_handler![
            runtime::bootstrap_state,
            runtime::select_tool,
            runtime::open_settings,
            runtime::refresh_tool,
            runtime::set_tool_enabled,
            runtime::set_tab_order,
            runtime::reset_tab_order,
            runtime::set_theme_preference,
            runtime::set_do_not_disturb,
            runtime::add_account,
            runtime::activate_account,
            runtime::set_default_account,
            runtime::remove_account,
            runtime::import_nytimes_session_cookie,
            runtime::emit_test_notification,
            runtime::notification_snapshot,
            runtime::session_summary,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Philotes");
}
