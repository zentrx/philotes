use crate::{
    adapters::{
        google_calendar, google_chat, google_keep, google_messages, google_tasks,
        nytimes_connections, nytimes_connections_archive, nytimes_wordle, nytimes_wordle_archive,
        NavigationDisposition,
    },
    notification::NotificationState,
    session_broker::{NewSessionAccount, ProviderId},
    supervisor::{Supervisor, SupervisorSnapshot, ThemePreference, WebviewSyncAction},
};
use std::sync::Arc;
use tauri::{
    webview::{NewWindowResponse, PageLoadEvent, WebviewBuilder},
    window::WindowBuilder,
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, Rect, WebviewUrl, WindowEvent,
};

pub const MAIN_WINDOW_LABEL: &str = "main";
pub const SHELL_WEBVIEW_LABEL: &str = "shell";
pub const INITIAL_WINDOW_WIDTH: f64 = 1150.0;
pub const INITIAL_WINDOW_HEIGHT: f64 = 750.0;
pub const TOP_BAR_HEIGHT: f64 = 52.0;

pub const EVENT_STATE_UPDATED: &str = "philotes://state-updated";
pub const EVENT_NOTIFICATIONS_UPDATED: &str = "philotes://notifications-updated";

/// Initializes the main Philotes container window, attaches the `"shell"` UI child webview,
/// hooks NotificationWorker live broadcasts, and reconciles initial tool adapter webviews.
pub fn setup_main_shell(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let supervisor = Supervisor::start_default().map_err(std::io::Error::other)?;

    #[cfg(target_os = "linux")]
    {
        use crate::platform::PlatformAdapter;
        let linux = crate::platform::linux::LinuxPlatformAdapter::new();
        let system_scheme = linux.detect_color_scheme();
        supervisor.set_color_scheme(system_scheme);
        linux.apply_gtk_theme(supervisor.effective_color_scheme());
    }

    let handle = app.handle().clone();
    supervisor
        .attach_ui_listener(Arc::new(move |notif_state: &NotificationState| {
            let _ = handle.emit_to(
                SHELL_WEBVIEW_LABEL,
                EVENT_NOTIFICATIONS_UPDATED,
                notif_state.clone(),
            );
        }))
        .map_err(std::io::Error::other)?;

    let initial_actions = supervisor
        .reconcile_webviews()
        .map_err(std::io::Error::other)?;

    app.manage(supervisor);

    let main_window = WindowBuilder::new(app, MAIN_WINDOW_LABEL)
        .title("Philotes")
        .inner_size(INITIAL_WINDOW_WIDTH, INITIAL_WINDOW_HEIGHT)
        .min_inner_size(420.0, 360.0)
        .build()?;

    let _shell_webview = main_window.add_child(
        WebviewBuilder::new(SHELL_WEBVIEW_LABEL, WebviewUrl::App("index.html".into())),
        LogicalPosition::new(0.0, 0.0),
        LogicalSize::new(INITIAL_WINDOW_WIDTH, INITIAL_WINDOW_HEIGHT),
    )?;

    let resize_app = app.handle().clone();
    main_window.on_window_event(move |event| {
        if matches!(event, WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }) {
            let supervisor = resize_app.state::<Supervisor>();
            sync_layout(&resize_app, &supervisor);
        }
    });

    let app_handle = app.handle().clone();
    let supervisor_state = app_handle.state::<Supervisor>();
    apply_webview_actions(&app_handle, &supervisor_state, initial_actions)
        .map_err(std::io::Error::other)?;

    Ok(())
}

fn emit_state_to_shell(app: &AppHandle, supervisor: &Supervisor) {
    let _ = app.emit_to(SHELL_WEBVIEW_LABEL, EVENT_STATE_UPDATED, supervisor.snapshot());
}

fn window_logical_size(app: &AppHandle) -> (f64, f64) {
    let Some(window) = app.get_window(MAIN_WINDOW_LABEL) else {
        return (INITIAL_WINDOW_WIDTH, INITIAL_WINDOW_HEIGHT);
    };
    let scale = window.scale_factor().unwrap_or(1.0);
    match window.inner_size() {
        Ok(phys) => {
            let logical = phys.to_logical::<f64>(scale);
            (logical.width.max(320.0), logical.height.max(200.0))
        }
        Err(_) => (INITIAL_WINDOW_WIDTH, INITIAL_WINDOW_HEIGHT),
    }
}

/// Synchronizes `"shell"` and active tool child webview bounds within `"main"`.
pub fn sync_layout(app: &AppHandle, supervisor: &Supervisor) {
    let (width, height) = window_logical_size(app);
    let active_tool_webview = supervisor.active_visible_tool_webview();

    if let Some(shell) = app.get_webview(SHELL_WEBVIEW_LABEL) {
        let shell_height = if active_tool_webview.is_some() {
            TOP_BAR_HEIGHT
        } else {
            height
        };
        let _ = shell.set_bounds(Rect {
            position: LogicalPosition::new(0.0, 0.0).into(),
            size: LogicalSize::new(width, shell_height).into(),
        });
    }

    for desc in crate::adapters::registered_tools() {
        if let Some(wv) = app.get_webview(&desc.webview_label) {
            if active_tool_webview.as_deref() == Some(desc.webview_label.as_str()) {
                let content_height = (height - TOP_BAR_HEIGHT).max(1.0);
                let _ = wv.set_bounds(Rect {
                    position: LogicalPosition::new(0.0, TOP_BAR_HEIGHT).into(),
                    size: LogicalSize::new(width, content_height).into(),
                });
                let _ = wv.show();
            } else {
                let _ = wv.hide();
            }
        }
    }
}

/// Executes Supervisor-planned mount, remount, visibility, and unmount operations.
pub fn apply_webview_actions(
    app: &AppHandle,
    supervisor: &Supervisor,
    actions: Vec<WebviewSyncAction>,
) -> Result<(), String> {
    for action in actions {
        match action {
            WebviewSyncAction::Unmount { webview_label, .. } => {
                if let Some(existing) = app.get_webview(&webview_label) {
                    let _ = existing.hide();
                    let _ = existing.close();
                }
            }
            WebviewSyncAction::SetVisibility {
                webview_label,
                visible,
                ..
            } => {
                if let Some(wv) = app.get_webview(&webview_label) {
                    if visible {
                        let _ = wv.show();
                    } else {
                        let _ = wv.hide();
                    }
                }
            }
            WebviewSyncAction::MountOrRemount {
                tool_id,
                webview_label,
                account_id,
                entry_url,
                data_dir,
                visible,
            } => {
                if let Some(existing) = app.get_webview(&webview_label) {
                    let _ = existing.hide();
                    let _ = existing.close();
                }

                if tool_id == google_chat::TOOL_ID {
                    mount_google_chat_webview(
                        app,
                        supervisor,
                        &webview_label,
                        account_id,
                        entry_url,
                        data_dir,
                        visible,
                    )?;
                } else if tool_id == google_messages::TOOL_ID {
                    mount_google_messages_webview(
                        app,
                        supervisor,
                        &webview_label,
                        account_id,
                        entry_url,
                        data_dir,
                        visible,
                    )?;
                } else if tool_id == google_keep::TOOL_ID {
                    mount_google_keep_webview(
                        app,
                        supervisor,
                        &webview_label,
                        account_id,
                        entry_url,
                        data_dir,
                        visible,
                    )?;
                } else if tool_id == google_tasks::TOOL_ID {
                    mount_google_tasks_webview(
                        app,
                        supervisor,
                        &webview_label,
                        account_id,
                        entry_url,
                        data_dir,
                        visible,
                    )?;
                } else if tool_id == google_calendar::TOOL_ID {
                    mount_google_calendar_webview(
                        app,
                        supervisor,
                        &webview_label,
                        account_id,
                        entry_url,
                        data_dir,
                        visible,
                    )?;
                } else if tool_id == nytimes_wordle::TOOL_ID {
                    mount_nytimes_wordle_webview(
                        app,
                        supervisor,
                        &webview_label,
                        account_id,
                        entry_url,
                        data_dir,
                        visible,
                    )?;
                } else if tool_id == nytimes_wordle_archive::TOOL_ID {
                    mount_nytimes_wordle_archive_webview(
                        app,
                        supervisor,
                        &webview_label,
                        account_id,
                        entry_url,
                        data_dir,
                        visible,
                    )?;
                } else if tool_id == nytimes_connections::TOOL_ID {
                    mount_nytimes_connections_webview(
                        app,
                        supervisor,
                        &webview_label,
                        account_id,
                        entry_url,
                        data_dir,
                        visible,
                    )?;
                } else if tool_id == nytimes_connections_archive::TOOL_ID {
                    mount_nytimes_connections_archive_webview(
                        app,
                        supervisor,
                        &webview_label,
                        account_id,
                        entry_url,
                        data_dir,
                        visible,
                    )?;
                }
            }
        }
    }

    sync_layout(app, supervisor);
    Ok(())
}

