#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

use std::{
    env,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use anyhow::{Context, Result};
use sniper::{api, config::AppConfig, proxy, runtime_state, skills, state::AppState};
#[cfg(any(target_os = "macos", all(test, unix)))]
use std::process::Command;
#[cfg(target_os = "linux")]
use tao::platform::unix::WindowExtUnix;
use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy},
    window::{UserAttentionType, WindowBuilder},
};
use tokio::net::TcpListener;
use tracing::{error, info, warn};
use url::Url;
use uuid::Uuid;
#[cfg(target_os = "linux")]
use wry::WebViewBuilderExtUnix;
use wry::{WebView, WebViewBuilder};

#[derive(Clone, Debug, PartialEq, Eq)]
enum DesktopUserEvent {
    ShutdownSignal,
    /// A trackpad scroll gesture began or ended. `wheel` events carry no phase,
    /// so without this the page has to guess a release from the deltas going
    /// quiet — and a slow pull that pauses reads exactly like a lifted hand.
    #[cfg(target_os = "macos")]
    ScrollGesturePhase {
        ended: bool,
    },
    /// The Sniper menu's Check for Updates…. The page runs the check and shows
    /// the result, so the menu only hands the click to the event loop.
    #[cfg(target_os = "macos")]
    CheckForUpdates,
    /// A card of an agent began to wait, or an agent is done.
    AgentCalls,
    WebviewCloseFlushFinished {
        generation: u64,
        ok: bool,
    },
    WebviewCloseFlushTimedOut {
        generation: u64,
    },
    /// A download from the page ended; the web view shows no download bar,
    /// so the page says where it went.
    DownloadFinished {
        place: Option<String>,
        ok: bool,
    },
}

#[cfg(target_os = "macos")]
const APP_BUNDLE_IDENTIFIER: &str = "com.sm1ee.sniper";
#[cfg(target_os = "macos")]
const OPEN_PATH: &str = "/usr/bin/open";
const INSTALL_SKILLS_ENV: &str = "SNIPER_INSTALL_AGENT_SKILLS";
const INSTALL_CLI_PATH_ENV: &str = "SNIPER_INSTALL_CLI_PATH";
const SNIPER_DATA_DIR_ENV: &str = "SNIPER_DATA_DIR";
const DESKTOP_CLOSE_FLUSH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
const DESKTOP_CLOSE_FLUSH_OK_PREFIX: &str = "sniper:native-close-flush-ok:";
const DESKTOP_CLOSE_FLUSH_ERROR_PREFIX: &str = "sniper:native-close-flush-error:";

fn desktop_data_dir_from_env() -> PathBuf {
    env::var_os(SNIPER_DATA_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_desktop_data_dir)
}

fn default_desktop_data_dir() -> PathBuf {
    sniper::platform::default_data_dir()
}

fn normalize_empty_data_dir_env() {
    if env::var_os(SNIPER_DATA_DIR_ENV).is_some_and(|value| value.is_empty()) {
        env::remove_var(SNIPER_DATA_DIR_ENV);
    }
}

