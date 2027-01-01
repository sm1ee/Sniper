#![allow(clippy::too_many_arguments)]

pub mod access;
pub mod agent;
pub mod api;
mod as_written;
pub mod at_once;
pub mod browser;
pub mod certificate;
pub mod cli_path;
pub mod config;
pub mod event_log;
mod export_har;
pub mod fuzzer;
pub mod graphql;
pub mod history_retention;
pub mod history_selection;
mod import;
pub mod intercept;
pub mod match_replace;
pub mod model;
pub mod not_called;
pub mod oast;
pub mod platform;
pub mod proxy;
pub mod recheck;
pub mod recon;
pub mod recon_sources;
mod report;
pub mod response_changes;
pub mod runtime;
pub mod runtime_state;
pub mod saved_contract;
pub mod saved_data;
#[cfg(test)]
mod saved_http_tab_tests;
pub mod saved_operations;
pub mod scanner;
pub mod scope;
pub mod script;
pub mod sequence;
pub mod service_map;
pub mod service_map_auth;
pub mod service_map_body;
pub mod service_map_clients;
pub mod service_map_flow;
pub mod service_map_html;
mod service_map_html_parser;
pub mod service_map_libraries;
mod service_map_link_parser;
pub mod service_map_links;
pub mod service_map_openapi;
pub mod service_map_packet;
pub mod service_map_parameters;
mod service_map_parts;
pub mod service_map_peer_matches;
pub mod service_map_servers;
pub mod service_map_technology;
pub mod session;
pub mod session_ports;
pub mod sign_ins;
pub mod skill_status;
pub mod skills;
pub mod source_maps;
pub mod special_host;
pub mod state;
pub mod store;
pub mod target;
pub mod tcp_capture;
pub mod templates;
pub mod ui_settings;
pub mod unread;
pub mod upstream_peer_settings;
pub mod upstream_proxy;
pub mod vulndata;
pub mod websocket;
pub mod workspace;
mod ws_pings;
pub mod ws_replay;
pub mod ws_tls;

use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result};
use config::AppConfig;
use state::AppState;
use tracing::{error, info, warn};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

pub async fn run() -> Result<()> {
    let config = AppConfig::from_env()?;
    run_with_config(config).await
}

pub async fn run_with_config(config: AppConfig) -> Result<()> {
    let Some(_runtime_owner_lock) =
        runtime_state::try_acquire_runtime_owner_lock(&config.data_dir)?
    else {
        anyhow::bail!(
            "another Sniper runtime is already using data dir {}; use a different SNIPER_DATA_DIR or stop the existing process",
            config.data_dir.display()
        );
    };
    let state = Arc::new(AppState::new(config.clone())?);
    let oast_task = oast::start_oast_poller_for_state(state.clone());
    tokio::spawn(templates::library::run_daily_update(
        state.templates.clone(),
    ));
    tokio::spawn(vulndata::run_daily_update(state.vulndata.clone()));
    tokio::spawn(state::run_unused_session_checks(state.clone()));

    info!(
        proxy_addr = %config.proxy_addr,
        ui_addr = %config.ui_addr,
        max_entries = config.max_entries,
        max_transaction_entries = config.max_transaction_entries,
        body_preview_bytes = config.body_preview_bytes,
        data_dir = %config.data_dir.display(),
        "starting sniper"
    );

    match proxy::run_proxy_listener(state.clone()).await {
        Ok(listener) => {
            let proxy_addr = listener
                .local_addr()
                .context("failed to read bound proxy address")?;
            state.set_active_proxy_addr(proxy_addr).await;
            state.claim_main_listener_port().await;
            let proxy_generation = state.mark_proxy_listener_online();
            state
                .log_info(
                    "runtime",
                    "Started",
                    format!("Proxy at {}, UI at {}", proxy_addr, config.ui_addr),
                )
                .await;

            let proxy_state = state.clone();
            let offline_state = state.clone();
            let proxy_task = tokio::spawn(async move {
                if let Err(e) = proxy::serve_proxy(listener, proxy_state).await {
                    error!(?e, "proxy task stopped");
                    proxy::mark_proxy_offline_after_task_exit(
                        &offline_state,
                        proxy_addr,
                        proxy_generation,
                        "after initial proxy task stopped",
                    )
                    .await;
                }
            });
            state.set_proxy_task(proxy_task).await;

            let tcp_state = state.clone();
            tokio::spawn(async move { tcp_state.start_saved_tcp_listeners().await });

            let api_result = run_api_until_shutdown(state.clone()).await;
            let shutdown_result = shutdown_headless_runtime(&state, oast_task).await;
            combine_api_and_shutdown_results(api_result, shutdown_result)
        }
        Err(bind_error) => {
            warn!(%bind_error, "proxy listener failed to bind — starting UI only");
            // Something else has the port: its address is not Sniper's.
            state.set_proxy_online(false);
            state
                .log_error(
                    "runtime",
                    "Proxy listener failed",
                    format!(
                        "Could not bind proxy to {}: {}. The UI is available but proxy capture is offline.",
                        config.proxy_addr, bind_error
                    ),
                    "capture-settings",
                )
                .await;

            let tcp_state = state.clone();
            tokio::spawn(async move { tcp_state.start_saved_tcp_listeners().await });

            let api_result = run_api_until_shutdown(state.clone()).await;
            let shutdown_result = shutdown_headless_runtime(&state, oast_task).await;
            combine_api_and_shutdown_results(api_result, shutdown_result)
        }
    }
}