fn mount_google_chat_webview(
    app: &AppHandle,
    supervisor: &Supervisor,
    webview_label: &str,
    account_id: String,
    entry_url: url::Url,
    data_dir: Option<std::path::PathBuf>,
    visible: bool,
) -> Result<(), String> {
    let main_window = app
        .get_window(MAIN_WINDOW_LABEL)
        .ok_or_else(|| "main Philotes window is unavailable".to_string())?;
    let (width, height) = window_logical_size(app);
    let content_height = (height - TOP_BAR_HEIGHT).max(1.0);

    let popup_platform = Arc::clone(supervisor.platform());
    let page_load_app = app.clone();
    let page_load_account = account_id.clone();

    let mut builder = WebviewBuilder::new(webview_label, WebviewUrl::External(entry_url))
        .user_agent(google_chat::CHROME_DESKTOP_USER_AGENT)
        .enable_clipboard_access()
        .initialization_script(google_chat::GOOGLE_CHAT_OBSERVER_JS)
        .on_new_window(move |url, _features| {
            if let NavigationDisposition::OpenExternal(target) =
                google_chat::classify_navigation(&url, true)
            {
                if let Err(err) = popup_platform.open_external_url(&target) {
                    eprintln!("[Philotes Chat] failed opening popup link {target}: {err}");
                }
            }
            NewWindowResponse::Deny
        })
        .on_page_load(move |_webview, payload| {
            if matches!(payload.event(), PageLoadEvent::Finished) {
                let sup = page_load_app.state::<Supervisor>();
                if let Err(err) = sup.record_tool_page_url(
                    google_chat::TOOL_ID,
                    &page_load_account,
                    payload.url(),
                ) {
                    eprintln!("[Philotes Chat] page-load health update error: {err}");
                }
                emit_state_to_shell(&page_load_app, &sup);
            }
        });

    // On non-Linux targets, fall back to Tauri's cross-platform navigation callback
    // until platform-specific gesture-aware handlers are verified on Windows.
    #[cfg(not(target_os = "linux"))]
    {
        let nav_platform = Arc::clone(supervisor.platform());
        builder = builder.on_navigation(move |url| {
            match google_chat::classify_navigation(url, false) {
                NavigationDisposition::AllowInternal => true,
                NavigationDisposition::OpenExternal(target) => {
                    if let Err(err) = nav_platform.open_external_url(&target) {
                        eprintln!("[Philotes Chat] failed opening external link {target}: {err}");
                    }
                    false
                }
                NavigationDisposition::Block => false,
            }
        });
    }

    if let Some(dir) = data_dir {
        builder = builder.data_directory(dir);
    }

    let webview = main_window
        .add_child(
            builder,
            LogicalPosition::new(0.0, TOP_BAR_HEIGHT),
            LogicalSize::new(width, content_height),
        )
        .map_err(|err| format!("failed to mount Google Chat webview: {err}"))?;

    #[cfg(target_os = "linux")]
    {
        let nav_platform = Arc::clone(supervisor.platform());
        let bridge_app = app.clone();
        let bridge_account = account_id.clone();
        let crash_app = app.clone();
        let crash_account = account_id;
        let crash_label = webview_label.to_string();

        webview
            .with_webview(move |platform_wv| {
                let inner = platform_wv.inner();
                crate::platform::linux::configure_tool_webview(
                    &inner,
                    google_chat::DISABLE_CSS_SCROLL_ANCHORING,
                    google_chat::ENABLE_MEDIA_STREAM,
                    None,
                    Some(google_chat::SCRIPT_MESSAGE_CHANNEL),
                    move |url, is_new_window| {
                        match google_chat::classify_navigation(&url, is_new_window) {
                            NavigationDisposition::AllowInternal => false,
                            NavigationDisposition::OpenExternal(target) => {
                                if let Err(err) = nav_platform.open_external_url(&target) {
                                    eprintln!(
                                        "[Philotes Chat] failed opening external link {target}: {err}"
                                    );
                                }
                                true
                            }
                            NavigationDisposition::Block => true,
                        }
                    },
                    move |raw_json| {
                        let sup = bridge_app.state::<Supervisor>();
                        if let Err(err) =
                            sup.handle_google_chat_bridge_message(&bridge_account, &raw_json)
                        {
                            eprintln!("[Philotes Chat] rejected bridge message: {err}");
                        } else {
                            emit_state_to_shell(&bridge_app, &sup);
                        }
                    },
                    move |reason| {
                        let sup = crash_app.state::<Supervisor>();
                        match sup.record_tool_crash(google_chat::TOOL_ID, &crash_account, reason) {
                            Ok(decision) => {
                                if decision.should_auto_reload {
                                    if let Some(wv) = crash_app.get_webview(&crash_label) {
                                        let _ = wv.reload();
                                    }
                                }
                                emit_state_to_shell(&crash_app, &sup);
                            }
                            Err(err) => {
                                eprintln!("[Philotes Chat] crash recording error: {err}");
                            }
                        }
                    },
                );
            })
            .map_err(|err| format!("failed to configure Linux WebKitGTK Google Chat view: {err}"))?;
    }

    if visible {
        let _ = webview.show();
    } else {
        let _ = webview.hide();
    }

    Ok(())
}