fn request_existing_desktop_focus() -> bool {
    #[cfg(target_os = "macos")]
    {
        request_existing_desktop_focus_with(Path::new(OPEN_PATH), APP_BUNDLE_IDENTIFIER)
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

#[cfg(any(target_os = "macos", all(test, unix)))]
fn request_existing_desktop_focus_with(open_path: &Path, bundle_identifier: &str) -> bool {
    match Command::new(open_path)
        .args(["-b", bundle_identifier])
        .status()
    {
        Ok(status) if status.success() => true,
        Ok(status) => {
            warn!(
                ?status,
                "failed to request focus for existing Sniper desktop"
            );
            false
        }
        Err(error) => {
            warn!(
                ?error,
                "failed to request focus for existing Sniper desktop"
            );
            false
        }
    }
}

fn should_request_existing_desktop_focus(data_dir: &Path) -> bool {
    match runtime_state::load_runtime_state(data_dir) {
        Ok(Some(snapshot)) => {
            process_path_points_to_desktop_bundle(snapshot.process_path.as_deref())
        }
        Ok(None) => false,
        Err(error) => {
            warn!(
                ?error,
                data_dir = %data_dir.display(),
                "could not inspect existing Sniper runtime owner"
            );
            false
        }
    }
}

fn process_path_points_to_desktop_bundle(process_path: Option<&str>) -> bool {
    let Some(process_path) = process_path else {
        return false;
    };
    let path = Path::new(process_path);
    if path.file_name().and_then(|name| name.to_str()) != Some("Sniper") {
        return false;
    }

    let mut components = path.components().rev();
    if components
        .next()
        .and_then(|component| component.as_os_str().to_str())
        != Some("Sniper")
    {
        return false;
    }
    if components
        .next()
        .and_then(|component| component.as_os_str().to_str())
        != Some("MacOS")
    {
        return false;
    }
    if components
        .next()
        .and_then(|component| component.as_os_str().to_str())
        != Some("Contents")
    {
        return false;
    }
    components
        .next()
        .and_then(|component| component.as_os_str().to_str())
        .is_some_and(|bundle| bundle == "Sniper.app")
}

fn main() -> Result<()> {
    let result = run_desktop();
    #[cfg(windows)]
    if let Err(error) = &result {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let message: Vec<u16> = format!("Sniper could not start.\n\n{error:#}\n\nIf WebView2 could not be created, install Microsoft Edge WebView2 Runtime and try again.")
            .encode_utf16().chain(Some(0)).collect();
        let title: Vec<u16> = "Sniper".encode_utf16().chain(Some(0)).collect();
        // Release builds have no console, so startup failures need a visible explanation.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                message.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }
    #[cfg(target_os = "macos")]
    if let Err(error) = &result {
        // Finder, the Dock and `open` start an app under launchd, and nobody
        // sees what it prints. A terminal or a script does, and must not wait.
        // The installer of an update must see this end, to put back the version
        // before it.
        // SAFETY: getppid takes nothing and cannot fail.
        if unsafe { libc::getppid() } == 1 && !sniper::state::update_installer_is_watching() {
            show_start_failure(&format!("{error:#}"));
        }
    }
    result
}

#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn show_start_failure(reason: &str) {
    use cocoa::{
        appkit::{NSApp, NSApplication, NSApplicationActivationPolicyRegular},
        base::{id, nil, selector, YES},
        foundation::NSString,
    };
    use objc::{runtime::Class, Message};

    let Some(alert) = Class::get("NSAlert") else {
        return;
    };
    // SAFETY: called on the main thread, where run_desktop has just returned,
    // with the types each method takes. The process ends after it, so nothing
    // is released.
    unsafe {
        let app = NSApp();
        app.setActivationPolicy_(NSApplicationActivationPolicyRegular);
        app.activateIgnoringOtherApps_(YES);
        let Ok(alert) = alert.send_message::<_, id>(selector("new"), ()) else {
            return;
        };
        for (method, text) in [
            ("setMessageText:", "Sniper could not start"),
            ("setInformativeText:", reason),
        ] {
            let text = NSString::alloc(nil).init_str(text);
            let _ = (*alert).send_message::<_, ()>(selector(method), (text,));
        }
        let _ = (*alert).send_message::<_, isize>(selector("runModal"), ());
    }
}

fn run_desktop() -> Result<()> {
    sniper::init_tracing();
    sniper::platform::raise_open_file_limit();
    normalize_empty_data_dir_env();

    let data_dir = desktop_data_dir_from_env();
    let Some(_runtime_owner_lock) = runtime_state::try_acquire_runtime_owner_lock(&data_dir)?
    else {
        warn!(
            data_dir = %data_dir.display(),
            "another Sniper runtime is already using this data directory"
        );
        if should_request_existing_desktop_focus(&data_dir) && request_existing_desktop_focus() {
            return Ok(());
        }
        anyhow::bail!(
            "another Sniper runtime is already using data dir {}; stop the existing Sniper process or use a different SNIPER_DATA_DIR before launching Sniper",
            data_dir.display()
        );
    };

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to create desktop runtime")?;

    let mut config = AppConfig::from_env_for_desktop()?;

    let proxy_listener = match runtime.block_on(proxy::bind_proxy_listener(config.proxy_addr)) {
        Ok(listener) => {
            config.proxy_addr = listener
                .local_addr()
                .context("failed to read bound proxy address")?;
            Some(listener)
        }
        Err(bind_error) => {
            error!(
                addr = %config.proxy_addr,
                %bind_error,
                "proxy listener failed to bind — starting UI only"
            );
            None
        }
    };

    let ui_listener = runtime
        .block_on(TcpListener::bind(config.ui_addr))
        .with_context(|| format!("failed to bind UI listener to {}", config.ui_addr))?;
    let bound_ui_addr = ui_listener
        .local_addr()
        .context("failed to read bound UI address")?;
    config.ui_addr = runtime_state::advertise_local_api_addr(bound_ui_addr);

    // An outdated skill sends agents after commands this CLI no longer has, so
    // installed skills follow the app. Installing one where none exists stays opt-in.
    for skill in skills::update_installed_all() {
        info!(agent = skill.agent, path = %skill.path, "updated sniper-operator skill");
    }
    let install_skills_env = env::var(INSTALL_SKILLS_ENV).ok();
    if should_install_skills_on_launch(install_skills_env.as_deref()) {
        let skill_results = skills::auto_install_all();
        for skill in &skill_results {
            info!(agent = skill.agent, path = %skill.path, "installed sniper-operator skill");
        }
    } else {
        info!(
            env = INSTALL_SKILLS_ENV,
            "skipping agent skill install unless explicitly requested"
        );
    }

    // Keep shell rc mutation opt-in; normal desktop launch should not edit user dotfiles.
    let install_cli_path_env = env::var(INSTALL_CLI_PATH_ENV).ok();
    if should_install_cli_path_on_launch(install_cli_path_env.as_deref()) {
        if let Err(error) = sniper::cli_path::install_cli_path() {
            info!(%error, "sniper-cli PATH install skipped");
        }
    } else {
        info!(
            env = INSTALL_CLI_PATH_ENV,
            "skipping sniper-cli PATH install for this launch"
        );
    }

    let state = Arc::new(AppState::new(config.clone())?);

    let initial_proxy_generation = if proxy_listener.is_some() {
        runtime.block_on(state.claim_main_listener_port());
        let proxy_generation = state.mark_proxy_listener_online();
        runtime.block_on(state.log_info(
            "runtime",
            "Started",
            format!("Proxy at {}, UI at {}", config.proxy_addr, config.ui_addr),
        ));
        Some(proxy_generation)
    } else {
        // Something else has the port: its address is not Sniper's.
        state.set_proxy_online(false);
        runtime.block_on(state.log_error(
            "runtime",
            "Proxy listener failed",
            format!(
                "Could not bind proxy to {}. The UI is available but proxy capture is offline.",
                config.proxy_addr
            ),
            "capture-settings",
        ));
        None
    };

    let ui_state = state.clone();

    info!(
        proxy_addr = %config.proxy_addr,
        ui_addr = %config.ui_addr,
        proxy_online = proxy_listener.is_some(),
        "starting sniper desktop"
    );

    let proxy_task = if let Some(listener) = proxy_listener {
        let proxy_state = state.clone();
        let offline_state = state.clone();
        let proxy_addr = config.proxy_addr;
        let proxy_generation =
            initial_proxy_generation.expect("proxy generation should exist when listener is bound");
        let handle = runtime.spawn(async move {
            if let Err(error) = proxy::serve_proxy(listener, proxy_state).await {
                error!(?error, "proxy task stopped");
                proxy::mark_proxy_offline_after_task_exit(
                    &offline_state,
                    proxy_addr,
                    proxy_generation,
                    "after initial proxy task stopped",
                )
                .await;
            }
        });
        // Store the handle so rebind_proxy can abort it later
        runtime.block_on(state.set_proxy_task(handle));
        // Read the handle back — we still need a reference for shutdown
        None::<tokio::task::JoinHandle<()>>
    } else {
        None
    };
    let oast_task = runtime.spawn(sniper::oast::run_oast_poller_for_state(state.clone()));
    runtime.spawn(sniper::templates::library::run_daily_update(
        state.templates.clone(),
    ));
    runtime.spawn(sniper::vulndata::run_daily_update(state.vulndata.clone()));
    runtime.spawn(sniper::state::run_unused_session_checks(state.clone()));
    let tcp_state = state.clone();
    runtime.spawn(async move { tcp_state.start_saved_tcp_listeners().await });

    let event_loop = EventLoopBuilder::<DesktopUserEvent>::with_user_event().build();
    let event_proxy = event_loop.create_proxy();
    let signal_task = runtime.spawn(wait_for_desktop_shutdown_signals(move || {
        event_proxy
            .send_event(DesktopUserEvent::ShutdownSignal)
            .inspect_err(|error| {
                warn!(
                    ?error,
                    "failed to forward desktop shutdown signal to event loop"
                );
            })
            .is_ok()
    }));
    // Not by way of the page: it shows one session, and is slowed down while its
    // window is covered.
    let mut agent_calls = state.agents.calls();
    let agent_event_proxy = event_loop.create_proxy();
    runtime.spawn(async move {
        while agent_calls.changed().await.is_ok() {
            // The window is gone.
            if agent_event_proxy
                .send_event(DesktopUserEvent::AgentCalls)
                .is_err()
            {
                break;
            }
        }
    });
    install_platform_app_menu(event_loop.create_proxy());
    #[cfg(target_os = "macos")]
    ask_before_terminate();
    let window = with_window_icons(
        WindowBuilder::new()
            .with_title("Sniper")
            .with_inner_size(LogicalSize::new(1440.0, 920.0))
            .with_min_inner_size(LogicalSize::new(1120.0, 720.0)),
    )
    .build(&event_loop)
    .context("failed to create desktop window")?;
    enable_window_fullscreen_support(&window);
    hide_window_title_text(&window);
    forward_scroll_gesture_phase(event_loop.create_proxy());
    let ui_url = format!("http://{}/", config.ui_addr);
    let ui_origin = format!("http://{}", config.ui_addr);
    let ipc_event_proxy = event_loop.create_proxy();
    let download_event_proxy = event_loop.create_proxy();
    let download_home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    // The path each download was given, by URL: WebKit reports none when the
    // download ends.
    let download_paths = std::rc::Rc::new(std::cell::RefCell::new(std::collections::HashMap::<
        String,
        PathBuf,
    >::new()));
    let ui_task = runtime.spawn(async move {
        if let Err(error) = api::serve_api(ui_listener, ui_state).await {
            error!(?error, "ui task stopped");
        }
    });
    // WebView2 otherwise stores its profile next to the executable, which may
    // be installed in a directory the user cannot write to.
    let mut web_context = wry::WebContext::new(Some(config.data_dir.join("webview")));
    // GTK owns the allocation so the webview follows window resize and scale
    // changes. The raw-window constructor is X11-only and does not auto-resize.
    #[cfg(target_os = "linux")]
    let webview_builder = WebViewBuilder::new_gtk(
        window
            .default_vbox()
            .context("the Linux desktop window has no GTK content container")?,
    );
    #[cfg(not(target_os = "linux"))]
    let webview_builder = WebViewBuilder::new(&window);
    let webview_builder = webview_builder
        .with_web_context(&mut web_context)
        .with_incognito(true)
        .with_devtools(desktop_devtools_enabled())
        .with_navigation_handler({
            let ui_origin = ui_origin.clone();
            move |url| handle_navigation_request(&url, &ui_origin)
        })
        .with_new_window_req_handler({
            let ui_origin = ui_origin.clone();
            move |url| handle_new_window_request(&url, &ui_origin)
        })
        // Render's Download saves a body the view cannot draw. Without these,
        // WKWebView cancels every download.
        .with_download_started_handler({
            let download_paths = download_paths.clone();
            let download_home = download_home.clone();
            move |url, path| {
                let Some(target) = desktop_download_path(path, download_home.as_deref())
                    .and_then(|suggested| ask_download_path(&suggested))
                else {
                    return false;
                };
                download_paths.borrow_mut().insert(url, target.clone());
                // Refused after the place is noted, so the page says that it
                // could not save there instead of taking it for a cancel.
                if let Err(error) = make_room_for_download(&target) {
                    warn!(?error, "the file to replace could not be removed");
                    return false;
                }
                *path = target;
                true
            }
        })
        .with_download_completed_handler(move |url, path, ok| {
            // A cancel in the save panel has no place; the page still stops
            // the button's ring.
            let finished = finished_download(&mut download_paths.borrow_mut(), &url, path, ok);
            let event = DesktopUserEvent::DownloadFinished {
                place: finished
                    .as_ref()
                    .map(|(path, _)| display_download_path(path, download_home.as_deref())),
                ok: finished.is_some_and(|(_, ok)| ok),
            };
            if let Err(error) = download_event_proxy.send_event(event) {
                warn!(?error, "failed to tell the page a download finished");
            }
        })
        .with_ipc_handler(move |request| {
            let Some(event) = desktop_user_event_from_ipc(request.body()) else {
                return;
            };
            if let Err(error) = ipc_event_proxy.send_event(event) {
                warn!(?error, "failed to forward desktop webview IPC event");
            }
        })
        .with_url(&ui_url);
    let webview = match webview_builder.build() {
        Ok(webview) => webview,
        Err(error) => {
            ui_task.abort();
            if let Err(join_error) = runtime.block_on(ui_task) {
                if !join_error.is_cancelled() {
                    warn!(
                        ?join_error,
                        "UI API task stopped with an error after webview build failure"
                    );
                }
            }
            oast_task.abort();
            if let Err(join_error) = runtime.block_on(oast_task) {
                if !join_error.is_cancelled() {
                    warn!(
                        ?join_error,
                        "OAST poller stopped with an error after webview build failure"
                    );
                }
            }
            signal_task.abort();
            if let Err(join_error) = runtime.block_on(signal_task) {
                if !join_error.is_cancelled() {
                    warn!(
                        ?join_error,
                        "shutdown signal task stopped with an error after webview build failure"
                    );
                }
            }
            runtime.block_on(state.stop_proxy_listeners());
            remove_runtime_state_file(&state.config.data_dir, state.runtime_instance_id);
            return Err(anyhow::anyhow!("failed to build desktop webview: {error}"));
        }
    };

    let close_state = state.clone();
    let close_data_dir = close_state.config.data_dir.clone();
    let close_runtime_instance_id = close_state.runtime_instance_id;
    let teardown_started = Arc::new(AtomicBool::new(false));
    let shutdown_done = Arc::new(AtomicBool::new(false));
    let mut ui_task = Some(ui_task);
    let mut oast_task = Some(oast_task);
    let mut signal_task = Some(signal_task);
    let close_flush_event_proxy = event_loop.create_proxy();
    let mut close_flush_in_progress = false;
    let mut close_flush_generation = 0u64;
    event_loop.run(move |event, _, control_flow| {
        let _keep_runtime = &runtime;
        let _keep_window = &window;
        let _keep_webview = &webview;
        let _keep_proxy_task = &proxy_task;
        *control_flow = ControlFlow::Wait;

        let mut teardown_once = |session_persisted: bool| {
            if !begin_desktop_teardown(teardown_started.as_ref()) {
                return;
            }
            if let Some(ui_task) = ui_task.take() {
                ui_task.abort();
                if let Err(error) = runtime.block_on(ui_task) {
                    if !error.is_cancelled() {
                        warn!(
                            ?error,
                            "UI API task stopped with an error during desktop shutdown"
                        );
                    }
                }
            }
            if let Some(oast_task) = oast_task.take() {
                oast_task.abort();
                if let Err(error) = runtime.block_on(oast_task) {
                    if !error.is_cancelled() {
                        warn!(
                            ?error,
                            "OAST poller stopped with an error during desktop shutdown"
                        );
                    }
                }
            }
            if let Some(signal_task) = signal_task.take() {
                signal_task.abort();
                if let Err(error) = runtime.block_on(signal_task) {
                    if !error.is_cancelled() {
                        warn!(
                            ?error,
                            "shutdown signal task stopped with an error during desktop shutdown"
                        );
                    }
                }
            }
            runtime.block_on(close_state.ws_replay.disconnect_all());
            runtime.block_on(close_state.stop_proxy_listeners());
            if let Err(error) = runtime.block_on(proxy::close_live_websocket_relays(
                close_state.as_ref(),
                "Sniper desktop shutdown closed the live WebSocket relay.",
            )) {
                error!(
                    ?error,
                    "forced desktop teardown could not durably close live WebSocket relays"
                );
            }
            runtime.block_on(proxy::drain_proxy_connections(
                std::time::Duration::from_secs(1),
            ));
            finish_desktop_teardown(
                shutdown_done.as_ref(),
                &close_data_dir,
                close_runtime_instance_id,
                session_persisted,
            );
        };

        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if shutdown_done.load(Ordering::Acquire) {
                    *control_flow = ControlFlow::Exit;
                    return;
                }
                if close_flush_in_progress {
                    return;
                }
                if let Err(error) = begin_webview_flush_before_desktop_close(
                    &webview,
                    close_flush_event_proxy.clone(),
                    &mut close_flush_in_progress,
                    &mut close_flush_generation,
                ) {
                    *control_flow = block_desktop_shutdown(error);
                }
            }
            Event::UserEvent(DesktopUserEvent::ShutdownSignal) => {
                if shutdown_done.load(Ordering::Acquire) {
                    *control_flow = ControlFlow::Exit;
                    return;
                }
                if close_flush_in_progress {
                    return;
                }
                if let Err(error) = begin_webview_flush_before_desktop_close(
                    &webview,
                    close_flush_event_proxy.clone(),
                    &mut close_flush_in_progress,
                    &mut close_flush_generation,
                ) {
                    *control_flow = block_desktop_shutdown(error);
                }
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopUserEvent::ScrollGesturePhase { ended }) => {
                let _ = webview.evaluate_script(if ended {
                    "window.__sniperScrollGesture && window.__sniperScrollGesture('ended')"
                } else {
                    "window.__sniperScrollGesture && window.__sniperScrollGesture('began')"
                });
            }
            Event::UserEvent(DesktopUserEvent::DownloadFinished { place, ok }) => {
                let detail = serde_json::json!({ "place": place, "ok": ok });
                let _ = webview.evaluate_script(&format!(
                    "window.__sniperDownloadFinished && window.__sniperDownloadFinished({detail})"
                ));
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopUserEvent::CheckForUpdates) => {
                let _ = webview.evaluate_script(
                    "window.__sniperCheckForUpdates && window.__sniperCheckForUpdates()",
                );
            }
            Event::UserEvent(DesktopUserEvent::AgentCalls) => {
                // One bounce in the Dock. Windows lights the taskbar button.
                if !window.is_focused() {
                    window.request_user_attention(Some(UserAttentionType::Informational));
                }
            }
            Event::UserEvent(DesktopUserEvent::WebviewCloseFlushFinished {
                generation,
                ok,
            }) => {
                if !close_flush_in_progress || generation != close_flush_generation {
                    return;
                }
                close_flush_in_progress = false;
                if !ok {
                    *control_flow = block_desktop_shutdown(anyhow::anyhow!(
                        "failed to flush webview state before desktop shutdown"
                    ));
                    // The page says or asks why, and a quit from the Dock finds
                    // the window minimized.
                    window.set_minimized(false);
                    window.set_focus();
                    return;
                }
                match persist_desktop_session_state(&runtime, close_state.as_ref()) {
                    Ok(()) => {
                        teardown_once(true);
                        if !answer_terminate(true) {
                            *control_flow = ControlFlow::Exit;
                        }
                    }
                    Err(error) => {
                        let _ = webview.evaluate_script(&desktop_close_blocked_script(
                            "The session could not be saved. Quit again to retry.",
                        ));
                        *control_flow = block_desktop_shutdown(error);
                    }
                }
            }
            Event::UserEvent(DesktopUserEvent::WebviewCloseFlushTimedOut { generation }) => {
                if !close_flush_in_progress || generation != close_flush_generation {
                    return;
                }
                close_flush_in_progress = false;
                let _ = webview.evaluate_script(&desktop_close_blocked_script(&format!(
                    "Saving this window took more than {} seconds. Quit again to retry.",
                    DESKTOP_CLOSE_FLUSH_TIMEOUT.as_secs()
                )));
                *control_flow = block_desktop_shutdown(anyhow::anyhow!(
                    "timed out flushing webview state before desktop shutdown"
                ));
            }
            Event::LoopDestroyed => {
                let session_persisted = if shutdown_done.load(Ordering::Acquire) {
                    true
                } else {
                    // Forced teardown cannot cancel shutdown, so call the inner
                    // helper directly and avoid restarting listeners on error.
                    match persist_desktop_session_state_inner(&runtime, close_state.as_ref()) {
                        Ok(()) => true,
                        Err(error) => {
                            error!(
                                ?error,
                                "desktop shutdown finished without durable session persistence during forced teardown"
                            );
                            false
                        }
                    }
                };
                if !session_persisted && !teardown_started.load(Ordering::Acquire) {
                    error!(
                        "forced desktop teardown will preserve runtime state after failed persistence"
                    );
                }
                teardown_once(session_persisted);
            }
            _ => {}
        }
    })
}