fn combine_api_and_shutdown_results(
    api_result: Result<()>,
    shutdown_result: Result<()>,
) -> Result<()> {
    match (api_result, shutdown_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
        (Err(api_error), Err(shutdown_error)) => {
            Err(api_error.context(format!("headless shutdown also failed: {shutdown_error:#}")))
        }
    }
}

async fn run_api_until_shutdown(state: Arc<AppState>) -> Result<()> {
    let api = api::run_api(state.clone());
    tokio::pin!(api);
    tokio::select! {
        result = &mut api => return result,
        () = wait_for_shutdown_signal() => {}
    }
    // Keep the API available for inspecting retained captures while storage is
    // unavailable. The shutdown admission gate rejects new TCP starts.
    tokio::select! {
        result = &mut api => result,
        () = wait_for_tcp_capture_persistence(&state) => Ok(())
    }
}

async fn wait_for_tcp_capture_persistence(state: &AppState) {
    let mut reported = false;
    loop {
        match state.stop_tcp_captures_for_shutdown().await {
            Ok(()) => return,
            Err(error) => {
                if !reported {
                    warn!(%error, "shutdown blocked; retaining TCP captures and retrying storage every second");
                    reported = true;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        let mut terminate =
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                Ok(signal) => Some(signal),
                Err(error) => {
                    warn!(?error, "failed to listen for SIGTERM");
                    None
                }
            };
        tokio::select! {
            signal = tokio::signal::ctrl_c() => {
                if let Err(error) = signal {
                    warn!(?error, "failed to listen for shutdown signal");
                } else {
                    info!("shutdown signal received");
                }
            }
            _ = async {
                if let Some(signal) = &mut terminate {
                    signal.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                info!("termination signal received");
            }
        }
    }
    #[cfg(not(unix))]
    {
        match tokio::signal::ctrl_c().await {
            Ok(()) => info!("shutdown signal received"),
            Err(error) => warn!(?error, "failed to listen for shutdown signal"),
        }
    }
}

async fn shutdown_headless_runtime(
    state: &AppState,
    oast_task: tokio::task::JoinHandle<()>,
) -> Result<()> {
    // Also covers API-server failure instead of an explicit shutdown signal.
    wait_for_tcp_capture_persistence(state).await;
    state.stop_background_jobs().await?;
    oast_task.abort();
    if let Err(error) = oast_task.await {
        if !error.is_cancelled() {
            warn!(
                ?error,
                "OAST poller stopped with an error during headless shutdown"
            );
        }
    }
    state.ws_replay.disconnect_all().await;
    let relay_result = proxy::close_live_websocket_relays(
        state,
        "Sniper headless shutdown closed the live WebSocket relay.",
    )
    .await
    .context("failed to persist closed live WebSocket relays before headless shutdown");
    state.stop_proxy_listeners().await;
    proxy::drain_proxy_connections(Duration::from_secs(1)).await;
    // Any CONNECT or passthrough tunnel accepted before the proxy stopped
    // finishes persisting its TCP history record here before process exit.
    if let Err(error) = state.stop_tcp_captures_for_shutdown().await {
        warn!(%error, "late TCP tunnel persistence failed during headless shutdown");
    }
    let flush_result = proxy::flush_pending_session_persists(state)
        .await
        .context("failed to flush pending session snapshots before headless shutdown");
    let active_result = state
        .persist_active_session()
        .await
        .map(|_| ())
        .context("failed to persist active session before headless shutdown");
    let active_result = active_result.and(state.persist_other_loaded_sessions().await);
    if let Err(error) = combine_api_and_shutdown_results(flush_result, active_result) {
        warn!(
            ?error,
            "leaving runtime state after failed headless session persistence"
        );
        return Err(error);
    }
    if let Err(error) = relay_result {
        warn!(
            ?error,
            "leaving runtime state after failed live WebSocket relay persistence"
        );
        return Err(error);
    }
    match runtime_state::remove_runtime_state_if_owner(
        &state.config.data_dir,
        state.runtime_instance_id,
    ) {
        Ok(true) => {}
        Ok(false) => {
            warn!("runtime state was replaced before headless shutdown; leaving it intact")
        }
        Err(error) => warn!(
            ?error,
            "failed to remove runtime state during headless shutdown"
        ),
    }
    Ok(())
}

pub fn init_tracing() {
    static INIT: std::sync::Once = std::sync::Once::new();

    INIT.call_once(|| {
        tracing_subscriber::registry()
            .with(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| "sniper=info,tower_http=warn".into()),
            )
            .with(tracing_subscriber::fmt::layer())
            .init();
    });
}