fn mount_google_messages_webview(
    app: &AppHandle,
    supervisor: &Supervisor,
    webview_label: &str,
    account_id: String,
    entry_url: url::Url,
    data_dir: Option<std::path::PathBuf>,
    visible: bool,
) -> Result<(), String> {
    let main_window = app
        .get_window(MAIN_WINDOW_LABEL)
        .ok_or_else(|| "main Philotes window is unavailable".to_string())?;
    let (width, height) = window_logical_size(app);
    let content_height = (height - TOP_BAR_HEIGHT).max(1.0);

    let popup_platform = Arc::clone(supervisor.platform());
    let page_load_app = app.clone();
    let page_load_account = account_id.clone();

    let mut builder = WebviewBuilder::new(webview_label, WebviewUrl::External(entry_url))
        .user_agent(google_messages::CHROME_DESKTOP_USER_AGENT)
        .enable_clipboard_access()
        .initialization_script(google_messages::GOOGLE_MESSAGES_OBSERVER_JS)
        .on_new_window(move |url, _features| {
            if let NavigationDisposition::OpenExternal(target) =
                google_messages::classify_navigation(&url, true)
            {
                if let Err(err) = popup_platform.open_external_url(&target) {
                    eprintln!("[Philotes Messages] failed opening popup link {target}: {err}");
                }
            }
            NewWindowResponse::Deny
        })
        .on_page_load(move |_webview, payload| {
            if matches!(payload.event(), PageLoadEvent::Finished) {
                let sup = page_load_app.state::<Supervisor>();
                if let Err(err) = sup.record_tool_page_url(
                    google_messages::TOOL_ID,
                    &page_load_account,
                    payload.url(),
                ) {
                    eprintln!("[Philotes Messages] page-load health update error: {err}");
                }
                emit_state_to_shell(&page_load_app, &sup);
            }
        });

    #[cfg(not(target_os = "linux"))]
    {
        let nav_platform = Arc::clone(supervisor.platform());
        builder = builder.on_navigation(move |url| {
            match google_messages::classify_navigation(url, false) {
                NavigationDisposition::AllowInternal => true,
                NavigationDisposition::OpenExternal(target) => {
                    if let Err(err) = nav_platform.open_external_url(&target) {
                        eprintln!("[Philotes Messages] failed opening external link {target}: {err}");
                    }
                    false
                }
                NavigationDisposition::Block => false,
            }
        });
    }

    if let Some(dir) = data_dir {
        builder = builder.data_directory(dir);
    }

    let webview = main_window
        .add_child(
            builder,
            LogicalPosition::new(0.0, TOP_BAR_HEIGHT),
            LogicalSize::new(width, content_height),
        )
        .map_err(|err| format!("failed to mount Google Messages webview: {err}"))?;

    #[cfg(target_os = "linux")]
    {
        let nav_platform = Arc::clone(supervisor.platform());
        let bridge_app = app.clone();
        let bridge_account = account_id.clone();
        let crash_app = app.clone();
        let crash_account = account_id;
        let crash_label = webview_label.to_string();

        webview
            .with_webview(move |platform_wv| {
                let inner = platform_wv.inner();
                crate::platform::linux::configure_tool_webview(
                    &inner,
                    google_messages::DISABLE_CSS_SCROLL_ANCHORING,
                    google_messages::ENABLE_MEDIA_STREAM,
                    None,
                    Some(google_messages::SCRIPT_MESSAGE_CHANNEL),
                    move |url, is_new_window| {
                        match google_messages::classify_navigation(&url, is_new_window) {
                            NavigationDisposition::AllowInternal => false,
                            NavigationDisposition::OpenExternal(target) => {
                                if let Err(err) = nav_platform.open_external_url(&target) {
                                    eprintln!(
                                        "[Philotes Messages] failed opening external link {target}: {err}"
                                    );
                                }
                                true
                            }
                            NavigationDisposition::Block => true,
                        }
                    },
                    move |raw_json| {
                        let sup = bridge_app.state::<Supervisor>();
                        if let Err(err) =
                            sup.handle_google_messages_bridge_message(&bridge_account, &raw_json)
                        {
                            eprintln!("[Philotes Messages] rejected bridge message: {err}");
                        } else {
                            emit_state_to_shell(&bridge_app, &sup);
                        }
                    },
                    move |reason| {
                        let sup = crash_app.state::<Supervisor>();
                        match sup.record_tool_crash(google_messages::TOOL_ID, &crash_account, reason)
                        {
                            Ok(decision) => {
                                if decision.should_auto_reload {
                                    if let Some(wv) = crash_app.get_webview(&crash_label) {
                                        let _ = wv.reload();
                                    }
                                }
                                emit_state_to_shell(&crash_app, &sup);
                            }
                            Err(err) => {
                                eprintln!("[Philotes Messages] crash recording error: {err}");
                            }
                        }
                    },
                );
            })
            .map_err(|err| {
                format!("failed to configure Linux WebKitGTK Google Messages view: {err}")
            })?;
    }

    if visible {
        let _ = webview.show();
    } else {
        let _ = webview.hide();
    }

    Ok(())
}

fn mount_google_keep_webview(
    app: &AppHandle,
    supervisor: &Supervisor,
    webview_label: &str,
    account_id: String,
    entry_url: url::Url,
    data_dir: Option<std::path::PathBuf>,
    visible: bool,
) -> Result<(), String> {
    let main_window = app
        .get_window(MAIN_WINDOW_LABEL)
        .ok_or_else(|| "main Philotes window is unavailable".to_string())?;
    let (width, height) = window_logical_size(app);
    let content_height = (height - TOP_BAR_HEIGHT).max(1.0);

    let popup_platform = Arc::clone(supervisor.platform());
    let page_load_app = app.clone();
    let page_load_account = account_id.clone();

    let mut builder = WebviewBuilder::new(webview_label, WebviewUrl::External(entry_url))
        .user_agent(google_keep::CHROME_DESKTOP_USER_AGENT)
        .enable_clipboard_access()
        .on_new_window(move |url, _features| {
            if let NavigationDisposition::OpenExternal(target) =
                google_keep::classify_navigation(&url, true)
            {
                if let Err(err) = popup_platform.open_external_url(&target) {
                    eprintln!("[Philotes Keep] failed opening popup link {target}: {err}");
                }
            }
            NewWindowResponse::Deny
        })
        .on_page_load(move |_webview, payload| {
            if matches!(payload.event(), PageLoadEvent::Finished) {
                let sup = page_load_app.state::<Supervisor>();
                if let Err(err) = sup.record_tool_page_url(
                    google_keep::TOOL_ID,
                    &page_load_account,
                    payload.url(),
                ) {
                    eprintln!("[Philotes Keep] page-load health update error: {err}");
                }
                emit_state_to_shell(&page_load_app, &sup);
            }
        });

    #[cfg(not(target_os = "linux"))]
    {
        let nav_platform = Arc::clone(supervisor.platform());
        builder = builder.on_navigation(move |url| {
            match google_keep::classify_navigation(url, false) {
                NavigationDisposition::AllowInternal => true,
                NavigationDisposition::OpenExternal(target) => {
                    if let Err(err) = nav_platform.open_external_url(&target) {
                        eprintln!("[Philotes Keep] failed opening external link {target}: {err}");
                    }
                    false
                }
                NavigationDisposition::Block => false,
            }
        });
    }

    if let Some(dir) = data_dir {
        builder = builder.data_directory(dir);
    }

    let webview = main_window
        .add_child(
            builder,
            LogicalPosition::new(0.0, TOP_BAR_HEIGHT),
            LogicalSize::new(width, content_height),
        )
        .map_err(|err| format!("failed to mount Google Keep webview: {err}"))?;

    #[cfg(target_os = "linux")]
    {
        let nav_platform = Arc::clone(supervisor.platform());
        let crash_app = app.clone();
        let crash_account = account_id;
        let crash_label = webview_label.to_string();

        webview
            .with_webview(move |platform_wv| {
                let inner = platform_wv.inner();
                crate::platform::linux::configure_tool_webview(
                    &inner,
                    google_keep::DISABLE_CSS_SCROLL_ANCHORING,
                    google_keep::ENABLE_MEDIA_STREAM,
                    None,
                    None,
                    move |url, is_new_window| {
                        match google_keep::classify_navigation(&url, is_new_window) {
                            NavigationDisposition::AllowInternal => false,
                            NavigationDisposition::OpenExternal(target) => {
                                if let Err(err) = nav_platform.open_external_url(&target) {
                                    eprintln!(
                                        "[Philotes Keep] failed opening external link {target}: {err}"
                                    );
                                }
                                true
                            }
                            NavigationDisposition::Block => true,
                        }
                    },
                    |_| {},
                    move |reason| {
                        let sup = crash_app.state::<Supervisor>();
                        match sup.record_tool_crash(google_keep::TOOL_ID, &crash_account, reason) {
                            Ok(decision) => {
                                if decision.should_auto_reload {
                                    if let Some(wv) = crash_app.get_webview(&crash_label) {
                                        let _ = wv.reload();
                                    }
                                }
                                emit_state_to_shell(&crash_app, &sup);
                            }
                            Err(err) => {
                                eprintln!("[Philotes Keep] crash recording error: {err}");
                            }
                        }
                    },
                );
            })
            .map_err(|err| format!("failed to configure Linux WebKitGTK Google Keep view: {err}"))?;
    }

    if visible {
        let _ = webview.show();
    } else {
        let _ = webview.hide();
    }

    Ok(())
}