fn desktop_user_event_from_ipc(message: &str) -> Option<DesktopUserEvent> {
    // The answer to the page's question about edits that are not saved.
    if message == "sniper:quit" {
        return Some(DesktopUserEvent::ShutdownSignal);
    }
    if let Some(generation) = message.strip_prefix(DESKTOP_CLOSE_FLUSH_OK_PREFIX) {
        return generation.parse::<u64>().ok().map(|generation| {
            DesktopUserEvent::WebviewCloseFlushFinished {
                generation,
                ok: true,
            }
        });
    }
    if let Some(rest) = message.strip_prefix(DESKTOP_CLOSE_FLUSH_ERROR_PREFIX) {
        let generation = rest
            .split_once(':')
            .map(|(generation, _)| generation)
            .unwrap_or(rest);
        return generation.parse::<u64>().ok().map(|generation| {
            DesktopUserEvent::WebviewCloseFlushFinished {
                generation,
                ok: false,
            }
        });
    }
    None
}

fn begin_webview_flush_before_desktop_close(
    webview: &WebView,
    event_proxy: EventLoopProxy<DesktopUserEvent>,
    close_flush_in_progress: &mut bool,
    close_flush_generation: &mut u64,
) -> Result<()> {
    if *close_flush_in_progress {
        return Ok(());
    }
    *close_flush_generation = close_flush_generation.wrapping_add(1);
    let generation = *close_flush_generation;
    let script = desktop_close_flush_script(generation);
    webview
        .evaluate_script(&script)
        .context("failed to request webview state flush before desktop shutdown")?;
    *close_flush_in_progress = true;
    schedule_webview_flush_timeout(event_proxy, generation);
    Ok(())
}

fn schedule_webview_flush_timeout(event_proxy: EventLoopProxy<DesktopUserEvent>, generation: u64) {
    std::thread::spawn(move || {
        std::thread::sleep(DESKTOP_CLOSE_FLUSH_TIMEOUT);
        if let Err(error) =
            event_proxy.send_event(DesktopUserEvent::WebviewCloseFlushTimedOut { generation })
        {
            warn!(?error, "failed to forward desktop webview flush timeout");
        }
    });
}

fn desktop_close_flush_script(generation: u64) -> String {
    format!(
        r#"(async () => {{
  const post = (message) => {{
    if (window.ipc && typeof window.ipc.postMessage === "function") {{
      window.ipc.postMessage(message);
    }}
  }};
  try {{
    if (typeof window.__sniperFlushBeforeNativeClose === "function") {{
      await window.__sniperFlushBeforeNativeClose();
    }}
    post("{DESKTOP_CLOSE_FLUSH_OK_PREFIX}{generation}");
  }} catch (error) {{
    const detail = error && error.message ? error.message : String(error);
    if (typeof window.__sniperCloseBlocked === "function") {{
      window.__sniperCloseBlocked(detail);
    }}
    post("{DESKTOP_CLOSE_FLUSH_ERROR_PREFIX}{generation}:" + detail.slice(0, 200));
  }}
}})();"#
    )
}

/// The page's call that says why a quit was refused. The page says so itself
/// when its own save fails; this is for a refusal the page cannot know of.
fn desktop_close_blocked_script(reason: &str) -> String {
    let reason = serde_json::Value::from(reason);
    format!("window.__sniperCloseBlocked && window.__sniperCloseBlocked({reason})")
}

fn desktop_devtools_enabled() -> bool {
    cfg!(debug_assertions)
        || env::var("SNIPER_ENABLE_DEVTOOLS")
            .map(|value| matches!(value.as_str(), "1" | "true" | "TRUE" | "yes" | "YES"))
            .unwrap_or(false)
}

fn remove_runtime_state_file(data_dir: &Path, runtime_instance_id: Uuid) {
    match runtime_state::remove_runtime_state_if_owner(data_dir, runtime_instance_id) {
        Ok(true) => {}
        Ok(false) => {
            warn!("runtime state was replaced before desktop shutdown; leaving it intact");
        }
        Err(error) => {
            warn!(
                ?error,
                "failed to remove runtime state before desktop shutdown"
            );
        }
    }
}

/// Calls `quit` for each signal, for as long as it takes them: a quit can be
/// refused, and once tokio has a signal the system no longer ends the app for it.
async fn wait_for_desktop_shutdown_signals(quit: impl Fn() -> bool) {
    #[cfg(unix)]
    let mut terminate =
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(signal) => Some(signal),
            Err(error) => {
                warn!(?error, "failed to listen for desktop SIGTERM");
                None
            }
        };
    loop {
        #[cfg(unix)]
        let terminated = async {
            match &mut terminate {
                Some(signal) => signal.recv().await,
                None => std::future::pending().await,
            }
        };
        #[cfg(not(unix))]
        let terminated = std::future::pending::<()>();
        tokio::select! {
            signal = tokio::signal::ctrl_c() => {
                if let Err(error) = signal {
                    warn!(?error, "failed to listen for desktop shutdown signal");
                    return;
                }
                info!("desktop shutdown signal received");
            }
            _ = terminated => info!("desktop termination signal received"),
        }
        if !quit() {
            return;
        }
    }
}