fn mount_google_tasks_webview(
    app: &AppHandle,
    supervisor: &Supervisor,
    webview_label: &str,
    account_id: String,
    entry_url: url::Url,
    data_dir: Option<std::path::PathBuf>,
    visible: bool,
) -> Result<(), String> {
    let main_window = app
        .get_window(MAIN_WINDOW_LABEL)
        .ok_or_else(|| "main Philotes window is unavailable".to_string())?;
    let (width, height) = window_logical_size(app);
    let content_height = (height - TOP_BAR_HEIGHT).max(1.0);

    let popup_platform = Arc::clone(supervisor.platform());
    let page_load_app = app.clone();
    let page_load_account = account_id.clone();

    let mut builder = WebviewBuilder::new(webview_label, WebviewUrl::External(entry_url))
        .user_agent(google_tasks::CHROME_DESKTOP_USER_AGENT)
        .enable_clipboard_access()
        .on_new_window(move |url, _features| {
            if let NavigationDisposition::OpenExternal(target) =
                google_tasks::classify_navigation(&url, true)
            {
                if let Err(err) = popup_platform.open_external_url(&target) {
                    eprintln!("[Philotes Tasks] failed opening popup link {target}: {err}");
                }
            }
            NewWindowResponse::Deny
        })
        .on_page_load(move |_webview, payload| {
            if matches!(payload.event(), PageLoadEvent::Finished) {
                let sup = page_load_app.state::<Supervisor>();
                if let Err(err) = sup.record_tool_page_url(
                    google_tasks::TOOL_ID,
                    &page_load_account,
                    payload.url(),
                ) {
                    eprintln!("[Philotes Tasks] page-load health update error: {err}");
                }
                emit_state_to_shell(&page_load_app, &sup);
            }
        });

    #[cfg(not(target_os = "linux"))]
    {
        let nav_platform = Arc::clone(supervisor.platform());
        builder = builder.on_navigation(move |url| {
            match google_tasks::classify_navigation(url, false) {
                NavigationDisposition::AllowInternal => true,
                NavigationDisposition::OpenExternal(target) => {
                    if let Err(err) = nav_platform.open_external_url(&target) {
                        eprintln!("[Philotes Tasks] failed opening external link {target}: {err}");
                    }
                    false
                }
                NavigationDisposition::Block => false,
            }
        });
    }

    if let Some(dir) = data_dir {
        builder = builder.data_directory(dir);
    }

    let webview = main_window
        .add_child(
            builder,
            LogicalPosition::new(0.0, TOP_BAR_HEIGHT),
            LogicalSize::new(width, content_height),
        )
        .map_err(|err| format!("failed to mount Google Tasks webview: {err}"))?;

    #[cfg(target_os = "linux")]
    {
        let nav_platform = Arc::clone(supervisor.platform());
        let crash_app = app.clone();
        let crash_account = account_id;
        let crash_label = webview_label.to_string();

        webview
            .with_webview(move |platform_wv| {
                let inner = platform_wv.inner();
                crate::platform::linux::configure_tool_webview(
                    &inner,
                    google_tasks::DISABLE_CSS_SCROLL_ANCHORING,
                    google_tasks::ENABLE_MEDIA_STREAM,
                    None,
                    None,
                    move |url, is_new_window| {
                        match google_tasks::classify_navigation(&url, is_new_window) {
                            NavigationDisposition::AllowInternal => false,
                            NavigationDisposition::OpenExternal(target) => {
                                if let Err(err) = nav_platform.open_external_url(&target) {
                                    eprintln!(
                                        "[Philotes Tasks] failed opening external link {target}: {err}"
                                    );
                                }
                                true
                            }
                            NavigationDisposition::Block => true,
                        }
                    },
                    |_| {},
                    move |reason| {
                        let sup = crash_app.state::<Supervisor>();
                        match sup.record_tool_crash(google_tasks::TOOL_ID, &crash_account, reason)
                        {
                            Ok(decision) => {
                                if decision.should_auto_reload {
                                    if let Some(wv) = crash_app.get_webview(&crash_label) {
                                        let _ = wv.reload();
                                    }
                                }
                                emit_state_to_shell(&crash_app, &sup);
                            }
                            Err(err) => {
                                eprintln!("[Philotes Tasks] crash recording error: {err}");
                            }
                        }
                    },
                );
            })
            .map_err(|err| {
                format!("failed to configure Linux WebKitGTK Google Tasks view: {err}")
            })?;
    }

    if visible {
        let _ = webview.show();
    } else {
        let _ = webview.hide();
    }

    Ok(())
}

fn mount_google_calendar_webview(
    app: &AppHandle,
    supervisor: &Supervisor,
    webview_label: &str,
    account_id: String,
    entry_url: url::Url,
    data_dir: Option<std::path::PathBuf>,
    visible: bool,
) -> Result<(), String> {
    let main_window = app
        .get_window(MAIN_WINDOW_LABEL)
        .ok_or_else(|| "main Philotes window is unavailable".to_string())?;
    let (width, height) = window_logical_size(app);
    let content_height = (height - TOP_BAR_HEIGHT).max(1.0);

    let popup_platform = Arc::clone(supervisor.platform());
    let page_load_app = app.clone();
    let page_load_account = account_id.clone();

    let mut builder = WebviewBuilder::new(webview_label, WebviewUrl::External(entry_url))
        .user_agent(google_calendar::CHROME_DESKTOP_USER_AGENT)
        .enable_clipboard_access()
        .on_new_window(move |url, _features| {
            if let NavigationDisposition::OpenExternal(target) =
                google_calendar::classify_navigation(&url, true)
            {
                if let Err(err) = popup_platform.open_external_url(&target) {
                    eprintln!("[Philotes Calendar] failed opening popup link {target}: {err}");
                }
            }
            NewWindowResponse::Deny
        })
        .on_page_load(move |_webview, payload| {
            if matches!(payload.event(), PageLoadEvent::Finished) {
                let sup = page_load_app.state::<Supervisor>();
                if let Err(err) = sup.record_tool_page_url(
                    google_calendar::TOOL_ID,
                    &page_load_account,
                    payload.url(),
                ) {
                    eprintln!("[Philotes Calendar] page-load health update error: {err}");
                }
                emit_state_to_shell(&page_load_app, &sup);
            }
        });

    #[cfg(not(target_os = "linux"))]
    {
        let nav_platform = Arc::clone(supervisor.platform());
        builder = builder.on_navigation(move |url| {
            match google_calendar::classify_navigation(url, false) {
                NavigationDisposition::AllowInternal => true,
                NavigationDisposition::OpenExternal(target) => {
                    if let Err(err) = nav_platform.open_external_url(&target) {
                        eprintln!(
                            "[Philotes Calendar] failed opening external link {target}: {err}"
                        );
                    }
                    false
                }
                NavigationDisposition::Block => false,
            }
        });
    }

    if let Some(dir) = data_dir {
        builder = builder.data_directory(dir);
    }

    let webview = main_window
        .add_child(
            builder,
            LogicalPosition::new(0.0, TOP_BAR_HEIGHT),
            LogicalSize::new(width, content_height),
        )
        .map_err(|err| format!("failed to mount Google Calendar webview: {err}"))?;

    #[cfg(target_os = "linux")]
    {
        let nav_platform = Arc::clone(supervisor.platform());
        let crash_app = app.clone();
        let crash_account = account_id;
        let crash_label = webview_label.to_string();

        webview
            .with_webview(move |platform_wv| {
                let inner = platform_wv.inner();
                crate::platform::linux::configure_tool_webview(
                    &inner,
                    google_calendar::DISABLE_CSS_SCROLL_ANCHORING,
                    google_calendar::ENABLE_MEDIA_STREAM,
                    None,
                    None,
                    move |url, is_new_window| {
                        match google_calendar::classify_navigation(&url, is_new_window) {
                            NavigationDisposition::AllowInternal => false,
                            NavigationDisposition::OpenExternal(target) => {
                                if let Err(err) = nav_platform.open_external_url(&target) {
                                    eprintln!(
                                        "[Philotes Calendar] failed opening external link {target}: {err}"
                                    );
                                }
                                true
                            }
                            NavigationDisposition::Block => true,
                        }
                    },
                    |_| {},
                    move |reason| {
                        let sup = crash_app.state::<Supervisor>();
                        match sup.record_tool_crash(
                            google_calendar::TOOL_ID,
                            &crash_account,
                            reason,
                        ) {
                            Ok(decision) => {
                                if decision.should_auto_reload {
                                    if let Some(wv) = crash_app.get_webview(&crash_label) {
                                        let _ = wv.reload();
                                    }
                                }
                                emit_state_to_shell(&crash_app, &sup);
                            }
                            Err(err) => {
                                eprintln!("[Philotes Calendar] crash recording error: {err}");
                            }
                        }
                    },
                );
            })
            .map_err(|err| {
                format!("failed to configure Linux WebKitGTK Google Calendar view: {err}")
            })?;
    }

    if visible {
        let _ = webview.show();
    } else {
        let _ = webview.hide();
    }

    Ok(())
}

fn mount_nytimes_wordle_webview(
    app: &AppHandle,
    supervisor: &Supervisor,
    webview_label: &str,
    account_id: String,
    entry_url: url::Url,
    data_dir: Option<std::path::PathBuf>,
    visible: bool,
) -> Result<(), String> {
    let main_window = app
        .get_window(MAIN_WINDOW_LABEL)
        .ok_or_else(|| "main Philotes window is unavailable".to_string())?;
    let (width, height) = window_logical_size(app);
    let content_height = (height - TOP_BAR_HEIGHT).max(1.0);

    let popup_platform = Arc::clone(supervisor.platform());
    let page_load_app = app.clone();
    let page_load_account = account_id.clone();

    // Intentionally omit a fake Chrome User-Agent override on NYTimes webviews so the
    // underlying WebKitGTK / WebView2 engine sends an honest UA matching its TLS and
    // navigator.vendor fingerprint (prevents DataDome 0.99 bot-score hard blocks).
    let mut builder = WebviewBuilder::new(webview_label, WebviewUrl::External(entry_url))
        .enable_clipboard_access()
        .initialization_script(nytimes_wordle::WORDLE_OBSERVER_JS)
        .on_new_window(move |url, _features| {
            if let NavigationDisposition::OpenExternal(target) =
                nytimes_wordle::classify_navigation(&url, true)
            {
                if let Err(err) = popup_platform.open_external_url(&target) {
                    eprintln!("[Philotes Wordle] failed opening popup link {target}: {err}");
                }
            }
            NewWindowResponse::Deny
        })
        .on_page_load(move |_webview, payload| {
            if matches!(payload.event(), PageLoadEvent::Finished) {
                let sup = page_load_app.state::<Supervisor>();
                if let Err(err) = sup.record_tool_page_url(
                    nytimes_wordle::TOOL_ID,
                    &page_load_account,
                    payload.url(),
                ) {
                    eprintln!("[Philotes Wordle] page-load health update error: {err}");
                }
                emit_state_to_shell(&page_load_app, &sup);
            }
        });

    #[cfg(not(target_os = "linux"))]
    {
        let nav_platform = Arc::clone(supervisor.platform());
        builder = builder.on_navigation(move |url| {
            match nytimes_wordle::classify_navigation(url, false) {
                NavigationDisposition::AllowInternal => true,
                NavigationDisposition::OpenExternal(target) => {
                    if let Err(err) = nav_platform.open_external_url(&target) {
                        eprintln!("[Philotes Wordle] failed opening external link {target}: {err}");
                    }
                    false
                }
                NavigationDisposition::Block => false,
            }
        });
    }

    if let Some(dir) = data_dir {
        builder = builder.data_directory(dir);
    }

    let webview = main_window
        .add_child(
            builder,
            LogicalPosition::new(0.0, TOP_BAR_HEIGHT),
            LogicalSize::new(width, content_height),
        )
        .map_err(|err| format!("failed to mount NYTimes Wordle webview: {err}"))?;

    #[cfg(target_os = "linux")]
    {
        let nav_platform = Arc::clone(supervisor.platform());
        let bridge_app = app.clone();
        let bridge_account = account_id.clone();
        let crash_app = app.clone();
        let crash_account = account_id;
        let crash_label = webview_label.to_string();

        webview
            .with_webview(move |platform_wv| {
                let inner = platform_wv.inner();
                crate::platform::linux::configure_tool_webview(
                    &inner,
                    nytimes_wordle::DISABLE_CSS_SCROLL_ANCHORING,
                    nytimes_wordle::ENABLE_MEDIA_STREAM,
                    Some((
                        nytimes_wordle::AD_BLOCK_CSS,
                        nytimes_wordle::AD_BLOCK_ALLOW_LIST,
                    )),
                    Some(nytimes_wordle::SCRIPT_MESSAGE_CHANNEL),
                    move |url, is_new_window| {
                        match nytimes_wordle::classify_navigation(&url, is_new_window) {
                            NavigationDisposition::AllowInternal => false,
                            NavigationDisposition::OpenExternal(target) => {
                                if let Err(err) = nav_platform.open_external_url(&target) {
                                    eprintln!(
                                        "[Philotes Wordle] failed opening external link {target}: {err}"
                                    );
                                }
                                true
                            }
                            NavigationDisposition::Block => true,
                        }
                    },
                    move |raw_json| {
                        let sup = bridge_app.state::<Supervisor>();
                        if let Err(err) =
                            sup.handle_nytimes_wordle_bridge_message(&bridge_account, &raw_json)
                        {
                            eprintln!("[Philotes Wordle] rejected bridge message: {err}");
                        } else {
                            emit_state_to_shell(&bridge_app, &sup);
                        }
                    },
                    move |reason| {
                        let sup = crash_app.state::<Supervisor>();
                        match sup.record_tool_crash(nytimes_wordle::TOOL_ID, &crash_account, reason)
                        {
                            Ok(decision) => {
                                if decision.should_auto_reload {
                                    if let Some(wv) = crash_app.get_webview(&crash_label) {
                                        let _ = wv.reload();
                                    }
                                }
                                emit_state_to_shell(&crash_app, &sup);
                            }
                            Err(err) => {
                                eprintln!("[Philotes Wordle] crash recording error: {err}");
                            }
                        }
                    },
                );
            })
            .map_err(|err| {
                format!("failed to configure Linux WebKitGTK NYTimes Wordle view: {err}")
            })?;
    }

    if visible {
        let _ = webview.show();
    } else {
        let _ = webview.hide();
    }

    Ok(())
}