fn persist_desktop_session_state(
    runtime: &tokio::runtime::Runtime,
    state: &AppState,
) -> Result<()> {
    let result = persist_desktop_session_state_inner(runtime, state);
    if result.is_err() {
        // The quit is stopped and Sniper carries on, so every listener the
        // attempt stopped comes back with it.
        runtime.block_on(state.resume_after_cancelled_shutdown());
    }
    result
}

fn persist_desktop_session_state_inner(
    runtime: &tokio::runtime::Runtime,
    state: &AppState,
) -> Result<()> {
    runtime.block_on(state.stop_background_jobs())?;
    let relay_result = runtime
        .block_on(proxy::close_live_websocket_relays(
            state,
            "Sniper desktop shutdown closed the live WebSocket relay.",
        ))
        .context("failed to persist closed live WebSocket relays before desktop shutdown");
    runtime.block_on(state.stop_proxy_listeners());
    runtime.block_on(proxy::drain_proxy_connections(
        std::time::Duration::from_secs(1),
    ));
    let flush_result = runtime
        .block_on(proxy::flush_pending_session_persists(state))
        .context("failed to flush pending session snapshots before desktop shutdown");
    let active_result = runtime
        .block_on(state.persist_active_session())
        .map(|_| ())
        .context("failed to persist active session before desktop shutdown");
    let active_result = active_result.and(runtime.block_on(state.persist_other_loaded_sessions()));
    combine_desktop_persist_results(flush_result, active_result)?;
    relay_result?;
    Ok(())
}

fn combine_desktop_persist_results(
    flush_result: Result<()>,
    active_result: Result<()>,
) -> Result<()> {
    match (flush_result, active_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
        (Err(flush_error), Err(active_error)) => {
            Err(anyhow::anyhow!("{flush_error:#}; {active_error:#}"))
        }
    }
}

fn block_desktop_shutdown(error: anyhow::Error) -> ControlFlow {
    error!(
        ?error,
        "blocked desktop close because session state was not durably persisted"
    );
    answer_terminate(false);
    ControlFlow::Wait
}

/// Set while macOS waits to hear whether Sniper may end.
static TERMINATE_ASKED: AtomicBool = AtomicBool::new(false);

/// Answers macOS, if it asked: whether this ends the app is then its to do.
#[cfg_attr(target_os = "macos", allow(deprecated))]
fn answer_terminate(quit: bool) -> bool {
    if !TERMINATE_ASKED.swap(false, Ordering::AcqRel) {
        return false;
    }
    #[cfg(target_os = "macos")]
    // SAFETY: the event loop runs on the main thread, where NSApp lives, and the
    // method takes one BOOL and returns nothing.
    unsafe {
        use cocoa::base::{selector, NO, YES};
        use objc::Message as _;
        let answer = if quit { YES } else { NO };
        if let Err(error) = (*cocoa::appkit::NSApp())
            .send_message::<_, ()>(selector("replyToApplicationShouldTerminate:"), (answer,))
        {
            error!(?error, "macOS did not take the answer to its quit");
        }
    }
    quit
}

fn begin_desktop_teardown(teardown_started: &AtomicBool) -> bool {
    !teardown_started.swap(true, Ordering::AcqRel)
}

fn finish_desktop_teardown(
    shutdown_done: &AtomicBool,
    data_dir: &Path,
    runtime_instance_id: Uuid,
    session_persisted: bool,
) {
    if session_persisted {
        complete_desktop_shutdown(shutdown_done, data_dir, runtime_instance_id);
    } else {
        warn!(
            "leaving runtime state after failed desktop session persistence during forced teardown"
        );
    }
}

fn complete_desktop_shutdown(
    shutdown_done: &AtomicBool,
    data_dir: &Path,
    runtime_instance_id: Uuid,
) {
    // Clean up runtime-state only after session data is durably written, so
    // a failed close can be retried or diagnosed by the CLI.
    remove_runtime_state_file(data_dir, runtime_instance_id);
    shutdown_done.store(true, Ordering::Release);
}

#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn install_platform_app_menu(proxy: EventLoopProxy<DesktopUserEvent>) {
    use cocoa::{
        appkit::{
            NSApp, NSApplication, NSApplicationActivationPolicyRegular, NSEventModifierFlags,
            NSMenu, NSMenuItem,
        },
        base::nil,
        foundation::{NSAutoreleasePool, NSProcessInfo, NSString},
    };

    unsafe {
        let _pool = NSAutoreleasePool::new(nil);
        let app = NSApp();
        let existing_menu = app.mainMenu();
        if existing_menu != nil {
            return;
        }

        app.setActivationPolicy_(NSApplicationActivationPolicyRegular);

        let menubar = NSMenu::new(nil).autorelease();
        let app_menu_item = NSMenuItem::new(nil).autorelease();
        // The menu bar shows the *submenu's* title, not the item's, so the title
        // goes on the NSMenu below. Titling the item instead left this one blank
        // and AppKit drew it as a missing-glyph box between Sniper and View.
        let edit_menu_item = NSMenuItem::new(nil).autorelease();
        menubar.addItem_(app_menu_item);
        menubar.addItem_(edit_menu_item);
        app.setMainMenu_(menubar);

        let app_menu = NSMenu::new(nil).autorelease();
        let process_name = NSProcessInfo::processInfo(nil).processName();
        // The standard About panel reads the name, icon and version from the
        // bundle's Info.plist, so it shows the version with no code of ours.
        let about_item = NSMenuItem::alloc(nil)
            .initWithTitle_action_keyEquivalent_(
                NSString::alloc(nil)
                    .init_str("About ")
                    .stringByAppendingString_(process_name),
                cocoa::base::selector("orderFrontStandardAboutPanel:"),
                NSString::alloc(nil).init_str(""),
            )
            .autorelease();
        app_menu.addItem_(about_item);
        let menu_target = app_menu_target(proxy);
        let check_for_updates_item = NSMenuItem::alloc(nil)
            .initWithTitle_action_keyEquivalent_(
                NSString::alloc(nil).init_str("Check for Updates…"),
                cocoa::base::selector("checkForUpdates:"),
                NSString::alloc(nil).init_str(""),
            )
            .autorelease();
        check_for_updates_item.setTarget_(menu_target);
        app_menu.addItem_(check_for_updates_item);
        app_menu.addItem_(NSMenuItem::separatorItem(nil));
        let quit_prefix = NSString::alloc(nil).init_str("Quit ");
        let quit_title = quit_prefix.stringByAppendingString_(process_name);
        let quit_key = NSString::alloc(nil).init_str("q");
        // Route Cmd+Q / Quit through our own action rather than `terminate:` so
        // shutdown flushes pending webview edits and honors close-blocking.
        let quit_item = NSMenuItem::alloc(nil)
            .initWithTitle_action_keyEquivalent_(
                quit_title,
                cocoa::base::selector("quitSniper:"),
                quit_key,
            )
            .autorelease();
        quit_item.setTarget_(menu_target);
        app_menu.addItem_(quit_item);
        app_menu_item.setSubmenu_(app_menu);

        let edit_menu = NSMenu::alloc(nil)
            .initWithTitle_(NSString::alloc(nil).init_str("Edit"))
            .autorelease();

        let undo_item = NSMenuItem::alloc(nil)
            .initWithTitle_action_keyEquivalent_(
                NSString::alloc(nil).init_str("Undo"),
                cocoa::base::selector("undo:"),
                NSString::alloc(nil).init_str("z"),
            )
            .autorelease();
        let redo_item = NSMenuItem::alloc(nil)
            .initWithTitle_action_keyEquivalent_(
                NSString::alloc(nil).init_str("Redo"),
                cocoa::base::selector("redo:"),
                NSString::alloc(nil).init_str("Z"),
            )
            .autorelease();
        let cut_item = NSMenuItem::alloc(nil)
            .initWithTitle_action_keyEquivalent_(
                NSString::alloc(nil).init_str("Cut"),
                cocoa::base::selector("cut:"),
                NSString::alloc(nil).init_str("x"),
            )
            .autorelease();
        let copy_item = NSMenuItem::alloc(nil)
            .initWithTitle_action_keyEquivalent_(
                NSString::alloc(nil).init_str("Copy"),
                cocoa::base::selector("copy:"),
                NSString::alloc(nil).init_str("c"),
            )
            .autorelease();
        let paste_item = NSMenuItem::alloc(nil)
            .initWithTitle_action_keyEquivalent_(
                NSString::alloc(nil).init_str("Paste"),
                cocoa::base::selector("paste:"),
                NSString::alloc(nil).init_str("v"),
            )
            .autorelease();
        let select_all_item = NSMenuItem::alloc(nil)
            .initWithTitle_action_keyEquivalent_(
                NSString::alloc(nil).init_str("Select All"),
                cocoa::base::selector("selectAll:"),
                NSString::alloc(nil).init_str("a"),
            )
            .autorelease();

        edit_menu.addItem_(undo_item);
        edit_menu.addItem_(redo_item);
        edit_menu.addItem_(cut_item);
        edit_menu.addItem_(copy_item);
        edit_menu.addItem_(paste_item);
        edit_menu.addItem_(select_all_item);
        edit_menu_item.setSubmenu_(edit_menu);

        // macOS routes Ctrl+Cmd+F through the "Enter Full Screen" menu item's key
        // equivalent. Without a View menu carrying it the shortcut reaches nothing,
        // so the window can only be zoomed from the green title-bar button.
        let view_menu_item = NSMenuItem::new(nil).autorelease();
        menubar.addItem_(view_menu_item);
        let view_menu = NSMenu::alloc(nil)
            .initWithTitle_(NSString::alloc(nil).init_str("View"))
            .autorelease();
        let fullscreen_item = NSMenuItem::alloc(nil)
            .initWithTitle_action_keyEquivalent_(
                NSString::alloc(nil).init_str("Enter Full Screen"),
                cocoa::base::selector("toggleFullScreen:"),
                NSString::alloc(nil).init_str("f"),
            )
            .autorelease();
        fullscreen_item.setKeyEquivalentModifierMask_(
            NSEventModifierFlags::NSControlKeyMask | NSEventModifierFlags::NSCommandKeyMask,
        );
        view_menu.addItem_(fullscreen_item);
        view_menu_item.setSubmenu_(view_menu);
    }
}