fn mount_nytimes_wordle_archive_webview(
    app: &AppHandle,
    supervisor: &Supervisor,
    webview_label: &str,
    account_id: String,
    entry_url: url::Url,
    data_dir: Option<std::path::PathBuf>,
    visible: bool,
) -> Result<(), String> {
    let main_window = app
        .get_window(MAIN_WINDOW_LABEL)
        .ok_or_else(|| "main Philotes window is unavailable".to_string())?;
    let (width, height) = window_logical_size(app);
    let content_height = (height - TOP_BAR_HEIGHT).max(1.0);

    let popup_platform = Arc::clone(supervisor.platform());
    let page_load_app = app.clone();
    let page_load_account = account_id.clone();

    let mut builder = WebviewBuilder::new(webview_label, WebviewUrl::External(entry_url))
        .enable_clipboard_access()
        .on_new_window(move |url, _features| {
            if let NavigationDisposition::OpenExternal(target) =
                nytimes_wordle_archive::classify_navigation(&url, true)
            {
                if let Err(err) = popup_platform.open_external_url(&target) {
                    eprintln!(
                        "[Philotes Wordle Archive] failed opening popup link {target}: {err}"
                    );
                }
            }
            NewWindowResponse::Deny
        })
        .on_page_load(move |_webview, payload| {
            if matches!(payload.event(), PageLoadEvent::Finished) {
                let sup = page_load_app.state::<Supervisor>();
                if let Err(err) = sup.record_tool_page_url(
                    nytimes_wordle_archive::TOOL_ID,
                    &page_load_account,
                    payload.url(),
                ) {
                    eprintln!("[Philotes Wordle Archive] page-load health update error: {err}");
                }
                emit_state_to_shell(&page_load_app, &sup);
            }
        });

    #[cfg(not(target_os = "linux"))]
    {
        let nav_platform = Arc::clone(supervisor.platform());
        builder = builder.on_navigation(move |url| {
            match nytimes_wordle_archive::classify_navigation(url, false) {
                NavigationDisposition::AllowInternal => true,
                NavigationDisposition::OpenExternal(target) => {
                    if let Err(err) = nav_platform.open_external_url(&target) {
                        eprintln!(
                            "[Philotes Wordle Archive] failed opening external link {target}: {err}"
                        );
                    }
                    false
                }
                NavigationDisposition::Block => false,
            }
        });
    }

    if let Some(dir) = data_dir {
        builder = builder.data_directory(dir);
    }

    let webview = main_window
        .add_child(
            builder,
            LogicalPosition::new(0.0, TOP_BAR_HEIGHT),
            LogicalSize::new(width, content_height),
        )
        .map_err(|err| format!("failed to mount NYTimes Wordle Archive webview: {err}"))?;

    #[cfg(target_os = "linux")]
    {
        let nav_platform = Arc::clone(supervisor.platform());
        let crash_app = app.clone();
        let crash_account = account_id;
        let crash_label = webview_label.to_string();

        webview
            .with_webview(move |platform_wv| {
                let inner = platform_wv.inner();
                crate::platform::linux::configure_tool_webview(
                    &inner,
                    nytimes_wordle_archive::DISABLE_CSS_SCROLL_ANCHORING,
                    nytimes_wordle_archive::ENABLE_MEDIA_STREAM,
                    Some((
                        nytimes_wordle_archive::AD_BLOCK_CSS,
                        nytimes_wordle_archive::AD_BLOCK_ALLOW_LIST,
                    )),
                    None,
                    move |url, is_new_window| {
                        match nytimes_wordle_archive::classify_navigation(&url, is_new_window) {
                            NavigationDisposition::AllowInternal => false,
                            NavigationDisposition::OpenExternal(target) => {
                                if let Err(err) = nav_platform.open_external_url(&target) {
                                    eprintln!(
                                        "[Philotes Wordle Archive] failed opening external link {target}: {err}"
                                    );
                                }
                                true
                            }
                            NavigationDisposition::Block => true,
                        }
                    },
                    |_| {},
                    move |reason| {
                        let sup = crash_app.state::<Supervisor>();
                        match sup.record_tool_crash(
                            nytimes_wordle_archive::TOOL_ID,
                            &crash_account,
                            reason,
                        ) {
                            Ok(decision) => {
                                if decision.should_auto_reload {
                                    if let Some(wv) = crash_app.get_webview(&crash_label) {
                                        let _ = wv.reload();
                                    }
                                }
                                emit_state_to_shell(&crash_app, &sup);
                            }
                            Err(err) => {
                                eprintln!(
                                    "[Philotes Wordle Archive] crash recording error: {err}"
                                );
                            }
                        }
                    },
                );
            })
            .map_err(|err| {
                format!("failed to configure Linux WebKitGTK NYTimes Wordle Archive view: {err}")
            })?;
    }

    if visible {
        let _ = webview.show();
    } else {
        let _ = webview.hide();
    }

    Ok(())
}

fn mount_nytimes_connections_webview(
    app: &AppHandle,
    supervisor: &Supervisor,
    webview_label: &str,
    account_id: String,
    entry_url: url::Url,
    data_dir: Option<std::path::PathBuf>,
    visible: bool,
) -> Result<(), String> {
    let main_window = app
        .get_window(MAIN_WINDOW_LABEL)
        .ok_or_else(|| "main Philotes window is unavailable".to_string())?;
    let (width, height) = window_logical_size(app);
    let content_height = (height - TOP_BAR_HEIGHT).max(1.0);

    let popup_platform = Arc::clone(supervisor.platform());
    let page_load_app = app.clone();
    let page_load_account = account_id.clone();

    let mut builder = WebviewBuilder::new(webview_label, WebviewUrl::External(entry_url))
        .enable_clipboard_access()
        .on_new_window(move |url, _features| {
            if let NavigationDisposition::OpenExternal(target) =
                nytimes_connections::classify_navigation(&url, true)
            {
                if let Err(err) = popup_platform.open_external_url(&target) {
                    eprintln!("[Philotes Connections] failed opening popup link {target}: {err}");
                }
            }
            NewWindowResponse::Deny
        })
        .on_page_load(move |_webview, payload| {
            if matches!(payload.event(), PageLoadEvent::Finished) {
                let sup = page_load_app.state::<Supervisor>();
                if let Err(err) = sup.record_tool_page_url(
                    nytimes_connections::TOOL_ID,
                    &page_load_account,
                    payload.url(),
                ) {
                    eprintln!("[Philotes Connections] page-load health update error: {err}");
                }
                emit_state_to_shell(&page_load_app, &sup);
            }
        });

    #[cfg(not(target_os = "linux"))]
    {
        let nav_platform = Arc::clone(supervisor.platform());
        builder = builder.on_navigation(move |url| {
            match nytimes_connections::classify_navigation(url, false) {
                NavigationDisposition::AllowInternal => true,
                NavigationDisposition::OpenExternal(target) => {
                    if let Err(err) = nav_platform.open_external_url(&target) {
                        eprintln!(
                            "[Philotes Connections] failed opening external link {target}: {err}"
                        );
                    }
                    false
                }
                NavigationDisposition::Block => false,
            }
        });
    }

    if let Some(dir) = data_dir {
        builder = builder.data_directory(dir);
    }

    let webview = main_window
        .add_child(
            builder,
            LogicalPosition::new(0.0, TOP_BAR_HEIGHT),
            LogicalSize::new(width, content_height),
        )
        .map_err(|err| format!("failed to mount NYTimes Connections webview: {err}"))?;

    #[cfg(target_os = "linux")]
    {
        let nav_platform = Arc::clone(supervisor.platform());
        let crash_app = app.clone();
        let crash_account = account_id;
        let crash_label = webview_label.to_string();

        webview
            .with_webview(move |platform_wv| {
                let inner = platform_wv.inner();
                crate::platform::linux::configure_tool_webview(
                    &inner,
                    nytimes_connections::DISABLE_CSS_SCROLL_ANCHORING,
                    nytimes_connections::ENABLE_MEDIA_STREAM,
                    Some((
                        nytimes_connections::AD_BLOCK_CSS,
                        nytimes_connections::AD_BLOCK_ALLOW_LIST,
                    )),
                    None,
                    move |url, is_new_window| {
                        match nytimes_connections::classify_navigation(&url, is_new_window) {
                            NavigationDisposition::AllowInternal => false,
                            NavigationDisposition::OpenExternal(target) => {
                                if let Err(err) = nav_platform.open_external_url(&target) {
                                    eprintln!(
                                        "[Philotes Connections] failed opening external link {target}: {err}"
                                    );
                                }
                                true
                            }
                            NavigationDisposition::Block => true,
                        }
                    },
                    |_| {},
                    move |reason| {
                        let sup = crash_app.state::<Supervisor>();
                        match sup.record_tool_crash(
                            nytimes_connections::TOOL_ID,
                            &crash_account,
                            reason,
                        ) {
                            Ok(decision) => {
                                if decision.should_auto_reload {
                                    if let Some(wv) = crash_app.get_webview(&crash_label) {
                                        let _ = wv.reload();
                                    }
                                }
                                emit_state_to_shell(&crash_app, &sup);
                            }
                            Err(err) => {
                                eprintln!("[Philotes Connections] crash recording error: {err}");
                            }
                        }
                    },
                );
            })
            .map_err(|err| {
                format!("failed to configure Linux WebKitGTK NYTimes Connections view: {err}")
            })?;
    }

    if visible {
        let _ = webview.show();
    } else {
        let _ = webview.hide();
    }

    Ok(())
}

fn mount_nytimes_connections_archive_webview(
    app: &AppHandle,
    supervisor: &Supervisor,
    webview_label: &str,
    account_id: String,
    entry_url: url::Url,
    data_dir: Option<std::path::PathBuf>,
    visible: bool,
) -> Result<(), String> {
    let main_window = app
        .get_window(MAIN_WINDOW_LABEL)
        .ok_or_else(|| "main Philotes window is unavailable".to_string())?;
    let (width, height) = window_logical_size(app);
    let content_height = (height - TOP_BAR_HEIGHT).max(1.0);

    let popup_platform = Arc::clone(supervisor.platform());
    let page_load_app = app.clone();
    let page_load_account = account_id.clone();

    let mut builder = WebviewBuilder::new(webview_label, WebviewUrl::External(entry_url))
        .enable_clipboard_access()
        .on_new_window(move |url, _features| {
            if let NavigationDisposition::OpenExternal(target) =
                nytimes_connections_archive::classify_navigation(&url, true)
            {
                if let Err(err) = popup_platform.open_external_url(&target) {
                    eprintln!(
                        "[Philotes Connections Archive] failed opening popup link {target}: {err}"
                    );
                }
            }
            NewWindowResponse::Deny
        })
        .on_page_load(move |_webview, payload| {
            if matches!(payload.event(), PageLoadEvent::Finished) {
                let sup = page_load_app.state::<Supervisor>();
                if let Err(err) = sup.record_tool_page_url(
                    nytimes_connections_archive::TOOL_ID,
                    &page_load_account,
                    payload.url(),
                ) {
                    eprintln!(
                        "[Philotes Connections Archive] page-load health update error: {err}"
                    );
                }
                emit_state_to_shell(&page_load_app, &sup);
            }
        });

    #[cfg(not(target_os = "linux"))]
    {
        let nav_platform = Arc::clone(supervisor.platform());
        builder = builder.on_navigation(move |url| {
            match nytimes_connections_archive::classify_navigation(url, false) {
                NavigationDisposition::AllowInternal => true,
                NavigationDisposition::OpenExternal(target) => {
                    if let Err(err) = nav_platform.open_external_url(&target) {
                        eprintln!(
                            "[Philotes Connections Archive] failed opening external link {target}: {err}"
                        );
                    }
                    false
                }
                NavigationDisposition::Block => false,
            }
        });
    }

    if let Some(dir) = data_dir {
        builder = builder.data_directory(dir);
    }

    let webview = main_window
        .add_child(
            builder,
            LogicalPosition::new(0.0, TOP_BAR_HEIGHT),
            LogicalSize::new(width, content_height),
        )
        .map_err(|err| format!("failed to mount NYTimes Connections Archive webview: {err}"))?;

    #[cfg(target_os = "linux")]
    {
        let nav_platform = Arc::clone(supervisor.platform());
        let crash_app = app.clone();
        let crash_account = account_id;
        let crash_label = webview_label.to_string();

        webview
            .with_webview(move |platform_wv| {
                let inner = platform_wv.inner();
                crate::platform::linux::configure_tool_webview(
                    &inner,
                    nytimes_connections_archive::DISABLE_CSS_SCROLL_ANCHORING,
                    nytimes_connections_archive::ENABLE_MEDIA_STREAM,
                    Some((
                        nytimes_connections_archive::AD_BLOCK_CSS,
                        nytimes_connections_archive::AD_BLOCK_ALLOW_LIST,
                    )),
                    None,
                    move |url, is_new_window| {
                        match nytimes_connections_archive::classify_navigation(&url, is_new_window)
                        {
                            NavigationDisposition::AllowInternal => false,
                            NavigationDisposition::OpenExternal(target) => {
                                if let Err(err) = nav_platform.open_external_url(&target) {
                                    eprintln!(
                                        "[Philotes Connections Archive] failed opening external link {target}: {err}"
                                    );
                                }
                                true
                            }
                            NavigationDisposition::Block => true,
                        }
                    },
                    |_| {},
                    move |reason| {
                        let sup = crash_app.state::<Supervisor>();
                        match sup.record_tool_crash(
                            nytimes_connections_archive::TOOL_ID,
                            &crash_account,
                            reason,
                        ) {
                            Ok(decision) => {
                                if decision.should_auto_reload {
                                    if let Some(wv) = crash_app.get_webview(&crash_label) {
                                        let _ = wv.reload();
                                    }
                                }
                                emit_state_to_shell(&crash_app, &sup);
                            }
                            Err(err) => {
                                eprintln!(
                                    "[Philotes Connections Archive] crash recording error: {err}"
                                );
                            }
                        }
                    },
                );
            })
            .map_err(|err| {
                format!(
                    "failed to configure Linux WebKitGTK NYTimes Connections Archive view: {err}"
                )
            })?;
    }

    if visible {
        let _ = webview.show();
    } else {
        let _ = webview.hide();
    }

    Ok(())
}

// ============================================================================
// Tauri IPC Commands (scoped strictly to the local `"shell"` webview via ACL)
// ============================================================================

#[tauri::command]
pub fn bootstrap_state(supervisor: tauri::State<'_, Supervisor>) -> SupervisorSnapshot {
    supervisor.snapshot()
}

#[tauri::command]
pub fn select_tool(
    app: AppHandle,
    supervisor: tauri::State<'_, Supervisor>,
    tool_id: String,
) -> Result<SupervisorSnapshot, String> {
    let actions = supervisor.select_tool(&tool_id)?;
    apply_webview_actions(&app, &supervisor, actions)?;
    Ok(supervisor.snapshot())
}

#[tauri::command]
pub fn open_settings(
    app: AppHandle,
    supervisor: tauri::State<'_, Supervisor>,
) -> Result<SupervisorSnapshot, String> {
    let actions = supervisor.open_settings()?;
    apply_webview_actions(&app, &supervisor, actions)?;
    Ok(supervisor.snapshot())
}