/// AppKit sends a menu item's action as an Objective-C message to its target,
/// so Check for Updates… needs an object that answers one. It passes the click
/// to the event loop, which owns the webview.
/// Quit in the Dock, a log out and a restart do not go through our menu: they
/// ask the application delegate, which is tao's and has no answer, so the app
/// ended without the save of the window and could not refuse.
#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn ask_before_terminate() {
    use cocoa::base::{id, selector};
    use objc::{
        runtime::{class_addMethod, object_getClass, Imp, Object, Sel},
        Message,
    };

    // NSTerminateLater: AppKit waits for answer_terminate.
    extern "C" fn should_terminate(_: &Object, _: Sel, _: id) -> usize {
        TERMINATE_ASKED.store(true, Ordering::Release);
        ask_app_menu_proxy(DesktopUserEvent::ShutdownSignal);
        2
    }

    // SAFETY: NSApp and its delegate exist once the event loop is built. The
    // function has the types that "Q@:@" says, and tao's class does not have
    // the method, so nothing is replaced.
    unsafe {
        let Ok(delegate) =
            (*cocoa::appkit::NSApp()).send_message::<_, id>(selector("delegate"), ())
        else {
            return;
        };
        if delegate.is_null() {
            return;
        }
        let added = class_addMethod(
            object_getClass(delegate) as *mut _,
            selector("applicationShouldTerminate:"),
            std::mem::transmute::<extern "C" fn(&Object, Sel, id) -> usize, Imp>(should_terminate),
            c"Q@:@".as_ptr(),
        );
        if added == cocoa::base::NO {
            warn!("Quit in the Dock ends Sniper without the save of its window");
        }
    }
}

#[cfg(target_os = "macos")]
static APP_MENU_PROXY: std::sync::OnceLock<std::sync::Mutex<EventLoopProxy<DesktopUserEvent>>> =
    std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
fn ask_app_menu_proxy(event: DesktopUserEvent) {
    if let Some(proxy) = APP_MENU_PROXY.get().and_then(|proxy| proxy.lock().ok()) {
        let _ = proxy.send_event(event);
    }
}

#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn app_menu_target(proxy: EventLoopProxy<DesktopUserEvent>) -> cocoa::base::id {
    use cocoa::base::{id, selector};
    use objc::{
        declare::ClassDecl,
        runtime::{Class, Object, Sel},
        Message,
    };

    extern "C" fn check_for_updates(_: &Object, _: Sel, _: id) {
        ask_app_menu_proxy(DesktopUserEvent::CheckForUpdates);
    }
    extern "C" fn quit_sniper(_: &Object, _: Sel, _: id) {
        ask_app_menu_proxy(DesktopUserEvent::ShutdownSignal);
    }

    let _ = APP_MENU_PROXY.set(std::sync::Mutex::new(proxy));
    // objc's class!, sel! and msg_send! macros test a `cargo-clippy` cfg this
    // crate does not declare, so each use warns; these are the calls they wrap.
    let superclass = Class::get("NSObject").expect("NSObject is always registered");
    // install_platform_app_menu returns early once the menu exists, so the class
    // is declared once per process.
    let mut decl =
        ClassDecl::new("SniperAppMenuTarget", superclass).expect("app menu target declared once");
    // SAFETY: the functions take the receiver, the selector and the sending
    // menu item and return nothing, matching both action selectors.
    unsafe {
        decl.add_method(
            selector("checkForUpdates:"),
            check_for_updates as extern "C" fn(&Object, Sel, id),
        );
        decl.add_method(
            selector("quitSniper:"),
            quit_sniper as extern "C" fn(&Object, Sel, id),
        );
    }
    let class = decl.register();
    // SAFETY: +new returns an owned instance. It is never released: a menu item
    // does not retain its target, and the menu lasts as long as the app.
    unsafe { class.send_message(selector("new"), ()) }.expect("NSObject subclasses answer +new")
}

#[cfg(not(target_os = "macos"))]
fn install_platform_app_menu(_proxy: EventLoopProxy<DesktopUserEvent>) {}

/// tao does not mark its windows full-screen capable, so AppKit would leave the
/// View > Enter Full Screen item (and its Ctrl+Cmd+F key equivalent) disabled.
// The title bar shows the small icon and the taskbar and window switcher the large
// one. Neither is taken from the executable on its own: a window with no icon set
// gets the generic one. Both are loaded from the icon resource build.rs embeds
// (id 1), and a build without it just keeps the default.
#[cfg(windows)]
fn with_window_icons(builder: WindowBuilder) -> WindowBuilder {
    use tao::{
        dpi::PhysicalSize,
        platform::windows::{IconExtWindows, WindowBuilderExtWindows},
        window::Icon,
    };
    const ICON_RESOURCE_ID: u16 = 1;
    let icon =
        |size| Icon::from_resource(ICON_RESOURCE_ID, Some(PhysicalSize::new(size, size))).ok();
    builder
        .with_window_icon(icon(16))
        .with_taskbar_icon(icon(256))
}

#[cfg(not(windows))]
fn with_window_icons(builder: WindowBuilder) -> WindowBuilder {
    builder
}

#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn enable_window_fullscreen_support(window: &tao::window::Window) {
    use cocoa::{
        appkit::{NSWindow, NSWindowCollectionBehavior},
        base::id,
    };
    use tao::platform::macos::WindowExtMacOS;

    let ns_window = window.ns_window() as id;
    if ns_window.is_null() {
        return;
    }
    // SAFETY: ns_window is the live NSWindow tao created for this window, and
    // this runs on the main thread during window setup.
    unsafe {
        let behavior = ns_window.collectionBehavior()
            | NSWindowCollectionBehavior::NSWindowCollectionBehaviorFullScreenPrimary;
        ns_window.setCollectionBehavior_(behavior);
    }
}

#[cfg(not(target_os = "macos"))]
fn enable_window_fullscreen_support(_window: &tao::window::Window) {}

/// Drop the title drawn in the title bar. The window keeps its title — the Dock
/// menu, the Window menu and Mission Control all read it — but the app's own tab
/// bar sits directly under the traffic lights, and "Sniper" above it is a second
/// label for something already named by the window itself.
#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn hide_window_title_text(window: &tao::window::Window) {
    use cocoa::{
        appkit::{NSWindow, NSWindowTitleVisibility},
        base::id,
    };
    use tao::platform::macos::WindowExtMacOS;

    let ns_window = window.ns_window() as id;
    if ns_window.is_null() {
        return;
    }
    // SAFETY: ns_window is the live NSWindow tao created for this window, and
    // this runs on the main thread during window setup.
    unsafe {
        ns_window.setTitleVisibility_(NSWindowTitleVisibility::NSWindowTitleHidden);
    }
}

#[cfg(not(target_os = "macos"))]
fn hide_window_title_text(_window: &tao::window::Window) {}

/// Report trackpad scroll gesture boundaries to the page.
///
/// AppKit knows when the fingers land and lift; the web platform does not expose
/// it on `wheel` at all. Without this the replay swipe has to treat "the deltas
/// went quiet" as a release, which fires under the operator's hand whenever they
/// pause mid-pull. The monitor returns the event untouched — it only observes.
#[cfg(target_os = "macos")]
#[allow(deprecated, unexpected_cfgs)]
fn forward_scroll_gesture_phase(proxy: tao::event_loop::EventLoopProxy<DesktopUserEvent>) {
    use block::ConcreteBlock;
    use cocoa::{
        appkit::{NSEvent, NSEventMask, NSEventPhase},
        base::{id, nil},
    };
    use objc::{class, msg_send, sel, sel_impl};

    let handler = ConcreteBlock::new(move |event: id| -> id {
        if event != nil {
            // SAFETY: AppKit hands us a live NSScrollWheel event on the main
            // thread, and phase is a plain enum read.
            let phase = unsafe { NSEvent::phase(event) };
            if phase.contains(NSEventPhase::NSEventPhaseBegan) {
                let _ = proxy.send_event(DesktopUserEvent::ScrollGesturePhase { ended: false });
            } else if phase.contains(NSEventPhase::NSEventPhaseEnded)
                || phase.contains(NSEventPhase::NSEventPhaseCancelled)
            {
                let _ = proxy.send_event(DesktopUserEvent::ScrollGesturePhase { ended: true });
            }
        }
        event
    })
    .copy();

    // SAFETY: the block is copied to the heap and deliberately leaked with the
    // monitor, which lives as long as the process.
    unsafe {
        let _: id = msg_send![
            class!(NSEvent),
            addLocalMonitorForEventsMatchingMask: NSEventMask::NSScrollWheelMask
            handler: &*handler
        ];
    }
    std::mem::forget(handler);
}

#[cfg(not(target_os = "macos"))]
fn forward_scroll_gesture_phase(_proxy: tao::event_loop::EventLoopProxy<DesktopUserEvent>) {}

fn should_install_cli_path_on_launch(env_value: Option<&str>) -> bool {
    // Linux PATH setup belongs to the package or an explicit portable install.
    !cfg!(target_os = "linux") && truthy_env_value(env_value)
}

fn should_install_skills_on_launch(env_value: Option<&str>) -> bool {
    truthy_env_value(env_value)
}

fn truthy_env_value(env_value: Option<&str>) -> bool {
    env_value
        .map(|value| matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

/// The response Render view draws captured HTML in a sandboxed `srcdoc` frame,
/// whose load the webview reports as a navigation to `about:srcdoc`. Left to the
/// rules below it was blocked, leaving the view blank, and handed to the user's
/// browser. wry routes a subframe's navigation to the new-window handler on
/// macOS, so both handlers let it through.
fn is_render_frame_document(url: &str) -> bool {
    url == "about:srcdoc"
}

fn handle_navigation_request(url: &str, ui_origin: &str) -> bool {
    if url == "about:blank" || is_render_frame_document(url) || is_same_origin(url, ui_origin) {
        return true;
    }

    if is_blocked_desktop_navigation_scheme(url) {
        warn!(url = %url, "blocked unsafe desktop navigation");
        return false;
    }

    if let Err(error) = webbrowser::open(url) {
        error!(?error, url = %url, "failed to open external url");
    }
    false
}

fn handle_new_window_request(url: &str, ui_origin: &str) -> bool {
    if is_render_frame_document(url) {
        return true;
    }
    if url == "about:blank" || is_same_origin(url, ui_origin) {
        return false;
    }

    if is_blocked_desktop_navigation_scheme(url) {
        warn!(url = %url, "blocked unsafe desktop new-window request");
        return false;
    }

    if let Err(error) = webbrowser::open(url) {
        error!(?error, url = %url, "failed to open external url");
    }
    false
}

fn is_blocked_desktop_navigation_scheme(url: &str) -> bool {
    // Fail closed before calling OS `webbrowser::open`: only explicit http(s)
    // URLs with a host may leave the WebView; custom OS protocol handlers and
    // unparseable paths (such as UNC paths) are rejected.
    let Ok(parsed) = Url::parse(url) else {
        return true;
    };
    !matches!(parsed.scheme(), "http" | "https") || !parsed.has_host()
}

/// Where a download from the page (Render's Download) is saved. WebKit
/// suggests a bare file name, which goes to the user's Downloads under its
/// last component only, numbered if taken; WebView2 suggests a full path in
/// the download folder, which stands. No home, no download.
fn desktop_download_path(suggested: &Path, home: Option<&Path>) -> Option<PathBuf> {
    if suggested.is_absolute() {
        return Some(suggested.to_path_buf());
    }
    let home = home?;
    let downloads = home.join("Downloads");
    let dir = if downloads.is_dir() {
        downloads
    } else {
        home.to_path_buf()
    };
    let name = suggested
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("download");
    let first = dir.join(name);
    if !first.exists() {
        return Some(first);
    }
    let (stem, extension) = match name.rfind('.') {
        Some(at) if at > 0 => name.split_at(at),
        _ => (name, ""),
    };
    // ponytail: past 999 copies the last one is overwritten.
    Some(
        (1..1000)
            .map(|n| dir.join(format!("{stem} ({n}){extension}")))
            .find(|path| !path.exists())
            .unwrap_or(first),
    )
}

/// Asks where to save a download, opening at the suggested folder and name.
/// None when the person cancels.
#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn ask_download_path(suggested: &Path) -> Option<PathBuf> {
    use cocoa::{
        appkit::{NSModalResponse, NSSavePanel},
        base::{id, nil, selector, YES},
        foundation::{NSString, NSURL},
    };
    use objc::Message;

    let folder = suggested.parent()?.to_str()?;
    let name = suggested.file_name()?.to_str()?;
    // SAFETY: WebKit asks the download delegate for a destination on the main
    // thread, where AppKit runs panels, and every object here is one AppKit
    // just returned.
    let chosen = unsafe {
        let panel: id = NSSavePanel::savePanel(nil);
        panel.setCanCreateDirectories(YES);
        panel.setDirectoryURL(NSURL::fileURLWithPath_(
            nil,
            NSString::alloc(nil).init_str(folder),
        ));
        (*panel)
            .send_message::<_, ()>(
                selector("setNameFieldStringValue:"),
                (NSString::alloc(nil).init_str(name),),
            )
            .ok()?;
        if panel.runModal() != NSModalResponse::NSModalResponseOk {
            return None;
        }
        let path = panel.URL().path();
        PathBuf::from(std::ffi::CStr::from_ptr(path.UTF8String()).to_str().ok()?)
    };
    Some(chosen)
}

/// WebView2 and WebKitGTK keep their own download prompts.
#[cfg(not(target_os = "macos"))]
fn ask_download_path(suggested: &Path) -> Option<PathBuf> {
    Some(suggested.to_path_buf())
}

/// WebKit does not write over a file, also one that the person chose to replace.
/// WebView2 and WebKitGTK see to it themselves.
fn make_room_for_download(target: &Path) -> std::io::Result<()> {
    if cfg!(target_os = "macos") && target.exists() {
        std::fs::remove_file(target)?;
    }
    Ok(())
}

/// When a download ends: where it went and whether it finished. WebKit reports
/// no path, so the one the download was given stands in; with neither, the
/// person cancelled in the save panel and nothing needs saying.
fn finished_download(
    given: &mut std::collections::HashMap<String, PathBuf>,
    url: &str,
    reported: Option<PathBuf>,
    ok: bool,
) -> Option<(PathBuf, bool)> {
    let given = given.remove(url);
    reported.or(given).map(|path| (path, ok))
}

/// A saved file's path as the page shows it, the home folder written `~`.
fn display_download_path(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

fn is_same_origin(url: &str, expected_origin: &str) -> bool {
    let (Ok(url), Ok(expected)) = (Url::parse(url), Url::parse(expected_origin)) else {
        return false;
    };
    url.scheme() == expected.scheme()
        && url
            .host_str()
            .zip(expected.host_str())
            .map(|(left, right)| left.eq_ignore_ascii_case(right))
            .unwrap_or(false)
        && url.port_or_known_default() == expected.port_or_known_default()
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "macos")]
    use super::make_room_for_download;
    use super::{
        begin_desktop_teardown, block_desktop_shutdown, combine_desktop_persist_results,
        complete_desktop_shutdown, desktop_close_blocked_script, desktop_close_flush_script,
        desktop_download_path, desktop_user_event_from_ipc, display_download_path,
        finish_desktop_teardown, finished_download, handle_navigation_request,
        handle_new_window_request, is_blocked_desktop_navigation_scheme, is_same_origin,
        normalize_empty_data_dir_env, persist_desktop_session_state,
        process_path_points_to_desktop_bundle, should_install_cli_path_on_launch,
        should_install_skills_on_launch, should_request_existing_desktop_focus, AppConfig,
        AppState, DesktopUserEvent, SNIPER_DATA_DIR_ENV,
    };
    #[cfg(unix)]
    use super::{request_existing_desktop_focus_with, wait_for_desktop_shutdown_signals};
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    };

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct EnvVarGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        fn set<K: Into<std::ffi::OsString>>(key: &'static str, value: K) -> Self {
            let guard = Self {
                key,
                previous: std::env::var_os(key),
            };
            std::env::set_var(key, value.into());
            guard
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    struct AbortFlag(Arc<AtomicBool>);

    impl Drop for AbortFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    #[test]
    fn empty_sniper_data_dir_env_is_removed_before_desktop_config_loads() {
        let _guard = ENV_LOCK.lock().unwrap();
        let _data_dir_guard = EnvVarGuard::set(SNIPER_DATA_DIR_ENV, "");

        normalize_empty_data_dir_env();

        assert!(std::env::var_os(SNIPER_DATA_DIR_ENV).is_none());
    }

    #[test]
    fn existing_runtime_focus_requires_desktop_bundle_process_path() {
        assert!(process_path_points_to_desktop_bundle(Some(
            "/Applications/Sniper.app/Contents/MacOS/Sniper"
        )));
        assert!(process_path_points_to_desktop_bundle(Some(
            "/Users/test/Desktop/Sniper.app/Contents/MacOS/Sniper"
        )));
        assert!(!process_path_points_to_desktop_bundle(Some(
            "/Applications/Sniper.app/Contents/MacOS/sniper"
        )));
        assert!(!process_path_points_to_desktop_bundle(Some(
            "/Users/test/Desktop/git/Sniper/target/debug/sniper"
        )));
        assert!(!process_path_points_to_desktop_bundle(Some(
            "/Users/test/Desktop/git/Sniper/target/debug/sniper-desktop"
        )));
        assert!(!process_path_points_to_desktop_bundle(None));
    }

    #[test]
    fn existing_runtime_focus_ignores_headless_runtime_state() {
        let root = std::env::temp_dir().join(format!(
            "sniper-desktop-existing-runtime-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let mut snapshot = super::runtime_state::RuntimeStateSnapshot::new(
            "127.0.0.1:18080".parse().unwrap(),
            "127.0.0.1:23001".parse().unwrap(),
        );

        snapshot.process_path = Some("/Applications/Sniper.app/Contents/MacOS/Sniper".to_string());
        super::runtime_state::persist_runtime_state(&root, &snapshot).unwrap();
        assert!(should_request_existing_desktop_focus(&root));

        snapshot.process_path = Some("/usr/local/bin/sniper".to_string());
        super::runtime_state::persist_runtime_state(&root, &snapshot).unwrap();
        assert!(!should_request_existing_desktop_focus(&root));

        snapshot.process_path = None;
        super::runtime_state::persist_runtime_state(&root, &snapshot).unwrap();
        assert!(!should_request_existing_desktop_focus(&root));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    #[cfg(unix)]
    fn existing_runtime_focus_reports_open_command_failures() {
        assert!(request_existing_desktop_focus_with(
            std::path::Path::new("/usr/bin/true"),
            "com.sm1ee.sniper"
        ));
        assert!(!request_existing_desktop_focus_with(
            std::path::Path::new("/usr/bin/false"),
            "com.sm1ee.sniper"
        ));
        assert!(!request_existing_desktop_focus_with(
            std::path::Path::new("/sniper/missing/open"),
            "com.sm1ee.sniper"
        ));
    }

    #[test]
    fn desktop_close_flush_ipc_messages_parse_to_user_events() {
        assert_eq!(
            desktop_user_event_from_ipc("sniper:native-close-flush-ok:7"),
            Some(DesktopUserEvent::WebviewCloseFlushFinished {
                generation: 7,
                ok: true,
            })
        );
        assert_eq!(
            desktop_user_event_from_ipc("sniper:native-close-flush-error:8:conflict"),
            Some(DesktopUserEvent::WebviewCloseFlushFinished {
                generation: 8,
                ok: false,
            })
        );
        assert_eq!(
            desktop_user_event_from_ipc("sniper:quit"),
            Some(DesktopUserEvent::ShutdownSignal)
        );
        assert_eq!(desktop_user_event_from_ipc("sniper:unrelated"), None);
    }

    #[test]
    fn desktop_close_flush_script_posts_generation_scoped_ipc_messages() {
        let script = desktop_close_flush_script(42);

        assert!(script.contains("window.__sniperFlushBeforeNativeClose"));
        assert!(script.contains("sniper:native-close-flush-ok:42"));
        assert!(script.contains("sniper:native-close-flush-error:42:"));
    }

    // A quit that is refused left the window as it was, with a line in the
    // log only: Cmd+Q looked ignored.
    #[test]
    fn a_refused_quit_is_said_on_the_page() {
        // The page's own reason, when its save fails.
        assert!(desktop_close_flush_script(42).contains("window.__sniperCloseBlocked(detail)"));
        // The shell's reason, as one JavaScript string whatever it holds.
        assert_eq!(
            desktop_close_blocked_script("it's \"late\""),
            r#"window.__sniperCloseBlocked && window.__sniperCloseBlocked("it's \"late\"")"#
        );
    }

    #[test]
    fn desktop_shutdown_completion_removes_runtime_state_and_marks_done() {
        let root = std::env::temp_dir().join(format!(
            "sniper-desktop-shutdown-ok-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let runtime_state_path = super::runtime_state::runtime_state_path(&root);
        let ui_addr = "127.0.0.1:23001".parse().unwrap();
        let snapshot = super::runtime_state::RuntimeStateSnapshot::new(
            "127.0.0.1:18080".parse().unwrap(),
            ui_addr,
        );
        super::runtime_state::persist_runtime_state(&root, &snapshot).unwrap();
        let shutdown_done = std::sync::atomic::AtomicBool::new(false);

        complete_desktop_shutdown(&shutdown_done, &root, snapshot.instance_id);

        assert!(shutdown_done.load(std::sync::atomic::Ordering::Acquire));
        assert!(!runtime_state_path.exists());

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn desktop_shutdown_completion_preserves_runtime_state_from_other_owner() {
        let root = std::env::temp_dir().join(format!(
            "sniper-desktop-shutdown-other-owner-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let runtime_state_path = super::runtime_state::runtime_state_path(&root);
        let ui_addr = "127.0.0.1:23001".parse().unwrap();
        let snapshot = super::runtime_state::RuntimeStateSnapshot::new(
            "127.0.0.1:18080".parse().unwrap(),
            ui_addr,
        );
        super::runtime_state::persist_runtime_state(&root, &snapshot).unwrap();
        let shutdown_done = std::sync::atomic::AtomicBool::new(false);

        complete_desktop_shutdown(&shutdown_done, &root, uuid::Uuid::new_v4());

        assert!(shutdown_done.load(std::sync::atomic::Ordering::Acquire));
        assert!(runtime_state_path.exists());
        let loaded = super::runtime_state::load_runtime_state(&root)
            .unwrap()
            .unwrap();
        assert_eq!(loaded.ui_addr, snapshot.ui_addr);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn forced_desktop_teardown_preserves_runtime_state_when_persist_failed() {
        let root = std::env::temp_dir().join(format!(
            "sniper-desktop-shutdown-failed-persist-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let runtime_state_path = super::runtime_state::runtime_state_path(&root);
        let ui_addr = "127.0.0.1:23001".parse().unwrap();
        let snapshot = super::runtime_state::RuntimeStateSnapshot::new(
            "127.0.0.1:18080".parse().unwrap(),
            ui_addr,
        );
        super::runtime_state::persist_runtime_state(&root, &snapshot).unwrap();
        let teardown_started = std::sync::atomic::AtomicBool::new(false);
        let shutdown_done = std::sync::atomic::AtomicBool::new(false);

        assert!(begin_desktop_teardown(&teardown_started));
        finish_desktop_teardown(&shutdown_done, &root, snapshot.instance_id, false);

        assert!(teardown_started.load(std::sync::atomic::Ordering::Acquire));
        assert!(!shutdown_done.load(std::sync::atomic::Ordering::Acquire));
        assert!(runtime_state_path.exists());

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn forced_desktop_teardown_removes_runtime_state_after_persist_success() {
        let root = std::env::temp_dir().join(format!(
            "sniper-desktop-shutdown-forced-ok-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let runtime_state_path = super::runtime_state::runtime_state_path(&root);
        let ui_addr = "127.0.0.1:23001".parse().unwrap();
        let snapshot = super::runtime_state::RuntimeStateSnapshot::new(
            "127.0.0.1:18080".parse().unwrap(),
            ui_addr,
        );
        super::runtime_state::persist_runtime_state(&root, &snapshot).unwrap();
        let teardown_started = std::sync::atomic::AtomicBool::new(false);
        let shutdown_done = std::sync::atomic::AtomicBool::new(false);

        assert!(begin_desktop_teardown(&teardown_started));
        finish_desktop_teardown(&shutdown_done, &root, snapshot.instance_id, true);

        assert!(shutdown_done.load(std::sync::atomic::Ordering::Acquire));
        assert!(!runtime_state_path.exists());

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn desktop_shutdown_block_keeps_event_loop_waiting() {
        let control_flow = block_desktop_shutdown(anyhow::anyhow!("persist failed"));

        assert!(matches!(control_flow, tao::event_loop::ControlFlow::Wait));
    }

    #[test]
    fn desktop_shutdown_persist_result_reports_both_failures() {
        let error = combine_desktop_persist_results(
            Err(anyhow::anyhow!("flush failed")),
            Err(anyhow::anyhow!("active failed")),
        )
        .unwrap_err()
        .to_string();

        assert!(error.contains("flush failed"));
        assert!(error.contains("active failed"));
    }

    // These tests stop the proxy listener and bind its port again. On Linux a
    // port another test just released is handed out at once, so a parallel
    // test's ephemeral bind could take it and the rebind failed now and then
    // in CI. One at a time, the port they free is still theirs.
    static LISTENER_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn desktop_persist_blocks_on_tcp_failure_and_reopens_start_after_recovery() {
        let _listeners = LISTENER_TESTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        use sniper::tcp_capture::ListenerChange::{Start, StopAll};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let root =
            std::env::temp_dir().join(format!("sniper-desktop-tcp-retry-{}", uuid::Uuid::new_v4()));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 4096,
            data_dir: root.clone(),
        })
        .unwrap();
        let (client, server, settings, directory) = runtime.block_on(async {
            let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let settings = sniper::tcp_capture::TcpSettings {
                local_port: probe.local_addr().unwrap().port(),
                target_host: "127.0.0.1".into(),
                target_port: upstream.local_addr().unwrap().port(),
                ..Default::default()
            };
            drop(probe);
            state
                .change_tcp_listeners(Start(settings.clone()), None, None)
                .await
                .unwrap();
            let mut client = tokio::net::TcpStream::connect((
                std::net::Ipv4Addr::LOCALHOST,
                settings.local_port,
            ))
            .await
            .unwrap();
            let (mut server, _) = upstream.accept().await.unwrap();
            client.write_all(b"saved-later").await.unwrap();
            let mut bytes = [0; 11];
            server.read_exact(&mut bytes).await.unwrap();
            let session = state.session().await;
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while session.tcp_capture.summaries().await[0].client_bytes != 11 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            (
                client,
                server,
                settings,
                session.storage_dir().join("tcp-history"),
            )
        });
        let held = directory.with_extension("held");
        std::fs::rename(&directory, &held).unwrap();
        std::fs::write(&directory, b"storage unavailable").unwrap();
        let error = persist_desktop_session_state(&runtime, &state).unwrap_err();
        assert!(error.is::<sniper::tcp_capture::TcpPersistenceError>());
        std::fs::remove_file(&directory).unwrap();
        std::fs::rename(&held, &directory).unwrap();
        runtime.block_on(async {
            state
                .change_tcp_listeners(StopAll, None, None)
                .await
                .unwrap();
            // A blocked close must not leave the continuing desktop in shutdown.
            state
                .change_tcp_listeners(Start(settings), None, None)
                .await
                .unwrap();
            state
                .change_tcp_listeners(StopAll, None, None)
                .await
                .unwrap();
            assert!(state.session().await.tcp_capture.summaries().await[0].durable);
        });
        drop((client, server));
        std::fs::remove_dir_all(root).unwrap();
    }

    // A quit that a failed save stops leaves Sniper running, and it must run
    // as before. The attempt had already stopped the proxy listener, and
    // nothing brought it back.
    #[test]
    fn a_quit_stopped_by_a_failed_save_brings_the_proxy_listener_back() {
        let _listeners = LISTENER_TESTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let root = std::env::temp_dir().join(format!(
            "sniper-desktop-quit-stopped-{}",
            uuid::Uuid::new_v4()
        ));
        let state = Arc::new(
            AppState::new(AppConfig {
                proxy_addr: "127.0.0.1:0".parse().unwrap(),
                ui_addr: "127.0.0.1:0".parse().unwrap(),
                max_entries: 32,
                max_transaction_entries: 32,
                body_preview_bytes: 4096,
                data_dir: root.clone(),
            })
            .unwrap(),
        );
        let (proxy_addr, session_dir) = runtime.block_on(async {
            let start = state.get_active_proxy_addr().await;
            sniper::proxy::rebind_proxy(state.clone(), start)
                .await
                .unwrap();
            (
                state.get_active_proxy_addr().await,
                state.session().await.storage_dir().to_path_buf(),
            )
        });
        // The active session cannot be saved.
        let held = session_dir.with_extension("held");
        std::fs::rename(&session_dir, &held).unwrap();
        std::fs::write(&session_dir, b"storage unavailable").unwrap();

        persist_desktop_session_state(&runtime, &state).unwrap_err();

        assert!(state.is_proxy_online());
        runtime.block_on(async {
            tokio::net::TcpStream::connect(proxy_addr)
                .await
                .expect("the proxy listener answers again after the quit was stopped");
            state.abort_proxy_task().await;
        });
        let _ = std::fs::remove_dir_all(root);
    }

    // A child process started just before the quit stopped the listeners
    // holds a copy of each until it runs its program, as a Linux
    // `posix_spawn` does for a moment, and the copy still answers on the
    // port. The quit tried each port once, found it taken, and left the proxy
    // offline: the test above failed on Linux beside the one that runs `open`.
    #[test]
    #[cfg(unix)]
    fn a_quit_stopped_by_a_failed_save_brings_back_listeners_a_child_still_holds() {
        use std::io::{Read, Write};
        use std::os::unix::process::CommandExt;

        let _listeners = LISTENER_TESTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let root =
            std::env::temp_dir().join(format!("sniper-desktop-quit-held-{}", uuid::Uuid::new_v4()));
        let state = Arc::new(
            AppState::new(AppConfig {
                proxy_addr: "127.0.0.1:0".parse().unwrap(),
                ui_addr: "127.0.0.1:0".parse().unwrap(),
                max_entries: 32,
                max_transaction_entries: 32,
                body_preview_bytes: 4096,
                data_dir: root.clone(),
            })
            .unwrap(),
        );
        let (proxy_addr, session_dir, agent, opened) = runtime.block_on(async {
            let start = state.get_active_proxy_addr().await;
            sniper::proxy::rebind_proxy(state.clone(), start)
                .await
                .unwrap();
            let agent = state
                .create_inactive_session(Some("agent".to_string()))
                .await
                .unwrap()
                .id;
            let opened = state.open_session_port(agent).await.unwrap();
            (
                state.get_active_proxy_addr().await,
                state.session().await.storage_dir().to_path_buf(),
                agent,
                opened,
            )
        });
        let held = session_dir.with_extension("held");
        std::fs::rename(&session_dir, &held).unwrap();
        std::fs::write(&session_dir, b"storage unavailable").unwrap();

        // The child says when it exists, then waits before its exec.
        let (forked, mut told) = std::os::unix::net::UnixStream::pair().unwrap();
        let child = std::thread::spawn(move || {
            let mut command = std::process::Command::new("/usr/bin/true");
            // SAFETY: the closure runs in the forked child, where it only
            // writes to a socket and sleeps.
            unsafe {
                command.pre_exec(move || {
                    (&forked).write_all(&[1])?;
                    std::thread::sleep(std::time::Duration::from_millis(150));
                    Ok(())
                });
            }
            command.status()
        });
        told.read_exact(&mut [0]).unwrap();

        persist_desktop_session_state(&runtime, &state).unwrap_err();

        assert!(state.is_proxy_online());
        assert_eq!(state.session_port_status(agent), opened);
        assert!(child.join().unwrap().unwrap().success());
        runtime.block_on(async {
            tokio::net::TcpStream::connect(proxy_addr)
                .await
                .expect("the proxy listener answers again after the quit was stopped");
            state.close_session_port(agent).await.unwrap();
            state.abort_proxy_task().await;
        });
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn desktop_persist_aborts_proxy_task_before_returning_success() {
        let _listeners = LISTENER_TESTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let root = std::env::temp_dir().join(format!(
            "sniper-desktop-persist-stops-proxy-{}",
            uuid::Uuid::new_v4()
        ));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 4096,
            data_dir: root.clone(),
        })
        .unwrap();
        let dropped = Arc::new(AtomicBool::new(false));
        let guard = AbortFlag(Arc::clone(&dropped));
        let handle = runtime.spawn(async move {
            let _guard = guard;
            std::future::pending::<()>().await;
        });
        runtime.block_on(state.set_proxy_task(handle));

        persist_desktop_session_state(&runtime, &state).unwrap();

        assert!(dropped.load(Ordering::Acquire));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    #[cfg(not(target_os = "linux"))]
    fn cli_path_install_requires_explicit_launch_opt_in() {
        assert!(!should_install_cli_path_on_launch(None));
        assert!(!should_install_cli_path_on_launch(Some("")));
        assert!(!should_install_cli_path_on_launch(Some("0")));
        assert!(should_install_cli_path_on_launch(Some("1")));
        assert!(should_install_cli_path_on_launch(Some("true")));
        assert!(should_install_cli_path_on_launch(Some("YES")));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn linux_never_installs_cli_path_on_launch() {
        for value in [
            None,
            Some(""),
            Some("0"),
            Some("1"),
            Some("true"),
            Some("YES"),
        ] {
            assert!(!should_install_cli_path_on_launch(value));
        }
    }

    #[test]
    fn agent_skill_install_requires_explicit_launch_opt_in() {
        assert!(!should_install_skills_on_launch(None));
        assert!(!should_install_skills_on_launch(Some("")));
        assert!(!should_install_skills_on_launch(Some("0")));
        assert!(should_install_skills_on_launch(Some("1")));
        assert!(should_install_skills_on_launch(Some("true")));
        assert!(should_install_skills_on_launch(Some("YES")));
    }

    #[test]
    fn navigation_origin_check_does_not_allow_prefix_collisions() {
        assert!(is_same_origin(
            "http://127.0.0.1:3000/dashboard",
            "http://127.0.0.1:3000",
        ));
        assert!(!is_same_origin(
            "http://127.0.0.1:30000/dashboard",
            "http://127.0.0.1:3000",
        ));
        assert!(!is_same_origin(
            "http://127.0.0.1.evil.test:3000/dashboard",
            "http://127.0.0.1:3000",
        ));
        assert!(is_same_origin(
            "http://[::1]:3000/dashboard",
            "http://[::1]:3000",
        ));
    }

    #[test]
    fn a_download_lands_in_downloads_under_its_own_name_only() {
        let home = std::env::temp_dir().join(format!("sniper-download-{}", uuid::Uuid::new_v4()));
        let downloads = home.join("Downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        let place = |suggested: &str| desktop_download_path(Path::new(suggested), Some(&home));
        assert_eq!(place("report.pdf"), Some(downloads.join("report.pdf")));
        std::fs::write(downloads.join("report.pdf"), b"").unwrap();
        assert_eq!(place("report.pdf"), Some(downloads.join("report (1).pdf")));
        assert_eq!(place("../../evil.sh"), Some(downloads.join("evil.sh")));
        assert_eq!(place(""), Some(downloads.join("download")));
        // WebView2 suggests a full path in the user's download folder.
        let absolute = home.join("elsewhere").join("x.bin");
        assert_eq!(
            desktop_download_path(&absolute, Some(&home)),
            Some(absolute.clone())
        );
        assert_eq!(desktop_download_path(Path::new("x.bin"), None), None);
        let _ = std::fs::remove_dir_all(home);
    }

    // A folder stands for any file that cannot be removed, such as a locked one.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_file_that_cannot_be_replaced_is_not_taken_for_a_cancel() {
        let target = std::env::temp_dir().join(format!("sniper-download-{}", uuid::Uuid::new_v4()));
        make_room_for_download(&target).unwrap();
        std::fs::write(&target, "old").unwrap();
        make_room_for_download(&target).unwrap();
        assert!(!target.exists());
        std::fs::create_dir(&target).unwrap();
        assert!(make_room_for_download(&target).is_err());
        let mut pending = HashMap::from([("blob:one".to_string(), target.clone())]);
        assert_eq!(
            finished_download(&mut pending, "blob:one", None, false),
            Some((target.clone(), false))
        );
        let _ = std::fs::remove_dir(target);
    }

    // The task took one signal and ended, so after one refused quit SIGTERM
    // and Ctrl-C did nothing.
    #[cfg(unix)]
    #[tokio::test]
    async fn every_signal_asks_for_a_quit() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Before any is sent: without it the first would end the test program.
        let _taken =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
        let asked = Arc::new(AtomicUsize::new(0));
        let waiting = tokio::spawn(wait_for_desktop_shutdown_signals({
            let asked = asked.clone();
            move || {
                asked.fetch_add(1, Ordering::SeqCst);
                true
            }
        }));
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            while asked.load(Ordering::SeqCst) < 3 {
                // SAFETY: raise takes a signal number; tokio handles this one.
                unsafe { libc::raise(libc::SIGTERM) };
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("a later signal is heard too");
        waiting.abort();
    }

    #[test]
    fn a_finished_download_says_where_it_went_and_a_cancel_says_nothing() {
        let saved = PathBuf::from("/Users/someone/Downloads/report.pdf");
        let mut pending = HashMap::from([("blob:one".to_string(), saved.clone())]);
        // WebKit reports no path when a download ends; the one chosen is kept.
        assert_eq!(
            finished_download(&mut pending, "blob:one", None, true),
            Some((saved.clone(), true))
        );
        assert!(pending.is_empty());
        assert_eq!(
            finished_download(&mut pending, "blob:two", None, false),
            None,
            "cancelled in the save panel"
        );
        let home = Path::new("/Users/someone");
        assert_eq!(
            display_download_path(&saved, Some(home)),
            "~/Downloads/report.pdf"
        );
        assert_eq!(
            display_download_path(Path::new("/Volumes/USB/report.pdf"), Some(home)),
            "/Volumes/USB/report.pdf"
        );
    }

    #[test]
    fn navigation_handler_blocks_unsafe_internal_schemes() {
        assert!(is_blocked_desktop_navigation_scheme("data:text/html,pwn"));
        assert!(is_blocked_desktop_navigation_scheme("javascript:alert(1)"));
        assert!(is_blocked_desktop_navigation_scheme("file:///etc/passwd"));

        assert!(!handle_navigation_request(
            "data:text/html,pwn",
            "http://127.0.0.1:3000",
        ));
    }

    #[test]
    fn the_render_frame_loads_in_place_instead_of_opening_a_browser() {
        // Returning before the external-open branch is what keeps it in the app.
        assert!(handle_navigation_request(
            "about:srcdoc",
            "http://127.0.0.1:3000"
        ));
        assert!(handle_new_window_request(
            "about:srcdoc",
            "http://127.0.0.1:3000"
        ));
    }

    #[test]
    fn new_window_handler_blocks_unsafe_internal_schemes() {
        assert!(!handle_new_window_request(
            "file:///etc/passwd",
            "http://127.0.0.1:3000",
        ));
        assert!(!handle_new_window_request(
            "javascript:alert(1)",
            "http://127.0.0.1:3000",
        ));
        assert!(!handle_new_window_request(
            "http://127.0.0.1:3000/popup",
            "http://127.0.0.1:3000",
        ));
    }

    #[test]
    fn desktop_navigation_scheme_allowlist_is_fail_closed() {
        assert!(!is_blocked_desktop_navigation_scheme(
            "https://example.com/a"
        ));
        assert!(!is_blocked_desktop_navigation_scheme("http://example.com"));
        for blocked in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,<h1>x</h1>",
            "smb://example.com/share",
            "ssh://example.com",
            "tel:+15550100",
            "ws://example.com/socket",
            "custom-app://open",
            "about:blank",
            "http://",
            "https://",
            "not a url",
        ] {
            assert!(
                is_blocked_desktop_navigation_scheme(blocked),
                "{blocked} must be blocked"
            );
        }
    }
}