#[tauri::command]
pub fn refresh_tool(
    app: AppHandle,
    supervisor: tauri::State<'_, Supervisor>,
    tool_id: String,
) -> Result<SupervisorSnapshot, String> {
    if let Some((webview_label, entry_url)) = supervisor.refresh_url_for_tool(&tool_id)? {
        if let Some(wv) = app.get_webview(&webview_label) {
            wv.navigate(entry_url)
                .map_err(|err| format!("failed to refresh tool '{tool_id}': {err}"))?;
        }
    }
    Ok(supervisor.snapshot())
}

#[tauri::command]
pub fn set_tool_enabled(
    app: AppHandle,
    supervisor: tauri::State<'_, Supervisor>,
    tool_id: String,
    enabled: bool,
) -> Result<SupervisorSnapshot, String> {
    let actions = supervisor.set_tool_enabled(&tool_id, enabled)?;
    apply_webview_actions(&app, &supervisor, actions)?;
    let _ = supervisor.notification_worker().flush();
    Ok(supervisor.snapshot())
}

#[tauri::command]
pub fn set_tab_order(
    supervisor: tauri::State<'_, Supervisor>,
    order: Vec<String>,
) -> Result<SupervisorSnapshot, String> {
    supervisor.set_tab_order(order)?;
    Ok(supervisor.snapshot())
}

#[tauri::command]
pub fn reset_tab_order(
    supervisor: tauri::State<'_, Supervisor>,
) -> Result<SupervisorSnapshot, String> {
    supervisor.reset_tab_order()?;
    Ok(supervisor.snapshot())
}

#[tauri::command]
pub fn set_theme_preference(
    supervisor: tauri::State<'_, Supervisor>,
    preference: ThemePreference,
) -> Result<SupervisorSnapshot, String> {
    let effective = supervisor.set_theme_preference(preference)?;
    #[cfg(target_os = "linux")]
    crate::platform::linux::LinuxPlatformAdapter::new().apply_gtk_theme(effective);
    #[cfg(not(target_os = "linux"))]
    let _ = effective;
    Ok(supervisor.snapshot())
}

#[tauri::command]
pub fn set_do_not_disturb(
    supervisor: tauri::State<'_, Supervisor>,
    enabled: bool,
) -> Result<SupervisorSnapshot, String> {
    supervisor.set_do_not_disturb(enabled)?;
    let _ = supervisor.notification_worker().flush();
    Ok(supervisor.snapshot())
}

#[tauri::command]
pub fn add_account(
    app: AppHandle,
    supervisor: tauri::State<'_, Supervisor>,
    provider: ProviderId,
    display_name: String,
    username: String,
) -> Result<SupervisorSnapshot, String> {
    let (_record, actions) = supervisor.add_account(NewSessionAccount {
        provider,
        display_name,
        username,
        profile_id: None,
    })?;
    apply_webview_actions(&app, &supervisor, actions)?;
    let _ = supervisor.notification_worker().flush();
    Ok(supervisor.snapshot())
}

#[tauri::command]
pub fn activate_account(
    app: AppHandle,
    supervisor: tauri::State<'_, Supervisor>,
    account_id: String,
) -> Result<SupervisorSnapshot, String> {
    let (_outcome, actions) = supervisor.activate_account(&account_id)?;
    apply_webview_actions(&app, &supervisor, actions)?;
    let _ = supervisor.notification_worker().flush();
    Ok(supervisor.snapshot())
}

#[tauri::command]
pub fn set_default_account(
    supervisor: tauri::State<'_, Supervisor>,
    account_id: String,
) -> Result<SupervisorSnapshot, String> {
    supervisor.set_default_account(&account_id)?;
    Ok(supervisor.snapshot())
}

#[tauri::command]
pub fn remove_account(
    app: AppHandle,
    supervisor: tauri::State<'_, Supervisor>,
    account_id: String,
) -> Result<SupervisorSnapshot, String> {
    let (_removed, actions) = supervisor.remove_account(&account_id)?;
    apply_webview_actions(&app, &supervisor, actions)?;
    let _ = supervisor.notification_worker().flush();
    Ok(supervisor.snapshot())
}

#[tauri::command]
pub fn import_nytimes_session_cookie(
    app: AppHandle,
    supervisor: tauri::State<'_, Supervisor>,
    cookie_value: String,
) -> Result<SupervisorSnapshot, String> {
    let token = crate::session_broker::normalize_nytimes_session_cookie(&cookie_value)?;
    let active_nyt = supervisor
        .session_broker()
        .active_for_provider(ProviderId::Nytimes)
        .ok_or_else(|| "Add and activate an NYTimes Auth Card first.".to_string())?;

    let nyt_tools: Vec<_> = crate::adapters::registered_tools()
        .into_iter()
        .filter(|d| d.provider == ProviderId::Nytimes)
        .collect();

    let mounted_views: Vec<_> = nyt_tools
        .iter()
        .filter_map(|d| app.get_webview(&d.webview_label).map(|wv| (d.id.clone(), wv)))
        .collect();

    if mounted_views.is_empty() {
        return Err(
            "Enable at least one NYTimes tool adapter so its shared session cookie store is mounted."
                .to_string(),
        );
    }

    #[cfg(target_os = "linux")]
    {
        // All mounted NYTimes tool webviews share one WebContext/CookieManager via data_directory,
        // so injecting NYT-S once persists it across Wordle, Connections, and both Archives;
        // reload mounted views only after WebKitNetworkProcess confirms persistence.
        let first_wv = &mounted_views[0].1;
        let token_for_gtk = token.clone();
        let reload_app = app.clone();
        let reload_targets: Vec<(String, String)> = mounted_views
            .iter()
            .map(|(id, wv)| (id.clone(), wv.label().to_string()))
            .collect();

        first_wv
            .with_webview(move |platform_wv| {
                let inner = platform_wv.inner();
                if let Err(err) =
                    crate::platform::linux::inject_nytimes_session_cookie(
                        &inner,
                        &token_for_gtk,
                        move |res| match res {
                            Ok(()) => {
                                let sup = reload_app.state::<Supervisor>();
                                for (tool_id, label) in reload_targets {
                                    if let Some(wv) = reload_app.get_webview(&label) {
                                        if let Ok(Some((_lbl, url))) =
                                            sup.refresh_url_for_tool(&tool_id)
                                        {
                                            let _ = wv.navigate(url);
                                        } else {
                                            let _ = wv.reload();
                                        }
                                    }
                                }
                                emit_state_to_shell(&reload_app, &sup);
                            }
                            Err(err) => {
                                eprintln!(
                                    "[Philotes NYTimes] failed persisting NYT-S session cookie: {err}"
                                );
                            }
                        },
                    )
                {
                    eprintln!("[Philotes NYTimes] cookie injection failed: {err}");
                }
            })
            .map_err(|err| format!("failed to access NYTimes WebKitGTK cookie store: {err}"))?;

        let _ = supervisor.session_broker().set_auth_state(
            &active_nyt.account_id,
            crate::session_broker::AuthState::Authenticated,
        );

        Ok(supervisor.snapshot())
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = (token, active_nyt, mounted_views);
        Err("NYT-S cookie import is currently implemented on Linux; Windows WebView2 cookie import is deferred with Windows QA.".to_string())
    }
}

#[tauri::command]
pub fn emit_test_notification(
    supervisor: tauri::State<'_, Supervisor>,
) -> Result<NotificationState, String> {
    supervisor.emit_test_notification()
}

#[tauri::command]
pub fn notification_snapshot(supervisor: tauri::State<'_, Supervisor>) -> NotificationState {
    supervisor.notification_worker().snapshot()
}

#[tauri::command]
pub fn session_summary(supervisor: tauri::State<'_, Supervisor>) -> usize {
    supervisor.session_broker().count()
}
