use std::{
    collections::BTreeMap,
    collections::{HashMap, HashSet},
    convert::Infallible,
    future::Future,
    net::{IpAddr, SocketAddr},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, LazyLock, Mutex,
    },
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context, Result};
use axum::body::Body;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use bytes::{Bytes, BytesMut};
use chrono::Utc;
use futures_util::{
    future::{AbortHandle, Abortable},
    FutureExt, Sink, SinkExt, Stream, StreamExt, TryStreamExt,
};
use http::{
    header::{
        HeaderMap, HeaderName, HeaderValue, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, COOKIE, HOST,
        PROXY_AUTHENTICATE, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_EXTENSIONS, SEC_WEBSOCKET_KEY,
        SEC_WEBSOCKET_PROTOCOL, SEC_WEBSOCKET_VERSION, TE, TRAILER, TRANSFER_ENCODING, UPGRADE,
        WWW_AUTHENTICATE,
    },
    request::Parts,
    uri::Authority,
    Method, Request, Response, StatusCode, Uri, Version,
};
use http_body_util::{BodyExt, BodyStream, StreamBody};
use hyper::{
    body::{Body as _, Frame, Incoming, SizeHint},
    ext::ReasonPhrase,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto::Builder as AutoBuilder,
};
use reqwest::{redirect::Policy, Client};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::{
    tungstenite::{
        error::ProtocolError,
        handshake::{client::Response as HandshakeResponse, derive_accept_key, machine::TryParse},
        protocol::{
            frame::{coding::CloseCode, CloseFrame},
            Message as WebSocketMessage, Role,
        },
        Error as TungsteniteError,
    },
    MaybeTlsStream, WebSocketStream,
};
use tracing::{info, warn};
use uuid::Uuid;

use crate::{
    as_written::{self, AsWritten},
    event_log::{count_of, EventLevel},
    intercept::{
        InterceptRecord, InterceptResolution, LetGo, ResponseInterceptRecord,
        ResponseInterceptResolution, MAX_INTERCEPT_QUEUE_ENTRIES,
    },
    match_replace::{self, MatchReplaceRule, UsedIn},
    model::{
        decode_content_encoding, places_in, BodyEncoding, EditableRequest, EditableResponse,
        HeaderRecord, MessageRecord, ObservedSocketPeer, ObservedSocketPeerRoute, OriginalRequest,
        RequestTargetOverride, TransactionRecord, WebSocketFrameDirection, WebSocketFrameKind,
        WebSocketFrameRecord, WebSocketSessionRecord, CUT_OFF_NOTE,
    },
    runtime_state::{self, RuntimeStateSnapshot},
    session::SessionContext,
    special_host,
    state::AppState,
    tcp_capture::{Io, TcpSource},
    unread::{shown_host, UnreadReason, UnreadTls},
    upstream_proxy::UpstreamProxyRouteSnapshot,
};

const REPLAY_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a request Sniper sends for the operator may take: to connect, to
/// stay silent while the response is awaited or read, and in all.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RequestTimeouts {
    pub connect: Duration,
    pub idle: Duration,
    pub total: Duration,
}

impl RequestTimeouts {
    fn apply(self, builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        builder
            .connect_timeout(self.connect)
            .read_timeout(self.idle)
            .timeout(self.total)
    }
}

/// Replay and Fuzzer. Silence is timed, not the whole exchange, so a large
/// body still arriving is not cut off. Two minutes outlasts the gateways in
/// front of most services (nginx and AWS ALB give up at 60 s, Cloudflare at
/// 100 s), so their own 504 reaches the operator first, and leaves room for a
/// time-based payload. Five minutes ends a response that trickles in forever.
pub(crate) const REPLAY_TIMEOUTS: RequestTimeouts = RequestTimeouts {
    connect: REPLAY_CONNECT_TIMEOUT,
    idle: Duration::from_secs(120),
    total: Duration::from_secs(300),
};
/// Check access sends each request several times, and nobody waits for one of
/// them: a slow page would hold up the whole check for minutes.
const ACCESS_TIMEOUTS: RequestTimeouts = RequestTimeouts {
    connect: REPLAY_CONNECT_TIMEOUT,
    idle: Duration::from_secs(if cfg!(test) { 2 } else { 30 }),
    total: Duration::from_secs(60),
};
const PROXY_ACCEPT_RETRY_INITIAL_DELAY: Duration = Duration::from_millis(50);
const PROXY_ACCEPT_RETRY_MAX_DELAY: Duration = Duration::from_secs(1);
const WEBSOCKET_CAPTURE_PREVIEW_BYTES: usize = 64 * 1024;

type ProxyClient = Client;
const MAX_PROXY_REQUEST_BODY_BYTES: usize = 64 * 1024 * 1024;
const MAX_PROXY_BUFFERED_RESPONSE_BODY_BYTES: usize = 64 * 1024 * 1024;

struct UpstreamResponse {
    status: StatusCode,
    reason: Option<ReasonPhrase>,
    headers: HeaderMap,
    body: Bytes,
    /// `body` is only what came of it.
    cut_off: bool,
    trailers: HeaderMap,
}

impl UpstreamResponse {
    /// As the client gets it: whole, or what came and then a broken connection.
    fn for_client(self, request_method: &str) -> Response<Body> {
        let answer = if self.cut_off {
            // Nothing else tells an HTTP/1.0 client that some is missing. A
            // rule that changed the body left its own size there.
            let length = self.headers.get(CONTENT_LENGTH);
            let length = length.and_then(|length| length.to_str().ok()?.trim().parse().ok());
            let length = length.filter(|length| *length > self.body.len() as u64);
            let body = cut_off_body(self.body);
            rebuild_streaming_response(self.headers, self.status, body, length, request_method)
        } else {
            rebuild_response(self.headers, self.status, self.body, request_method)
        };
        with_reason(answer, self.reason)
    }
}

struct ExecutedExchange {
    record: TransactionRecord,
    response: std::result::Result<UpstreamResponse, UpstreamError>,
}

/// Explicit caller provenance keeps Replay and WebSocket HTTP fallbacks out of
/// passive capture even though they use the same buffered executor.
enum SocketPeerCapture {
    Disabled,
    ForwardedHttp(UpstreamProxyRouteSnapshot),
}

struct FrozenSocketPeerCapture {
    eligible: bool,
    route: Option<UpstreamProxyRouteSnapshot>,
}

impl SocketPeerCapture {
    async fn freeze(self, session: &SessionContext) -> FrozenSocketPeerCapture {
        match self {
            Self::Disabled => FrozenSocketPeerCapture {
                eligible: false,
                route: None,
            },
            Self::ForwardedHttp(route) => FrozenSocketPeerCapture {
                eligible: session.upstream_peer_capture_eligible().await,
                route: Some(route),
            },
        }
    }
}

impl FrozenSocketPeerCapture {
    fn use_attempt(&mut self, route: UpstreamProxyRouteSnapshot) {
        // A fallback can build a client from newer proxy settings; eligibility
        // still belongs to the first attempt and is never sampled again.
        self.route = Some(route);
    }

    fn observe_response(&self, response: &reqwest::Response) -> Option<ObservedSocketPeer> {
        self.eligible.then(|| {
            ObservedSocketPeer::from_remote_addr(
                Utc::now(),
                self.route
                    .as_ref()
                    .map_or(ObservedSocketPeerRoute::Unknown, |route| {
                        route.route_for(response.url())
                    }),
                response.remote_addr(),
            )
        })
    }
}

/// A connection that a client made to the proxy.
struct ClientConnection {
    /// For the records its requests make.
    address: IpAddr,
    /// Its own connections, over HTTP/2 or to hosts that sign one in. They end
    /// with it.
    clients: Mutex<HashMap<ProxyClientCacheKey, ProxyClient>>,
}

tokio::task_local! {
    /// The client connection this task serves. Set once per accepted
    /// connection, and carried into the tunnel, MITM and WebSocket work that
    /// connection starts.
    static CLIENT_CONNECTION: Arc<ClientConnection>;
    /// What becomes of the client's request that this task answers if the
    /// client leaves now.
    static IF_CUT: Arc<Mutex<IfCut>>;
    /// How long the scan whose request this task sends waits for the answer.
    static SCAN_WAIT: Arc<ScanWait>;
}

struct ScanWait {
    limit: Duration,
    until: tokio::time::Instant,
    head_came: AtomicBool,
}

fn current_client_address() -> Option<IpAddr> {
    CLIENT_CONNECTION.try_with(|client| client.address).ok()
}

/// Gives a record the address of the client this task serves, unless it
/// already carries one.
fn with_client_address(mut record: TransactionRecord) -> TransactionRecord {
    if record.client_address.is_none() {
        record.client_address = current_client_address();
    }
    record
}

struct StreamedRecordContext {
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    _session_owner: ActiveProxySessionGuard,
    persist_generation: u64,
    record_id: Option<Uuid>,
    _record_protection: Option<crate::store::InProgressTransactionGuard>,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    method: String,
    scheme: String,
    host: String,
    path: String,
    status: StatusCode,
    request_capture: MessageRecord,
    /// The headers of a request whose body still comes, and what came of it.
    live_request: Option<(HeaderMap, Heard)>,
    response_headers: HeaderMap,
    response_trailers: HeaderMap,
    /// As the server sent them, when a rule changed them.
    original_response_headers: Option<HeaderMap>,
    notes: Vec<String>,
    original_request_capture: Option<OriginalRequest>,
    request_version: Option<Version>,
    response_version: Version,
    observed_socket_peer: Option<ObservedSocketPeer>,
    /// Kept here because the body completes in a task of its own.
    client_address: Option<IpAddr>,
    max_preview: usize,
    request_color: Option<String>,
    response_rules: Vec<MatchReplaceRule>,
}

struct UpstreamError {
    status: StatusCode,
    message: String,
}

fn with_record_http_versions(
    mut record: TransactionRecord,
    request_version: Option<Version>,
    response_version: Option<Version>,
) -> TransactionRecord {
    if let Some(version) = request_version {
        record = record.with_request_http_version(version);
    }
    if let Some(version) = response_version {
        record = record.with_response_http_version(version);
    }
    record
}

pub async fn run_proxy_listener(state: Arc<AppState>) -> Result<TcpListener> {
    let listener = bind_proxy_listener(state.config.proxy_addr)
        .await
        .with_context(|| {
            format!(
                "failed to bind proxy listener to {}",
                state.config.proxy_addr
            )
        })?;

    info!(proxy_addr = %listener.local_addr()?, "proxy listener ready");
    Ok(listener)
}

/// Binds a proxy listener that nothing else answers on. `SO_REUSEADDR` is
/// used only for a port that is waiting out its last connections, so a
/// listener that was just closed starts again at once; see
/// `session_ports::bind_exclusive` for what the option did before.
pub async fn bind_proxy_listener(addr: SocketAddr) -> std::io::Result<TcpListener> {
    crate::session_ports::bind_exclusive(addr).await
}

/// `bind_proxy_listener` for a port that may have been the listener's a
/// moment ago, tried again for a while. macOS may not release such a port at
/// once, and a child process started just before the old listener closed
/// holds a copy of it until it runs its program, as a Linux `posix_spawn`
/// does for a moment; the copy answers on the port until then.
async fn bind_proxy_listener_again(addr: SocketAddr) -> std::io::Result<TcpListener> {
    let mut tries = 1;
    loop {
        match bind_proxy_listener(addr).await {
            Err(_) if tries < 10 => {
                tries += 1;
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            result => return result,
        }
    }
}

/// Try to rebind the proxy listener to a new address at runtime.
/// On success: aborts old proxy task, spawns new one, updates active_proxy_addr.
/// On failure: the old listener goes on, or is restored where it had to stop
/// first; returns the error message.
pub async fn rebind_proxy(
    state: Arc<AppState>,
    new_addr: std::net::SocketAddr,
) -> std::result::Result<(), String> {
    let _rebind_guard = state.proxy_rebind_lock.lock().await;
    rebind_proxy_locked(Arc::clone(&state), new_addr).await
}

/// Rebind the proxy listener while the caller already holds `proxy_rebind_lock`.
pub async fn rebind_proxy_locked(
    state: Arc<AppState>,
    new_addr: std::net::SocketAddr,
) -> std::result::Result<(), String> {
    let current = state.get_active_proxy_addr().await;
    if current == new_addr {
        if !state.is_proxy_online() {
            return restart_proxy_listener_on_current_addr(Arc::clone(&state), new_addr).await;
        }
        return Ok(());
    }
    // A client left pointing at a session's number must reach that session
    // or nothing, never the main listener and whichever session it records.
    if state.own_listeners().keeps(new_addr.port()) {
        return Err(format!(
            "Port {} is kept for a session's own proxy port. Choose another port.",
            new_addr.port()
        ));
    }

    // Only what the main listener carries moves with it: its connections and
    // the work of the session it records into. A session port keeps its own.
    // The activation lock keeps that session the same until the drain is
    // done: were it to change, and the session it was to get a port
    // meanwhile, the drain would cut that port's tunnels.
    let _activation_guard = state.hold_session_activation().await;
    let default_session = state.sessions.active_session_id();
    // The guards know the new address before anything listens there, as for
    // a session port: a connection the old listener accepted lives until the
    // drain below, and must not reach the new one through it as a local
    // client. Kept until the address is the main listener's.
    let announced = state.own_listeners().announce(new_addr);
    // Another port is bound while the old listener runs, so one that somebody
    // else has costs no connection.
    let bound = if new_addr.port() == current.port() {
        None
    } else {
        let bound = bind_proxy_listener_again(new_addr).await;
        Some(bound.map_err(|error| format!("Could not bind to {new_addr} ({error})"))?)
    };
    close_session_websocket_relays(
        state.as_ref(),
        default_session,
        "Proxy listener rebind closed the live WebSocket relay.",
    )
    .await
    .map_err(|error| error.to_string())?;

    // Stop the old listener before a bind of its own port.  When the host
    // changes on the same port (e.g. 127.0.0.1:8080 → 0.0.0.0:8080) the old
    // socket would block the new bind because 0.0.0.0 encompasses 127.0.0.1.
    // `abort_proxy_task` awaits the task so the TcpListener is fully dropped.
    state.abort_proxy_task().await;
    state.set_proxy_online(false);
    persist_proxy_runtime_state(&state, current, false, "after stopping proxy for rebind").await;

    let bound = match bound {
        Some(listener) => Ok(listener),
        None => bind_proxy_listener_again(new_addr).await,
    };
    let listener = match bound {
        Ok(l) => l,
        Err(bind_err) => {
            // New bind failed — try to restore the old listener
            warn!(
                old = %current,
                new = %new_addr,
                %bind_err,
                "rebind failed, attempting to restore old listener"
            );
            match bind_proxy_listener(current).await {
                Ok(restored) => {
                    let restored_addr = restored.local_addr().unwrap_or(current);
                    state.set_active_proxy_addr(restored_addr).await;
                    let proxy_generation = state.mark_proxy_listener_online();
                    persist_proxy_runtime_state(
                        &state,
                        restored_addr,
                        true,
                        "after restoring proxy listener",
                    )
                    .await;
                    let proxy_state = state.clone();
                    let offline_state = state.clone();
                    let handle = tokio::spawn(async move {
                        if let Err(error) = serve_proxy(restored, proxy_state).await {
                            tracing::error!(?error, "restored proxy task stopped");
                            mark_proxy_offline_after_task_exit(
                                &offline_state,
                                restored_addr,
                                proxy_generation,
                                "after restored proxy task stopped",
                            )
                            .await;
                        }
                    });
                    state.set_proxy_task(handle).await;
                }
                Err(restore_err) => {
                    tracing::error!(
                        %restore_err,
                        "failed to restore old proxy listener — proxy is offline"
                    );
                    persist_proxy_runtime_state(
                        &state,
                        current,
                        false,
                        "after failed proxy restore",
                    )
                    .await;
                }
            }
            return Err(format!("Could not bind to {} ({})", new_addr, bind_err));
        }
    };

    drain_main_listener(default_session, Duration::from_millis(200)).await;

    let bound_addr = listener
        .local_addr()
        .map_err(|e| format!("failed to read bound address: {e}"))?;

    // Update active address
    state.set_active_proxy_addr(bound_addr).await;
    let proxy_generation = state.mark_proxy_listener_online();
    drop(announced);
    persist_proxy_runtime_state(&state, bound_addr, true, "after proxy rebind").await;

    info!(old = %current, new = %bound_addr, "proxy listener rebound");

    // Spawn new proxy task
    let proxy_state = state.clone();
    let offline_state = state.clone();
    let handle = tokio::spawn(async move {
        if let Err(error) = serve_proxy(listener, proxy_state).await {
            tracing::error!(?error, "rebound proxy task stopped");
            mark_proxy_offline_after_task_exit(
                &offline_state,
                bound_addr,
                proxy_generation,
                "after rebound proxy task stopped",
            )
            .await;
        }
    });
    state.set_proxy_task(handle).await;

    Ok(())
}

async fn restart_proxy_listener_on_current_addr(
    state: Arc<AppState>,
    addr: SocketAddr,
) -> std::result::Result<(), String> {
    let listener = bind_proxy_listener_again(addr)
        .await
        .map_err(|error| format!("Could not bind to {addr} ({error})"))?;
    let bound_addr = listener
        .local_addr()
        .map_err(|error| format!("failed to read bound address: {error}"))?;
    state.set_active_proxy_addr(bound_addr).await;
    let proxy_generation = state.mark_proxy_listener_online();
    persist_proxy_runtime_state(
        &state,
        bound_addr,
        true,
        "after restarting offline proxy listener",
    )
    .await;

    info!(addr = %bound_addr, "offline proxy listener restarted");
    let proxy_state = state.clone();
    let offline_state = state.clone();
    let handle = tokio::spawn(async move {
        if let Err(error) = serve_proxy(listener, proxy_state).await {
            tracing::error!(?error, "restarted proxy task stopped");
            mark_proxy_offline_after_task_exit(
                &offline_state,
                bound_addr,
                proxy_generation,
                "after restarted proxy task stopped",
            )
            .await;
        }
    });
    state.set_proxy_task(handle).await;

    Ok(())
}

async fn persist_proxy_runtime_state(
    state: &Arc<AppState>,
    proxy_addr: SocketAddr,
    proxy_online: bool,
    context: &'static str,
) {
    let ui_addr = state.get_active_ui_addr().await;
    if let Err(error) = runtime_state::persist_runtime_state(
        &state.config.data_dir,
        &RuntimeStateSnapshot::with_proxy_status_and_instance(
            proxy_addr,
            ui_addr,
            proxy_online,
            state.runtime_instance_id,
        ),
    ) {
        warn!(?error, context, "failed to persist runtime state");
    }
}

pub async fn mark_proxy_offline_after_task_exit(
    state: &Arc<AppState>,
    expected_addr: SocketAddr,
    expected_generation: u64,
    context: &'static str,
) {
    let proxy_addr = state.get_active_proxy_addr().await;
    if proxy_addr != expected_addr {
        return;
    }
    if !state.mark_proxy_listener_offline_if_current(expected_generation) {
        return;
    }
    persist_proxy_runtime_state(state, proxy_addr, false, context).await;
}

pub async fn serve_proxy(listener: TcpListener, state: Arc<AppState>) -> Result<()> {
    serve_listener(listener, state, None).await
}

/// Serves a session's own port: every request on it is recorded into
/// `session`, whichever session the main listener records into.
pub(crate) async fn serve_session_port(
    listener: TcpListener,
    state: Arc<AppState>,
    session: Arc<SessionContext>,
) -> Result<()> {
    serve_listener(listener, state, Some(session)).await
}

async fn serve_listener(
    listener: TcpListener,
    state: Arc<AppState>,
    bound: Option<Arc<SessionContext>>,
) -> Result<()> {
    let owner = match &bound {
        Some(session) => ConnectionOwner::SessionPort(session.id()),
        None => ConnectionOwner::MainListener,
    };
    let mut accept_retry_delay = PROXY_ACCEPT_RETRY_INITIAL_DELAY;
    loop {
        let (stream, peer_addr) = match listener.accept().await {
            Ok(accepted) => {
                accept_retry_delay = PROXY_ACCEPT_RETRY_INITIAL_DELAY;
                accepted
            }
            Err(error) => {
                // A process can temporarily run out of descriptors while browsers
                // hold many CONNECT tunnels open. The listener remains usable; if
                // this task exits, those tunnels eventually close but the proxy
                // stays offline until the operator restarts it.
                warn!(
                    ?error,
                    retry_delay_ms = accept_retry_delay.as_millis(),
                    "proxy accept failed; retrying"
                );
                tokio::time::sleep(accept_retry_delay).await;
                accept_retry_delay = next_proxy_accept_retry_delay(accept_retry_delay);
                continue;
            }
        };
        let io = TokioIo::new(stream);
        let state = state.clone();
        let bound = bound.clone();

        let connection_id = Uuid::new_v4();
        let (abort, registration) = AbortHandle::new_pair();
        let connection = remember_proxy_connection(connection_id, owner, abort);
        tokio::spawn(async move {
            let _connection = connection;
            let (log_state, log_session) = (state.clone(), bound.clone());
            let client = Arc::new(ClientConnection {
                // A dual-stack `[::]` listener sees IPv4 clients as `::ffff:a.b.c.d`.
                address: peer_addr.ip().to_canonical(),
                clients: Mutex::default(),
            });
            let service = service_fn(move |request| {
                let read = ReadRequest::new(&request, &state, bound.as_ref(), "http", None);
                CLIENT_CONNECTION.scope(
                    client.clone(),
                    read.until_answered(handle_request(
                        request,
                        state.clone(),
                        peer_addr,
                        bound.clone(),
                    )),
                )
            });

            let connection = http1::Builder::new()
                .preserve_header_case(true)
                .title_case_headers(true)
                .serve_connection(io, service)
                .with_upgrades();
            if let Ok(Err(error)) = Abortable::new(connection, registration).await {
                warn!(%peer_addr, ?error, "proxy connection failed");
                let session = match log_session {
                    Some(session) => session,
                    None => log_state.session().await,
                };
                let whose = format!("from {}", peer_addr.ip().to_canonical());
                log_unread_request(&session, &error, &whose).await;
            }
        });
    }
}

/// hyper answers a request it cannot read with an empty 400, 414 or 431, or not
/// at all, and gives it to nobody, so History has no row of it. This is the one
/// place that says why.
/// The error's text names the part that is wrong and quotes nothing. `whose` is
/// who sent it, and where to when that is known.
async fn log_unread_request(session: &SessionContext, error: &hyper::Error, whose: &str) {
    if !error.is_parse() {
        return;
    }
    let mut message =
        format!("Sniper could not read a request {whose} and sent nothing on: {error}.");
    if message.contains("URI") && !error.is_parse_too_large() {
        message += " Its host is no name or address, or it has bytes that are not UTF-8: write those as %XX.";
    }
    session
        .event_log
        .push(EventLevel::Warn, "proxy", "Request not read", message)
        .await;
}

fn next_proxy_accept_retry_delay(current: Duration) -> Duration {
    current
        .checked_mul(2)
        .unwrap_or(PROXY_ACCEPT_RETRY_MAX_DELAY)
        .min(PROXY_ACCEPT_RETRY_MAX_DELAY)
}

pub async fn send_replay_request(
    state: Arc<AppState>,
    request: EditableRequest,
    target: Option<RequestTargetOverride>,
    source_transaction_id: Option<Uuid>,
    http_version: Option<String>,
) -> Result<TransactionRecord> {
    let session = state.session().await;
    send_replay_request_for_session(
        state,
        session,
        request,
        target,
        source_transaction_id,
        http_version,
    )
    .await
}

pub async fn send_replay_request_for_session(
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    request: EditableRequest,
    target: Option<RequestTargetOverride>,
    source_transaction_id: Option<Uuid>,
    http_version: Option<String>,
) -> Result<TransactionRecord> {
    try_send_replay_request_for_session(
        state,
        session,
        request,
        target,
        source_transaction_id,
        http_version,
        SentFrom::Replay,
        &[],
    )
    .await
    .map_err(ReplaySendError::into_error)
}

/// Who sent a request the operator built: the note its row carries, and
/// whether the event log gets a line for it. A Fuzzer attack logs itself once
/// instead of once for each of its requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SentFrom {
    Replay,
    /// An attack, and whether the agent beside the session started it.
    Fuzzer {
        by_agent: bool,
    },
    /// A Sequence, for whose requests its rules are, and whether the agent
    /// beside the session started it.
    Sequence {
        by_agent: bool,
        used_in: UsedIn,
    },
    /// Retest, and the agent beside the session if that asked for it.
    Retest(Option<&'static str>),
    /// Check access or another check, by the note of its rows, and whether the
    /// agent beside the session started it.
    Access {
        by_agent: bool,
        note: &'static str,
    },
    /// Requests that go out at the same moment, and whether the agent beside
    /// the session asked for them.
    AtOnce {
        by_agent: bool,
    },
    /// The scripts that a captured one names. A captured text chose where they
    /// go, so they keep to the limits of the agent whoever asked for them.
    Script,
    /// The source map of one.
    SourceMap,
    /// The agent beside the session, by its name.
    Agent(&'static str),
    /// The same, once the person has let it through on a card that shows all of
    /// the request.
    AgentAllowed(&'static str),
}

impl SentFrom {
    /// Whether Scope and the person let a request through by where it goes.
    fn is_bound(self) -> bool {
        match self {
            Self::Replay => false,
            Self::Retest(agent) => agent.is_some(),
            Self::Fuzzer { by_agent }
            | Self::Sequence { by_agent, .. }
            | Self::Access { by_agent, .. }
            | Self::AtOnce { by_agent } => by_agent,
            Self::Script | Self::SourceMap | Self::Agent(_) | Self::AgentAllowed(_) => true,
        }
    }

    /// Which rules of Replace are for its requests.
    pub(crate) fn used_in(self) -> UsedIn {
        match self {
            Self::Sequence { used_in, .. } => used_in,
            Self::Replay | Self::AtOnce { .. } | Self::Agent(_) | Self::AgentAllowed(_) => {
                UsedIn::Replay
            }
            Self::Fuzzer { .. } => UsedIn::Fuzzer,
            Self::Retest(_) | Self::Access { .. } | Self::Script | Self::SourceMap => {
                UsedIn::Checks
            }
        }
    }

    fn timeouts(self) -> RequestTimeouts {
        match self {
            Self::Access { .. } | Self::Script => ACCESS_TIMEOUTS,
            _ => REPLAY_TIMEOUTS,
        }
    }
}

#[derive(Debug)]
pub struct ReplaySendError {
    message: String,
    record: Option<TransactionRecord>,
}

impl ReplaySendError {
    fn without_record(error: anyhow::Error) -> Self {
        Self {
            message: error.to_string(),
            record: None,
        }
    }

    pub(crate) fn with_record(message: String, record: TransactionRecord) -> Self {
        Self {
            message,
            record: Some(record),
        }
    }

    pub fn record(&self) -> Option<&TransactionRecord> {
        self.record.as_ref()
    }

    pub fn into_error(self) -> anyhow::Error {
        anyhow!(self.message)
    }
}

impl std::fmt::Display for ReplaySendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ReplaySendError {}

/// `unspaced` has the places of the headers that were typed without a space
/// after the colon.
#[allow(clippy::too_many_arguments)]
pub async fn try_send_replay_request_for_session(
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    request: EditableRequest,
    target: Option<RequestTargetOverride>,
    source_transaction_id: Option<Uuid>,
    http_version: Option<String>,
    sent_from: SentFrom,
    unspaced: &[usize],
) -> std::result::Result<TransactionRecord, ReplaySendError> {
    send_replay_at_once(
        state,
        session,
        request,
        target,
        source_transaction_id,
        http_version,
        sent_from,
        None,
        unspaced,
    )
    .await
}

fn check_replay_scope(
    proxy: &crate::upstream_proxy::UpstreamProxy,
    request: &EditableRequest,
    dialled: Option<&(String, u16)>,
) -> std::result::Result<(), crate::upstream_proxy::OutsideScope> {
    let own_host = crate::scope::host_without_port(&request.host);
    let (connects_to, asked) = match dialled {
        Some((host, _)) => (&**host, Some(own_host)),
        None => (own_host, None),
    };
    check_scope(proxy, connects_to, asked, request)
}

/// Whether Replay would let a request go where it asks to, for a run that must not
/// break off halfway for that.
pub(crate) async fn check_replay_hosts(
    session: &SessionContext,
    request: &EditableRequest,
    target: Option<&RequestTargetOverride>,
) -> Result<()> {
    let request = build_replay_exchange_request(request, target)?;
    let dialled = replay_dial_target(&request, target)?;
    let proxy = session.runtime.upstream_proxy().await;
    Ok(check_replay_scope(&proxy, &request, dialled.as_ref())?)
}

/// The same for one of several that go out at the same moment: `at_once` is
/// its place among them.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn send_replay_at_once(
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    request: EditableRequest,
    target: Option<RequestTargetOverride>,
    source_transaction_id: Option<Uuid>,
    http_version: Option<String>,
    sent_from: SentFrom,
    at_once: Option<&crate::at_once::Place>,
    unspaced: &[usize],
) -> std::result::Result<TransactionRecord, ReplaySendError> {
    request
        .try_body_bytes()
        .context("request body is not valid base64")
        .map_err(ReplaySendError::without_record)?;
    if is_websocket_upgrade_editable(&request) {
        return Err(ReplaySendError::without_record(anyhow!(
            "Replay currently supports HTTP/HTTPS requests only, not WebSocket upgrades",
        )));
    }

    let compression =
        validate_reusable_request_source(session.as_ref(), &request, source_transaction_id)
            .await
            .map_err(ReplaySendError::without_record)?;

    let started_at = Utc::now();
    let started = Instant::now();
    let stays = sent_from.is_bound() || matches!(sent_from, SentFrom::Access { .. });
    let asked = stays.then(|| destination(&request));
    let written = request.headers.clone();
    let applied = apply_request_match_replace(
        session.as_ref(),
        sent_from.used_in(),
        request,
        None,
        state.config.body_preview_bytes,
    )
    .await;
    let (request, mut notes, mut original_request_capture, request_color) = match applied {
        Ok(applied) => applied,
        // Nothing of the server is in such an answer. The Fuzzer and the checks
        // would judge it as if there were, and Send at once wait for the others.
        Err(answered)
            if sent_from.used_in() == UsedIn::Replay
                && at_once.is_none()
                && answered.answer.reply.is_some() =>
        {
            let (_, mut record) = answered.into_reply(&state, started_at, started, None);
            Box::pin(store_sent_record(&state, &session, &mut record)).await;
            return Ok(record);
        }
        Err(answered) => {
            let answer = answered.answer;
            let why = match answer.reply {
                None if sent_from.used_in() == UsedIn::Replay => answer.note(),
                _ => answer.is_no_answer(),
            };
            return Err(ReplaySendError::without_record(anyhow!(why)));
        }
    };
    if let Some(original) = &mut original_request_capture {
        original.message.headers.clone_from(&written);
    }
    if let Some(asked) = asked {
        // Scope and the person let through what the agent asked for, and Check
        // access sends sign-ins that are saved for one place: a rule may change
        // what is sent, but no host that it names.
        if destination(&request) != asked {
            return Err(ReplaySendError::without_record(anyhow!(NAMED_BY_A_RULE)));
        }
        if sent_from.is_bound() {
            let going = (&request, target.as_ref());
            check_agent_target(&state, &session, true, going, &request)
                .await
                .map_err(ReplaySendError::without_record)?;
        }
    }
    let mut request = build_replay_exchange_request(&request, target.as_ref())
        .map_err(ReplaySendError::without_record)?;
    if state.ui_settings.snapshot().await.auto_content_length {
        notes.extend(as_written::say_length_of_body(&mut request));
    }
    let upstream_insecure = session.runtime.upstream_insecure().await;
    let upstream_proxy = session.runtime.upstream_proxy().await;
    // A target override connects elsewhere than the request says, and its name
    // is looked up as the client is built.
    let dialled =
        replay_dial_target(&request, target.as_ref()).map_err(ReplaySendError::without_record)?;
    // History and the Service Map show where it went. The name in the request
    // may be another one, and is in its `Host` header.
    let sent_to = dialled
        .as_ref()
        .map(|(host, port)| server_authority(&request.scheme, host, *port));
    check_replay_scope(&upstream_proxy, &request, dialled.as_ref())
        .map_err(|refusal| ReplaySendError::without_record(refusal.into()))?;
    let requested_http_version = parse_replay_http_version(http_version.as_deref())
        .map_err(ReplaySendError::without_record)?
        .or_else(|| as_written::is_for_http1(&request, &unspaced).then_some(Version::HTTP_11));
    if requested_http_version == Some(Version::HTTP_2) {
        as_written::fits_http2(&request).map_err(|why| {
            ReplaySendError::without_record(anyhow!(
                "HTTP/2 cannot carry this request as it is written, and HTTP/1.1 can: {why}"
            ))
        })?;
    }
    let outbound_uri_authority = build_replay_outbound_uri_authority(&request, target.as_ref())
        .map_err(ReplaySendError::without_record)?;
    let by = match sent_from {
        SentFrom::AgentAllowed(_) => WrittenBy::AgentShown,
        _ if sent_from.is_bound() => WrittenBy::Agent,
        _ => WrittenBy::Person,
    };
    check_read_one_way(&upstream_proxy, &request, target.as_ref(), by, true)
        .await
        .map_err(ReplaySendError::without_record)?;
    let chain = chain_asked_for(&upstream_proxy, &request, target.as_ref())
        .map_err(ReplaySendError::without_record)?;
    let mut as_written = (requested_http_version != Some(Version::HTTP_2)).then(|| {
        notes.extend(as_written::wrong_length_note(&request));
        notes.extend(as_written::no_host_note(&request.headers));
        let unspaced = places_in(&request.headers, &written, unspaced);
        notes.extend(as_written::unspaced_note(&request.headers, &unspaced));
        AsWritten::new(
            &request,
            requested_http_version.unwrap_or(Version::HTTP_11),
            chain.as_deref().map(|server| (&upstream_proxy, server)),
            &unspaced,
        )
    });
    let holds = at_once.map(|place| place.holds(as_written.as_ref().map(AsWritten::len)));
    if let Some(as_written) = &mut as_written {
        as_written.holds.clone_from(&holds);
    }
    let is_for_http1 = requested_http_version.is_some_and(|version| version < Version::HTTP_2);
    let shared = at_once.filter(|_| !is_for_http1);
    let client = match shared.and_then(|place| place.client(host_as_written(&request))) {
        Some(client) => client,
        None => build_replay_client(
            upstream_insecure,
            &upstream_proxy,
            &request,
            target.as_ref(),
            requested_http_version,
            sent_from.timeouts(),
            as_written.as_ref(),
            holds,
        )
        .map_err(ReplaySendError::without_record)?,
    };
    if let Some(place) = at_once {
        place.has(host_as_written(&request), &client);
        // Before what follows: the list of HTTP shows the first words alone.
        notes.push(crate::model::AT_ONCE_NOTE.to_string());
    }
    notes.push(
        match sent_from {
            SentFrom::AtOnce { by_agent: true } => crate::model::AGENT_NOTE,
            SentFrom::Replay | SentFrom::AtOnce { .. } => crate::model::REPLAY_NOTE,
            SentFrom::Fuzzer { .. } => crate::model::FUZZER_NOTE,
            SentFrom::Sequence { .. } => crate::model::SEQUENCE_NOTE,
            SentFrom::Access { note, .. } => note,
            SentFrom::Script => crate::model::SCRIPT_NOTE,
            SentFrom::SourceMap => crate::model::SOURCE_MAP_NOTE,
            SentFrom::Retest(None) => crate::model::REPLAY_NOTE,
            SentFrom::Agent(_) | SentFrom::AgentAllowed(_) | SentFrom::Retest(Some(_)) => {
                crate::model::AGENT_NOTE
            }
        }
        .to_string(),
    );
    if let Some(compression) = compression {
        let is_named = |header: &HeaderRecord| header.name.eq_ignore_ascii_case("content-encoding");
        if !request.body.is_empty() && !request.headers.iter().any(is_named) {
            notes.push(format!(
                "Sent without the compression of the original (Content-Encoding: {compression})."
            ));
        }
    }
    // The task it runs in is the API's, and outlives the last save. Cut before
    // that, it leaves a row.
    let (abort, registration) = AbortHandle::new_pair();
    let send_id = Uuid::new_v4();
    let _listed = remember_proxy_connection(send_id, ConnectionOwner::OwnSend, abort);
    let exchange = execute_http_exchange(
        state.clone(),
        session.clone(),
        &client,
        request,
        started_at,
        started,
        notes,
        true,
        original_request_capture,
        requested_http_version.or(Some(Version::HTTP_11)),
        requested_http_version,
        outbound_uri_authority.as_deref(),
        sent_to.as_deref(),
        SocketPeerCapture::Disabled,
        request_color,
        sent_from.used_in(),
        Some(sent_from.timeouts()),
        None,
        None,
        as_written,
    );
    let exchange = Abortable::new(exchange, registration)
        .await
        .map_err(|_| ReplaySendError::without_record(anyhow!(SEND_STOPPED_BEFORE_ANSWER_NOTE)))?;

    let mut record = exchange.record.clone();
    // The beginning of a map is of no use: webpack puts the sources at its end.
    if let (SentFrom::SourceMap, Ok(response)) = (sent_from, &exchange.response) {
        if (record.response.as_ref()).is_some_and(|it| it.preview_truncated) {
            let most = MAX_PROXY_BUFFERED_RESPONSE_BODY_BYTES;
            let (body, whole) = (&response.body, !response.cut_off);
            let (all, _) =
                MessageRecord::from_answer(&response.headers, body, body.len(), most, whole);
            record.response = Some(all);
        }
    }
    if let Some(sent_to) = sent_to {
        record.host = sent_to;
    }
    if let Err(error) = &exchange.response {
        let message = if requested_http_version == Some(Version::HTTP_2)
            && !error.message.contains("HTTP/2")
        {
            format!("HTTP/2 replay failed: {}", error.message)
        } else {
            error.message.clone()
        };
        if message != error.message {
            record.notes.push(message.clone());
        }
        store_sent_record(&state, &session, &mut record).await;
        return Err(ReplaySendError::with_record(message, record));
    }

    if requested_http_version == Some(Version::HTTP_2)
        && record.response_http_version() != Some("HTTP/2")
    {
        let message = format!(
            "requested HTTP/2 but upstream negotiated {}",
            record.response_http_version().unwrap_or("unknown")
        );
        record.notes.push(message.clone());
        store_sent_record(&state, &session, &mut record).await;
        return Err(ReplaySendError::with_record(message, record));
    }

    let sent = request_for_the_log(&record.method, &record.host, &record.path);
    let line = match sent_from {
        SentFrom::Replay | SentFrom::Retest(None) => Some(("replay", sent)),
        SentFrom::Sequence { .. } => Some(("sequence", sent)),
        SentFrom::Agent(name) | SentFrom::AgentAllowed(name) | SentFrom::Retest(Some(name)) => {
            Some(("agent", format!("{name}: {sent}")))
        }
        SentFrom::Fuzzer { .. }
        | SentFrom::Access { .. }
        | SentFrom::AtOnce { .. }
        | SentFrom::Script
        | SentFrom::SourceMap => None,
    };
    // The row first: a send that is stopped here has one.
    store_sent_record(&state, &session, &mut record).await;
    if let Some((source, message)) = line {
        session
            .event_log
            .push_about(
                EventLevel::Info,
                source,
                "Request sent",
                message,
                ("history", record.id),
            )
            .await;
    }
    Ok(record)
}

/// The server that an HTTP proxy is asked for in the request itself, where it is
/// not asked for a tunnel.
fn chain_asked_for(
    proxy: &crate::upstream_proxy::UpstreamProxy,
    request: &EditableRequest,
    target: Option<&RequestTargetOverride>,
) -> Result<Option<String>> {
    if request.scheme != "http" {
        return Ok(None);
    }
    let server = build_replay_outbound_uri_authority(request, target)?;
    let server = server.unwrap_or_else(|| request.host.clone());
    Ok(asks_http_proxy_for(proxy, &server).then_some(server))
}

/// Whether plain HTTP to `host` is asked of an HTTP proxy, which wants the
/// server's name in the request line. What is led elsewhere is in a tunnel.
fn asks_http_proxy_for(proxy: &crate::upstream_proxy::UpstreamProxy, host: &str) -> bool {
    url::Url::parse(&format!("http://{host}")).is_ok_and(|url| {
        let port = url.port().unwrap_or(80);
        matches!(
            proxy.route_snapshot().route_for(&url),
            ObservedSocketPeerRoute::HttpProxy
        ) && proxy
            .elsewhere(url.host_str().unwrap_or_default(), port)
            .is_none()
    })
}

const MAX_CACHED_PROXY_CLIENTS: usize = 32;

/// The largest one. The calls of an HTTP/2 connection share its window, and a
/// few answers that nobody reads would stop all of them. Each stream keeps a
/// small window of its own, which is what holds a sender back.
const HTTP2_CONNECTION_WINDOW: u32 = (1 << 31) - 1;

/// As much as hyper takes of HTTP/1.1. Its limit for HTTP/2 is 16 KB, which one
/// large token and the metadata of a call go over.
const HTTP2_MAX_HEADERS: u32 = 8192 + 4096 * 100;

// No `Debug`: the key holds the chain's password, which `UpstreamProxy` keeps
// out of its own debug form.
#[derive(Clone, PartialEq, Eq, Hash)]
struct ProxyClientCacheKey {
    /// A session keeps its connections to itself. A server can sign in the
    /// connection and not the request, as with NTLM, and the next request on
    /// it, from another session's browser, was then answered as that user.
    session: Uuid,
    /// The server every connection goes to, whatever the URL names.
    dialed: Option<String>,
    /// The server every connection is for, whatever a request names.
    connects_to: Option<String>,
    over: RelayedOver,
    upstream_insecure: bool,
    proxy_enabled: bool,
    proxy_url: String,
    proxy_username: String,
    proxy_password: String,
    bypass_hosts: Vec<String>,
    connect_elsewhere: Vec<crate::upstream_proxy::ConnectElsewhere>,
}

impl ProxyClientCacheKey {
    fn from_config(
        session: Uuid,
        upstream_insecure: bool,
        proxy: &crate::upstream_proxy::UpstreamProxy,
    ) -> Self {
        if !proxy.enabled {
            return Self {
                session,
                dialed: None,
                connects_to: None,
                over: RelayedOver::Http1,
                upstream_insecure,
                proxy_enabled: false,
                proxy_url: String::new(),
                proxy_username: String::new(),
                proxy_password: String::new(),
                bypass_hosts: Vec::new(),
                connect_elsewhere: proxy.connect_elsewhere.clone(),
            };
        }
        Self {
            session,
            dialed: None,
            connects_to: None,
            over: RelayedOver::Http1,
            upstream_insecure,
            proxy_enabled: true,
            proxy_url: proxy.url.clone(),
            proxy_username: proxy.username.clone(),
            proxy_password: proxy.password.clone(),
            bypass_hosts: proxy.bypass_hosts.clone(),
            connect_elsewhere: proxy.connect_elsewhere.clone(),
        }
    }
}

static PROXY_CLIENT_CACHE: LazyLock<Mutex<HashMap<ProxyClientCacheKey, ProxyClient>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn build_client(
    session: Uuid,
    upstream_insecure: bool,
    proxy: &crate::upstream_proxy::UpstreamProxy,
) -> Result<ProxyClient> {
    build_client_to(
        session,
        upstream_insecure,
        proxy,
        None,
        None,
        RelayedOver::Http1,
        false,
        None,
    )
}

/// `build_client`, with every connection made to `dialed` where one is given,
/// for the server that it `connects_to` whatever a request names, in another
/// version of HTTP, and shared with no other client connection where it is to be
/// its `own`. One that carries a request `as_written` is for that request alone.
fn build_client_to(
    session: Uuid,
    upstream_insecure: bool,
    proxy: &crate::upstream_proxy::UpstreamProxy,
    dialed: Option<&str>,
    connects_to: Option<String>,
    over: RelayedOver,
    own: bool,
    as_written: Option<&AsWritten>,
) -> Result<ProxyClient> {
    let connection = CLIENT_CONNECTION.try_with(Arc::clone).ok();
    let clients = match connection.as_ref().filter(|_| own) {
        Some(connection) => &connection.clients,
        None => &*PROXY_CLIENT_CACHE,
    };
    // Re-check dynamic own-listener rules before serving a cached pool so a
    // session port opened after the client was cached is still refused.
    proxy.check_ready()?;
    let mut key = ProxyClientCacheKey::from_config(session, upstream_insecure, proxy);
    key.dialed = dialed.map(str::to_string);
    key.connects_to = connects_to;
    key.over = over;
    let kept = clients
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&key)
        .cloned();
    if let Some(client) = kept.filter(|_| as_written.is_none()) {
        return Ok(client);
    }
    let mut builder = client_builder(upstream_insecure, proxy)?
        .http2_initial_connection_window_size(HTTP2_CONNECTION_WINDOW);
    builder = match over {
        RelayedOver::Http1 => builder.http1_only(),
        RelayedOver::ServersChoice => builder,
        RelayedOver::Http2 => builder.http2_prior_knowledge(),
    };
    if let Some(dialed) = &key.dialed {
        builder = crate::upstream_proxy::dial_only(builder, dialed)?;
    }
    if let Some(server) = &key.connects_to {
        builder = builder.connects_to(server.parse().context("invalid upstream server")?);
    }
    if let Some(as_written) = as_written {
        builder = as_written.on(builder);
    }
    let client = builder
        .build()
        .context("failed to build upstream HTTP client")?;
    if as_written.is_some() {
        return Ok(client);
    }
    let mut cache = clients.lock().unwrap_or_else(|error| error.into_inner());
    if cache.len() >= MAX_CACHED_PROXY_CLIENTS {
        cache.clear();
    }
    cache.insert(key, client.clone());
    Ok(client)
}

/// The hosts of each session that sign in a connection and not a request, as
/// NTLM does. Whatever comes on such a connection next is answered as that
/// person, so a client connection shares none of them with another.
static CONNECTION_SIGN_INS: LazyLock<Mutex<HashSet<(Uuid, String)>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// Whether a value asks for a sign-in of the connection, or is one.
fn signs_in_the_connection(value: &str) -> bool {
    value.split(',').any(|part| {
        let scheme = part.trim_start().split(' ').next().unwrap_or_default();
        scheme.eq_ignore_ascii_case("ntlm") || scheme.eq_ignore_ascii_case("negotiate")
    })
}

fn remember_connection_sign_in(session: Uuid, host: &str, answer: &HeaderMap) {
    let asks = [WWW_AUTHENTICATE, PROXY_AUTHENTICATE].iter().any(|name| {
        let mut values = answer.get_all(name).iter();
        values.any(|value| value.to_str().is_ok_and(signs_in_the_connection))
    });
    if asks {
        CONNECTION_SIGN_INS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert((session, host.to_ascii_lowercase()));
    }
}

/// Whether the request goes to such a host, or signs in unasked, as `curl
/// --ntlm` does.
fn needs_its_own_connection(session: Uuid, request: &EditableRequest) -> bool {
    let signs_in = request.headers.iter().any(|header| {
        header.name.eq_ignore_ascii_case("authorization") && signs_in_the_connection(&header.value)
    });
    signs_in
        || CONNECTION_SIGN_INS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains(&(session, request.host.to_ascii_lowercase()))
}

/// The name a tunnel's client asks for, in TLS or in the `Host` of plain HTTP,
/// where that is not the host the tunnel goes to: one that looks names up
/// itself opens it to an address. Each request in the tunnel carries it as an
/// extension.
#[derive(Clone)]
struct AskedName(Arc<str>);

impl AskedName {
    /// `0x7f000001` is a name to TLS and 127.0.0.1 in a URL, which would lead
    /// the request there: such a one is not used.
    fn in_tunnel_to(host: &str, name: &str) -> Option<Self> {
        (!authority_hosts_equivalent(host, name)
            && matches!(url::Host::parse(name), Ok(url::Host::Domain(_))))
        .then(|| Self(name.into()))
    }

    fn is(&self, host: &str) -> bool {
        self.0.eq_ignore_ascii_case(host)
    }

    /// The name that plain HTTP asks for in a tunnel to an address. In one to a
    /// name, another `Host` is a request for another server.
    fn of_plain_request(tunnel: &Authority, request: &Request<Incoming>) -> Option<Self> {
        let address = tunnel.host().trim_matches(['[', ']']);
        address.parse::<IpAddr>().ok()?;
        Self::in_tunnel_to(address, site_named_by(request)?.host())
    }
}

/// The site that a request in a tunnel is for: `:authority`, or `Host` alone.
fn site_named_by(request: &Request<Incoming>) -> Option<Authority> {
    match request.uri().authority() {
        Some(authority) => Some(authority.clone()),
        None => request.headers().get(HOST)?.to_str().ok()?.parse().ok(),
    }
}

/// How a request of the proxy goes out.
struct ForwardRoute {
    client: ProxyClient,
    /// What its URL names, when that is not the host it goes to.
    named: Option<String>,
    peer: UpstreamProxyRouteSnapshot,
}

/// The server picks its certificate and its site by the name in TLS, so a
/// request that goes where its tunnel does gets the name the client asked for.
/// A chain is asked for the host of the tunnel: it looks a name up itself, and
/// could lead the request to another server than the client chose. One whose
/// `Host` was `changed` on the way names that in HTTP/2, on a connection that is
/// as it was.
#[allow(clippy::too_many_arguments)]
fn forward_route(
    session: Uuid,
    upstream_insecure: bool,
    proxy: &crate::upstream_proxy::UpstreamProxy,
    request: &EditableRequest,
    asked: Option<&AskedName>,
    client_version: Version,
    as_written: Option<&AsWritten>,
    changed: bool,
) -> Result<ForwardRoute> {
    let over = match as_written {
        Some(written) if written.for_http1 => RelayedOver::Http1,
        _ => RelayedOver::for_client(client_version, request, proxy),
    };
    // A server takes so many calls at once on an HTTP/2 connection, and the next
    // one waits. A client is to wait for its own calls alone.
    let own = over != RelayedOver::Http1 || needs_its_own_connection(session, request);
    // Plain HTTP/1.1 says the name in `Host`, which is sent as it is.
    let in_url = request.scheme == "https" || over == RelayedOver::Http2;
    let (mut dialed, mut named, mut peer) = (None, None, proxy.route_snapshot());
    if let Some(AskedName(name)) = asked.filter(|_| in_url) {
        let (host, port) = host_and_port(&request.host, &request.scheme)?;
        let (server, its_port) = proxy.elsewhere(&host, port).unwrap_or((host, port));
        dialed = Some(crate::upstream_proxy::authority_of(&server, its_port));
        named = Some(format!("{name}:{port}"));
        peer = proxy.route_snapshot_to(&server);
    }
    let server = named.as_deref().unwrap_or(&request.host);
    let connects_to =
        (changed && over != RelayedOver::Http1).then(|| format!("{}://{server}", request.scheme));
    let client = build_client_to(
        session,
        upstream_insecure,
        proxy,
        dialed.as_deref(),
        connects_to,
        over,
        own,
        as_written,
    )?;
    Ok(ForwardRoute {
        client,
        named,
        peer,
    })
}

/// The `Host` that a request says, or its server where it has none.
fn host_as_written(request: &EditableRequest) -> &str {
    let mut headers = request.headers.iter();
    let host = headers.find(|header| header.name.eq_ignore_ascii_case("host"));
    host.map_or(&request.host, |host| &host.value)
}

/// The start of every client that carries a client's or the operator's own
/// traffic: it sends the headers a request has and no others. The HTTP
/// client's default gave each request without an `Accept` one of `*/*`, a
/// header that neither the client nor the operator had written.
///
/// It reads the head of an answer as curl and browsers do, where hyper is
/// stricter. A line that is no header still fails: hyper could leave it out,
/// and then nothing would say that it was there.
fn traffic_client_builder() -> reqwest::ClientBuilder {
    Client::builder()
        .no_default_headers()
        .http1_allow_obsolete_multiline_headers_in_responses(true)
        .http1_allow_spaces_after_header_name_in_responses(true)
        .http1_max_headers(1_000)
        .http2_max_header_list_size(HTTP2_MAX_HEADERS)
}

fn client_builder(
    upstream_insecure: bool,
    proxy: &crate::upstream_proxy::UpstreamProxy,
) -> Result<reqwest::ClientBuilder> {
    Ok(proxy
        .apply(traffic_client_builder())?
        // Enabling native-tls for the legacy retry changes reqwest's default;
        // keep the first attempt on rustls.
        .use_rustls_tls()
        .redirect(Policy::none())
        .danger_accept_invalid_certs(upstream_insecure)
        .connect_timeout(REPLAY_CONNECT_TIMEOUT))
}

/// The version of HTTP a relayed request goes out in.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum RelayedOver {
    Http1,
    /// What the server picks. Its client speaks HTTP/2 alone, and a gRPC server
    /// takes nothing else.
    ServersChoice,
    /// Without TLS there is no picking: the server is taken to speak what its
    /// client does.
    Http2,
}

impl RelayedOver {
    fn for_client(
        version: Version,
        request: &EditableRequest,
        proxy: &crate::upstream_proxy::UpstreamProxy,
    ) -> Self {
        match (version, &*request.scheme) {
            (Version::HTTP_2, "https") => Self::ServersChoice,
            // An HTTP proxy is asked for the request itself, in HTTP/1.1.
            (Version::HTTP_2, _) if !asks_http_proxy_for(proxy, &request.host) => Self::Http2,
            _ => Self::Http1,
        }
    }
}

/// How long one Template Scan request may take before it counts as failed,
/// unless a raw request's `@timeout:` says otherwise.
pub(crate) const TEMPLATE_SCAN_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Template Scan's client: one per job, so its connections are reused, with
/// the session's TLS setting and upstream chain like everything Sniper sends.
/// The scan times each request itself, as a template may ask for longer.
pub(crate) fn build_template_scan_client(
    upstream_insecure: bool,
    proxy: &crate::upstream_proxy::UpstreamProxy,
) -> Result<Client> {
    client_builder(upstream_insecure, proxy)?
        .http1_only()
        .build()
        .context("failed to build the Template Scan client")
}

/// Why a Template Scan request has no answer to judge.
#[derive(Debug)]
pub(crate) enum TemplateScanSendError {
    /// A Replace rule gave it a `Host` in Out of scope, or answered it, and why
    /// it stays here.
    Blocked(String),
    /// No response: the reason, and the row that says it, for a scan that keeps
    /// every exchange. Its 502 is Sniper's own, which no matcher may read.
    Failed {
        message: String,
        record: Box<TransactionRecord>,
    },
}

/// Sends one Template Scan request with the job's client. The record is not
/// stored here: the scan decides which exchanges it keeps.
pub(crate) async fn send_template_scan_request(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    client: &Client,
    request: EditableRequest,
    apply_match_replace: bool,
    timeout: Duration,
) -> std::result::Result<TransactionRecord, TemplateScanSendError> {
    let started_at = Utc::now();
    let started = Instant::now();
    let (request, mut notes, original_request_capture, request_color) = if apply_match_replace {
        let applied = apply_request_match_replace(
            session.as_ref(),
            UsedIn::Checks,
            request,
            None,
            state.config.body_preview_bytes,
        )
        .await
        .map_err(|it| TemplateScanSendError::Blocked(it.answer.is_no_answer()))?;
        // The scan asked Scope about its target, before the rules.
        let proxy = session.runtime.upstream_proxy().await;
        check_scope(&proxy, &applied.0.host, None, &applied.0)
            .map_err(|refusal| TemplateScanSendError::Blocked(refusal.to_string()))?;
        applied
    } else {
        (request, Vec::new(), None, None)
    };
    notes.push(crate::model::TEMPLATE_SCAN_NOTE.to_string());
    let wait = Arc::new(ScanWait {
        limit: timeout,
        until: tokio::time::Instant::now() + timeout,
        head_came: AtomicBool::new(false),
    });
    let mut exchange = std::pin::pin!(SCAN_WAIT.scope(
        Arc::clone(&wait),
        execute_http_exchange(
            state.clone(),
            session.clone(),
            client,
            request.clone(),
            started_at,
            started,
            notes.clone(),
            false,
            original_request_capture.clone(),
            Some(Version::HTTP_11),
            None,
            None,
            None,
            SocketPeerCapture::Disabled,
            request_color.clone(),
            UsedIn::Checks,
            None,
            None,
            None,
            None,
        ),
    ));
    let sent = match tokio::time::timeout_at(wait.until, &mut exchange).await {
        // The read of its body ends at the same moment, with what came.
        Err(_) if wait.head_came.load(Ordering::Relaxed) => Ok(exchange.await),
        sent => sent,
    };
    // The limit drops the exchange, and the row it would have made with it.
    let exchange = sent.unwrap_or_else(|_| {
        let message = format!("timed out after {timeout:?}");
        notes.push(message.clone());
        let request_capture = MessageRecord::from_headers_and_body(
            &verbatim_header_map_from_records(&request.headers),
            &request.body_bytes(),
            state.config.body_preview_bytes,
        );
        let mut exchange = ExchangeMeta::from_request(
            &request,
            normalize_request_path(&request.path),
            started_at,
            started,
            request_capture,
            original_request_capture,
            Some(Version::HTTP_11),
        )
        .into_error_exchange(state, StatusCode::BAD_GATEWAY, message, notes, None);
        exchange.record.color_tag = request_color;
        exchange
    });
    match exchange.response {
        Ok(_) => Ok(exchange.record),
        Err(error) => Err(TemplateScanSendError::Failed {
            message: error.message,
            record: Box::new(exchange.record),
        }),
    }
}

const NAMED_BY_A_RULE: &str =
    "A Replace rule would change the host that this names, so nothing is sent.";

/// Where a request goes: the scheme, the host, and each host it names.
pub(crate) fn destination(request: &EditableRequest) -> Vec<String> {
    [&*request.scheme, &*request.host]
        .into_iter()
        .chain(request.named_hosts())
        .map(|part| part.trim().to_ascii_lowercase())
        .collect()
}

/// Where a request connects to: the scheme, the host and the port of its
/// target, or its own where it has none.
fn connects_to(
    request: &EditableRequest,
    target: Option<&RequestTargetOverride>,
) -> Result<(String, String, u16)> {
    let request = build_replay_exchange_request(request, target)?;
    let (host, port) = match replay_dial_target(&request, target)? {
        Some(dialed) => dialed,
        None => {
            let authority = parse_request_authority(&request.host, &request.scheme)?;
            let port = authority
                .port
                .unwrap_or(default_port_for_scheme(&request.scheme)?);
            (authority.host, port)
        }
    };
    Ok((request.scheme, host, port))
}

/// The same as `scheme://host`, with a port that is not the scheme's own.
pub(crate) fn goes_to(
    request: &EditableRequest,
    target: Option<&RequestTargetOverride>,
) -> Result<String> {
    let (scheme, host, port) = connects_to(request, target)?;
    Ok(format!(
        "{scheme}://{}",
        server_authority(&scheme, &host, port)
    ))
}

/// A server as a URL names it: its port only where that is not the scheme's own.
pub(crate) fn server_authority(scheme: &str, host: &str, port: u16) -> String {
    let host = build_authority_without_port(host);
    if default_port_for_scheme(scheme).ok() == Some(port) {
        return host;
    }
    format!("{host}:{port}")
}

/// What the agent is kept from: where Sniper listens, and the ports that
/// browsers are driven through. Relays are not among them: a page is told by its
/// port alone, and a relay can have that of the service it relays, 443 for one.
pub(crate) fn kept_from_agent(state: &AppState) -> Vec<SocketAddr> {
    let mut own = state.own_listeners().refused_to_remote();
    let driven = crate::browser::driver_ports().into_iter();
    own.extend(driven.map(|port| SocketAddr::from(([127, 0, 0, 1], port))));
    own
}

/// Keeps the agent from Sniper itself, whatever Scope says: the API takes a
/// request from this machine as the person's, and the port a browser is driven
/// through hands over its sign-ins. A relay sends on to a target of its own,
/// which nobody was shown. Scope looks at no port, so a person who tests an
/// app on this machine lets the agent reach every port of it. A proxy on the
/// way goes to the host that the request names, so each of those counts too. A
/// name is looked up when `look_up` says so, as it is once this goes out. It
/// also keeps the sign-ins the person saved at the hosts they were saved for:
/// `says` is all that goes out, which may be no whole request yet. A short one
/// is looked for with the names: an error in place of a card, or of what the
/// mode refuses, would tell the agent for nothing that a guess of it is right.
pub(crate) async fn check_agent_target(
    state: &AppState,
    session: &SessionContext,
    look_up: bool,
    (request, target): (&EditableRequest, Option<&RequestTargetOverride>),
    says: &EditableRequest,
) -> Result<()> {
    // Before a name is looked up, for it can have a value in it.
    let place = goes_to(request, target)?;
    let short_in = if look_up { &says.headers[..] } else { &[] };
    let checked = state.sign_ins.check(says, short_in, &place, session);
    checked.await.map_err(|why| anyhow!(why))?;
    let (scheme, host, port) = connects_to(request, target)?;
    let at = |authority: &str| {
        Uri::builder()
            .scheme(scheme.as_str())
            .authority(authority)
            .path_and_query("/")
            .build()
    };
    let dialed = at(&format!("{}:{port}", build_authority_without_port(&host)))
        .context("the target is not an address")?;
    let mut reached = vec![dialed];
    for host in request.named_hosts() {
        let named = at(host).with_context(|| {
            format!(
                "Nothing is sent, because no host can be read in what the request names: {host}"
            )
        })?;
        reached.push(named);
    }
    let mut own = kept_from_agent(state);
    own.extend(state.own_listeners().relays());
    for uri in &reached {
        for listener in &own {
            if request_targets_own_listener(uri, *listener)
                || look_up && name_resolves_to_own_listener(session, uri, *listener).await
            {
                bail!("This is Sniper itself, so nothing is sent.");
            }
        }
    }
    Ok(())
}

/// Whose request it is, for `check_read_one_way`.
#[derive(Clone, Copy, PartialEq)]
enum WrittenBy {
    Person,
    Agent,
    /// The agent's, of which the person sees all on its card.
    AgentShown,
}

/// Refuses a request in which a proxy could find another request, or read
/// another host than the one that was checked. Such a proxy goes there, Sniper's
/// own API included, and takes no word of Scope or of a card with it. As a
/// person's own test it goes out; it does not from an agent or a session that
/// blocks outside Scope, where the proxy of the session reads it, nor from an
/// agent to this machine, where the server it names may be a proxy. There the
/// person can let a second request in its body through, who sees it on the card.
async fn check_read_one_way(
    proxy: &crate::upstream_proxy::UpstreamProxy,
    request: &EditableRequest,
    target: Option<&RequestTargetOverride>,
    by: WrittenBy,
    looks_up: bool,
) -> Result<()> {
    let Err(why) = as_written::is_read_one_way(request) else {
        return Ok(());
    };
    let blocks = proxy.blocks_outside.is_some();
    let instead = if chain_asked_for(proxy, request, target)?.is_some() {
        if by == WrittenBy::Person && !blocks {
            return Ok(());
        }
        "The upstream proxy of this session reads it. As it is, it goes over https, which that \
         proxy does not read, or with the proxy turned off."
    } else if by == WrittenBy::Person
        || by == WrittenBy::AgentShown && !blocks && as_written::can_hold_another(request)
        || !leads_to_this_machine(proxy, request, target, looks_up).await?
    {
        return Ok(());
    } else if by == WrittenBy::Agent && !blocks && as_written::can_hold_another(request) {
        "The server on this machine may be a proxy. As it is, it goes from a Replay tab, where the \
         person is shown all of it."
    } else {
        "The server on this machine may be a proxy. As it is, only the person sends it, from Replay."
    };
    bail!(
        "A proxy could read another request in this one, so it is not sent as it is: {why}. \
         {instead}"
    )
}

/// Whether the body of what the agent sends can hold another request, once
/// Sniper has said the length that is left to it.
pub(crate) async fn can_hold_another(state: &AppState, request: &EditableRequest) -> bool {
    let mut request = request.clone();
    if state.ui_settings.snapshot().await.auto_content_length {
        as_written::say_length_of_body(&mut request);
    }
    as_written::can_hold_another(&request)
}

/// Whether what goes to `request` or `target` goes to this machine, where the
/// server may be a proxy. By a name only if it `looks_up`.
pub(crate) async fn leads_to_this_machine(
    proxy: &crate::upstream_proxy::UpstreamProxy,
    request: &EditableRequest,
    target: Option<&RequestTargetOverride>,
    looks_up: bool,
) -> Result<bool> {
    let (_, host, port) = connects_to(request, target)?;
    let (host, port) = proxy.elsewhere(&host, port).unwrap_or((host, port));
    let host = build_authority_without_port(&host);
    let anywhere_here = SocketAddr::from(([0, 0, 0, 0], port));
    Ok(host_belongs_to_this_machine(&host, anywhere_here.ip())
        || looks_up && name_leads_here(proxy, &host, anywhere_here).await)
}

/// Whether the agent may ask to send this: what is refused at the send brings
/// up no card. No name is looked up before the person has answered. `is_shown`
/// is whether the card shows all of it.
pub(crate) async fn check_agent_ask(
    state: &AppState,
    session: &SessionContext,
    request: &EditableRequest,
    target: Option<&RequestTargetOverride>,
    is_shown: bool,
) -> Result<()> {
    check_agent_target(state, session, false, (request, target), request).await?;
    let mut request = build_replay_exchange_request(request, target)?;
    if state.ui_settings.snapshot().await.auto_content_length {
        as_written::say_length_of_body(&mut request);
    }
    let proxy = session.runtime.upstream_proxy().await;
    let by = match is_shown {
        true => WrittenBy::AgentShown,
        false => WrittenBy::Agent,
    };
    check_read_one_way(&proxy, &request, target, by, false).await
}

/// Whether an edited held request may go out as it is written, with the length
/// of its body said where that is left to Sniper, and the note of that.
pub(crate) async fn check_edit(
    state: &AppState,
    proxy: &crate::upstream_proxy::UpstreamProxy,
    request: &mut EditableRequest,
    by_agent: bool,
) -> Result<Option<String>> {
    let says_length = state.ui_settings.snapshot().await.auto_content_length;
    let note = says_length.then(|| as_written::say_length_of_body(request));
    let by = match by_agent {
        true => WrittenBy::Agent,
        false => WrittenBy::Person,
    };
    check_read_one_way(proxy, request, None, by, true).await?;
    Ok(note.flatten())
}

/// Whether a rule wrote what the relay has a way of its own with: a second
/// `Host`, of which it sends one, or a `Connection`, which it takes out with what
/// that names. Such a request goes out as one that was edited.
fn rule_wrote_for_the_relay(client: &EditableRequest, changed: &EditableRequest) -> bool {
    fn named<'a>(
        request: &'a EditableRequest,
        name: &'a str,
    ) -> impl Iterator<Item = &'a String> + 'a {
        let headers = request.headers.iter();
        let named = headers.filter(move |header| header.name.eq_ignore_ascii_case(name));
        named.map(|header| &header.value)
    }
    named(changed, "host").count() > 1
        || !named(changed, "connection").eq(named(client, "connection"))
}

/// The bytes of an edited held request, as from Replay. `None` where the relay
/// still writes it: HTTP/2 without TLS has bytes of its own, and a connection
/// that is signed in, as NTLM does, is the one that the client's other requests
/// use. `agent_asked` is where the agent's edit went before the rules, and
/// `typed` has its headers then, with the places of those without a space.
async fn edit_as_written(
    state: &AppState,
    session: &SessionContext,
    proxy: &crate::upstream_proxy::UpstreamProxy,
    request: &mut EditableRequest,
    client_version: Version,
    agent_asked: Option<Vec<String>>,
    (typed, unspaced): (&[HeaderRecord], &[usize]),
    notes: &mut Vec<String>,
) -> Result<Option<AsWritten>> {
    let by_agent = agent_asked.is_some();
    if let Some(asked) = agent_asked {
        if destination(request) != asked {
            bail!(NAMED_BY_A_RULE);
        }
        // What it says was checked while it was held. A sign-in that the client
        // itself sends there is in no row before this request has one.
        let address = EditableRequest {
            path: "/".to_string(),
            headers: Vec::new(),
            body: String::new(),
            ..request.clone()
        };
        check_agent_target(state, session, true, (&*request, None), &address).await?;
    }
    // A rule can write a line break, which would start a header or a request.
    crate::api::validate_runnable_editable_request(request).map_err(anyhow::Error::msg)?;
    notes.extend(check_edit(state, proxy, request, by_agent).await?);
    if needs_its_own_connection(session.id(), request)
        || RelayedOver::for_client(client_version, request, proxy) == RelayedOver::Http2
    {
        *request = crate::api::canonicalize_intercept_forward_request(request.clone())
            .map_err(|why| anyhow!("This request cannot go out as it is written: {why}"))?;
        return Ok(None);
    }
    notes.extend(as_written::wrong_length_note(request));
    notes.extend(as_written::no_host_note(&request.headers));
    let unspaced = places_in(&request.headers, typed, unspaced);
    notes.extend(as_written::unspaced_note(&request.headers, &unspaced));
    let chain = chain_asked_for(proxy, request, None)?;
    Ok(Some(AsWritten::new(
        request,
        Version::HTTP_11,
        chain.as_deref().map(|server| (proxy, server)),
        &unspaced,
    )))
}

/// What a request that a page or a template chose never goes to: Sniper's own
/// listeners, and the ports that the browsers it opened are driven through.
pub(crate) fn own_addresses(state: &AppState) -> Vec<SocketAddr> {
    let driven = crate::browser::driver_ports().into_iter();
    let driven = driven.map(|port| SocketAddr::from(([127, 0, 0, 1], port)));
    state
        .own_listeners()
        .all()
        .into_iter()
        .chain(driven)
        .collect()
}

/// Whether `scheme://authority` reaches one of `own_addresses`, by address or
/// by a name that resolves to this machine.
pub(crate) async fn targets_own_listener(
    state: &AppState,
    session: &SessionContext,
    scheme: &str,
    authority: &str,
) -> bool {
    let Ok(uri) = Uri::builder()
        .scheme(scheme)
        .authority(authority)
        .path_and_query("/")
        .build()
    else {
        return true;
    };
    for listener in own_addresses(state) {
        if request_targets_own_listener(&uri, listener)
            || name_resolves_to_own_listener(session, &uri, listener).await
        {
            return true;
        }
    }
    false
}

/// The proxy listener of Sniper's that `uri` leads back to, by address or by
/// a name that resolves to this machine: the main listener or a session port.
/// Forwarding there would send the request round again and again.
async fn own_proxy_listener_for(
    state: &AppState,
    session: &SessionContext,
    uri: &Uri,
) -> Option<SocketAddr> {
    for listener in state.own_listeners().proxies() {
        if request_targets_own_listener(uri, listener)
            || name_resolves_to_own_listener(session, uri, listener).await
        {
            return Some(listener);
        }
    }
    None
}

const RENDER_RESOURCE_TIMEOUT: Duration = Duration::from_secs(15);
/// Largest single resource Render inlines. Each one sits in the page as a data:
/// URL, so its bytes are held more than once while the page is drawn.
pub(crate) const RENDER_RESOURCE_MAX_BYTES: usize = 5 * 1024 * 1024;

pub(crate) struct RenderResource {
    pub content_type: String,
    pub body: Bytes,
}

/// Fetch something a rendered page draws with, for Render's opt-in resource
/// loading. It goes out through the session's chain, bypass list and TLS setting
/// like Replay, so turning the option on never opens a connection the chain was
/// set up to avoid. Only what draws comes back (images, stylesheets, fonts), and
/// the request is not recorded in history.
pub(crate) async fn fetch_render_resource(
    session: &SessionContext,
    url: &str,
    own_listeners: Vec<SocketAddr>,
) -> Result<RenderResource> {
    let proxy = session.runtime.upstream_proxy().await;
    // Sniper's own request, not traffic it carries: it keeps the HTTP
    // client's `Accept: */*`.
    let client = proxy
        .apply(Client::builder())?
        .use_rustls_tls()
        .danger_accept_invalid_certs(session.runtime.upstream_insecure().await)
        .redirect(Policy::none())
        .connect_timeout(REPLAY_CONNECT_TIMEOUT)
        .timeout(RENDER_RESOURCE_TIMEOUT)
        .build()
        .context("failed to build render resource client")?;
    let mut current_url = url::Url::parse(url).context("invalid render resource URL")?;
    // No row tells this call from one of the server under test, and Check inputs
    // would take it for that.
    let oast = session.oast.payload_domain().await.ok();
    let check_destination = |url: &url::Url| -> Result<()> {
        let host = url.host_str().unwrap_or_default();
        let is_at = |oast: &String| host == oast || host.ends_with(&format!(".{oast}"));
        if oast.as_ref().is_some_and(is_at) {
            bail!("Render does not call the OAST server");
        }
        Ok(proxy.check_destination(host)?)
    };
    check_destination(&current_url)?;
    let mut response = client
        .get(current_url.as_str())
        .send()
        .await
        .map_err(|error| anyhow!(describe_upstream_error(error, current_url.as_str())))?;
    // Follow up to 5 redirects manually so every redirect hop is checked
    // against both lexical and DNS-resolved Sniper listener addresses.
    for _ in 0..5 {
        if !response.status().is_redirection() {
            break;
        }
        let Some(location) = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
        else {
            break;
        };
        let Ok(next_url) = current_url.join(location) else {
            break;
        };
        if !matches!(next_url.scheme(), "http" | "https") {
            break;
        }
        let Ok(next_uri) = next_url.as_str().parse::<Uri>() else {
            break;
        };
        let mut loops_back = false;
        for listener in &own_listeners {
            if request_targets_own_listener(&next_uri, *listener)
                || name_resolves_to_own_listener(session, &next_uri, *listener).await
            {
                loops_back = true;
                break;
            }
        }
        if loops_back {
            break;
        }
        check_destination(&next_url)?;
        current_url = next_url;
        response = client
            .get(current_url.as_str())
            .send()
            .await
            .map_err(|error| anyhow!(describe_upstream_error(error, current_url.as_str())))?;
    }
    if !response.status().is_success() {
        bail!("upstream answered {}", response.status());
    }
    let content_type = render_resource_content_type(response.headers())
        .context("not an image, stylesheet or font")?;
    let (body, ended) = read_response_body_limited(response, RENDER_RESOURCE_MAX_BYTES, true).await;
    ended.map(|_| RenderResource { content_type, body })
}

/// The media type of something Render may draw with, or None for anything that
/// could run (HTML, script) or is not drawn at all. Fonts are often served as
/// plain octet-stream, so that is let through too; the page only ever sees the
/// bytes as a data: URL inside a frame that runs nothing.
fn render_resource_content_type(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(http::header::CONTENT_TYPE)?.to_str().ok()?;
    let mime = value.split(';').next()?.trim().to_ascii_lowercase();
    let drawable = mime.starts_with("image/")
        || mime.starts_with("font/")
        || mime == "text/css"
        || mime == "application/octet-stream"
        || mime == "application/vnd.ms-fontobject"
        || mime.starts_with("application/font-")
        || mime.starts_with("application/x-font-");
    drawable.then_some(mime)
}

/// A second client that hands TLS to the platform instead of rustls.
///
/// rustls implements neither static-RSA key exchange nor the CBC cipher suites,
/// on purpose. A server that offers only those — still ordinary on internal and
/// long-lived stacks — therefore fails the handshake outright, and the proxy
/// reports a bare connection error for a host every browser on the machine can
/// reach. A testing proxy that cannot reach the host under test is useless, so a
/// connection failure gets one retry through the platform stack, which does
/// support them.
fn build_legacy_tls_client(
    upstream_insecure: bool,
    proxy: &crate::upstream_proxy::UpstreamProxy,
    timeouts: Option<RequestTimeouts>,
    as_written: Option<&AsWritten>,
    connects_to: Option<&Uri>,
    dialed: Option<&Uri>,
) -> Option<ProxyClient> {
    // A TLS compatibility retry must use the configured chain as well, and the
    // limits of the attempt it repeats: browser traffic has none, a Replay has
    // REPLAY_TIMEOUTS.
    let mut builder = proxy
        .apply(traffic_client_builder())
        .ok()?
        .redirect(Policy::none())
        .danger_accept_invalid_certs(upstream_insecure)
        .http1_only()
        .connect_timeout(REPLAY_CONNECT_TIMEOUT)
        // TLS 1.0 and 1.1 have to be asked for, and no other stack has them.
        .min_tls_version(reqwest::tls::Version::TLS_1_0)
        .use_native_tls();
    if let Some(as_written) = as_written {
        builder = as_written.on(builder);
    }
    if let Some(server) = connects_to {
        builder = builder.connects_to(server.clone());
    }
    if let Some(server) = dialed.and_then(Uri::authority) {
        builder = crate::upstream_proxy::dial_only(builder, server.as_str()).ok()?;
    }
    match timeouts {
        Some(timeouts) => timeouts.apply(builder),
        None => builder,
    }
    .build()
    .ok()
}

/// Whether a failed send is worth one more attempt over the platform TLS stack.
///
/// ponytail: `is_connect` also covers DNS and refused connections, so an
/// unreachable host costs one extra attempt. Narrowing it means string-matching
/// rustls' error text, which breaks on any rustls release; one wasted connect on
/// an already-failing request is the cheaper trade.
fn should_retry_over_legacy_tls(error: &reqwest::Error, scheme: Option<&str>) -> bool {
    scheme == Some("https") && error.is_connect()
}

/// Whether the server closed the connection under a request that is safe to
/// send again. A server that ends an idle connection can do so just as Sniper
/// puts the next request on it, and nobody has done anything wrong. A browser
/// sends such a request again by itself, but not when a proxy answers 502.
fn met_a_closing_connection(error: &reqwest::Error, method: &Method, body: &[u8]) -> bool {
    if !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) || !body.is_empty() {
        return false;
    }
    // A server that began to answer has taken the request.
    if error.answer_began().is_some() {
        return false;
    }
    // A TLS connection that ends without a close_notify. In the handshake it is
    // no end of a connection that was in use.
    if !error.is_connect() && is_unexpected_eof(error) {
        return true;
    }
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        let closed = cause
            .downcast_ref::<hyper::Error>()
            .is_some_and(hyper::Error::is_incomplete_message)
            || cause.downcast_ref::<std::io::Error>().is_some_and(|error| {
                matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
                )
            });
        if closed {
            return true;
        }
        source = cause.source();
    }
    false
}

const SENT_AGAIN_NOTE: &str =
    "The server closed the connection without an answer, so the request was sent again.";

/// reqwest renders only the head of its error chain, so a TLS handshake failure
/// arrives as "error sending request for url (...)" with the cause — the part
/// that says what is actually wrong — dropped. Walk the chain so the operator
/// sees it. That URL is reqwest's own reading, without its dot segments and with
/// `%27` for `'`: `url` is the one that was asked for.
fn describe_upstream_error(error: reqwest::Error, url: &str) -> String {
    format!("{}, for {url}", error_chain(&error.without_url()))
}

fn error_chain(error: &reqwest::Error) -> String {
    let mut parts = vec![error.to_string()];
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        let text = cause.to_string();
        if !parts.iter().any(|part| part == &text) {
            parts.push(text);
        }
        source = cause.source();
    }
    parts.join(": ")
}

/// What the alert means with which a server ended TLS for want of a client
/// certificate: its own name is all that the error has. And why its own
/// certificate was refused, or that it answered without TLS, which the second
/// try, over the platform's TLS, does not say on macOS.
fn tls_hint(error: &(dyn std::error::Error + 'static)) -> &'static str {
    use rustls::AlertDescription::{BadCertificate, CertificateRequired, HandshakeFailure};
    use rustls::CertificateError::*;
    let mut source = Some(error);
    while let Some(cause) = source {
        match cause.downcast_ref::<rustls::Error>() {
            Some(rustls::Error::AlertReceived(CertificateRequired | BadCertificate)) => {
                return ". The server wants a client certificate, and Sniper has none. Under TLS passthrough the client can show its own.";
            }
            Some(rustls::Error::AlertReceived(HandshakeFailure)) => {
                return ". The server may want a client certificate, and Sniper has none. Under TLS passthrough the client can show its own.";
            }
            Some(rustls::Error::InvalidMessage(rustls::InvalidMessage::InvalidContentType)) => {
                return ". The server did not answer in TLS. It may speak plain HTTP.";
            }
            Some(rustls::Error::InvalidCertificate(why)) => {
                return match why {
                    Expired | ExpiredContext { .. } => ". The server's certificate has expired.",
                    NotValidYet | NotValidYetContext { .. } => {
                        ". The server's certificate is not valid yet."
                    }
                    NotValidForName | NotValidForNameContext { .. } => {
                        ". The server's certificate is for another name."
                    }
                    UnknownIssuer => {
                        ". No authority that Sniper knows signed the server's certificate."
                    }
                    _ => "",
                };
            }
            _ => {}
        }
        // The source of an `io::Error` skips the error that it holds.
        source = match cause.downcast_ref::<std::io::Error>() {
            Some(io) => io.get_ref().map(|held| held as _),
            None => cause.source(),
        };
    }
    ""
}

/// A request as a line of the event log names it.
pub(crate) fn request_for_the_log(method: &str, host: &str, target: &str) -> String {
    let url = crate::model::url_as_written(host, &target_for_the_log(target));
    format!("{method} {url}")
}

/// A target as the event log may have it: without its query, and without the
/// user that one written as a whole URL can name.
pub(crate) fn target_for_the_log(target: &str) -> String {
    let (path, query) = target.split_at(target.find(['?', '#']).unwrap_or(target.len()));
    let mut kept = path.to_string();
    let server = match path.split_once("://") {
        Some((scheme, _)) => Some(scheme.len() + 3),
        None => (!path.starts_with('/')).then_some(0),
    };
    // `http://alice:p?w@host/`: the user goes on after the mark.
    if let Some(start) = server.filter(|start| !path[*start..].contains('/')) {
        let rest = query.split('/').next().unwrap_or_default();
        if rest.contains('@') {
            return format!("{}…", &path[..start]);
        }
    }
    if let Some((start, at)) = server.and_then(|start| Some((start, path[start..].rfind('@')?))) {
        kept.replace_range(start..start + at, "…");
    }
    if query.len() > 1 {
        kept = format!("{kept}{}…", &query[..1]);
    }
    kept
}

/// The note of a row whose connection went to another server than it says:
/// Connect elsewhere has one for its host.
pub(crate) fn connected_note(server: &Uri) -> Option<String> {
    let port = target_port(server)?;
    let scheme = match server.scheme_str()? {
        "wss" => "https",
        "ws" => "http",
        scheme => scheme,
    };
    let server = server_authority(scheme, server.host()?, port);
    Some(format!("Connected to {server}"))
}

/// The same for what `client` sent to `uri`, in the row of `host`. It knows the
/// server itself, whatever the settings say by now.
fn led_note(
    client: &ProxyClient,
    uri: &Uri,
    host: &str,
    sent: &std::result::Result<reqwest::Response, reqwest::Error>,
) -> Option<String> {
    if sent.as_ref().is_err_and(reqwest::Error::is_connect) {
        return None;
    }
    let server = client.dials(uri)?;
    let (host, port) = host_and_port(host, uri.scheme_str()?).ok()?;
    let is_its_own = server.host()?.trim_matches(['[', ']']) == host;
    (!is_its_own || server.port_u16() != Some(port))
        .then(|| connected_note(&server))
        .flatten()
}

/// The same for a tunnel or a WebSocket to `host`, which has no client.
async fn led_tunnel_note(session: &SessionContext, scheme: &str, host: &str) -> Option<String> {
    let uri = Uri::builder().scheme(scheme).authority(host);
    let uri = uri.path_and_query("/").build().ok()?;
    connected_note(&session.runtime.led_elsewhere(&uri).await?)
}

/// Logs that a request got no answer, and gives the text for its row and for
/// whoever sent it. The log leaves out what the query holds.
async fn log_unanswered(
    session: &SessionContext,
    error: reqwest::Error,
    // Of the first try, when `error` is of the second one: the platform's
    // words for the same alert do not say which it was.
    first_hint: &'static str,
    // Where the connection went: the URL can have another name.
    dialed: &str,
    sent_to: &Uri,
    path: &str,
    record_id: Uuid,
) -> String {
    let server = format!(
        "{}://{}",
        sent_to.scheme_str().unwrap_or("http"),
        sent_to
            .authority()
            .map_or("", |authority| authority.as_str())
    );
    let url = crate::model::url_as_written(&server, path);
    let hint = match tls_hint(&error) {
        "" if error.is_connect() => first_hint,
        hint => hint,
    };
    // Without its name, a chain that is down reads as a site that refuses, and
    // so does a server that the site is led to.
    let chain = session.runtime.upstream_proxy().await;
    let scheme = sent_to.scheme_str().unwrap_or("http");
    let mut through = String::new();
    if let Some((host, port)) = host_and_port(dialed, scheme)
        .ok()
        .filter(|_| error.is_connect())
    {
        if chain.is_way_to(&host, port) {
            let address = chain.url.rsplit("://").next().unwrap_or_default();
            through = format!("through the upstream proxy {address}: ");
        }
        if let Some((server, port)) = chain.elsewhere(&host, port) {
            let server = server_authority(scheme, &server, port);
            through.push_str(&format!("at {server}: "));
        }
    }
    let message = format!(
        "Upstream request failed: {through}{}{hint}",
        describe_upstream_error(error, &url)
    );
    let logged = message.replace(
        &url,
        &crate::model::url_as_written(&server, &target_for_the_log(path)),
    );
    session
        .event_log
        .push_about(
            EventLevel::Warn,
            "proxy",
            "Upstream request failed",
            logged,
            ("history", record_id),
        )
        .await;
    message
}

fn parse_replay_http_version(value: Option<&str>) -> Result<Option<Version>> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    match value {
        "HTTP/1.0" | "1.0" => Ok(Some(Version::HTTP_10)),
        "HTTP/1.1" | "1.1" => Ok(Some(Version::HTTP_11)),
        "HTTP/2" | "HTTP/2.0" | "2" | "2.0" => Ok(Some(Version::HTTP_2)),
        other => Err(anyhow!("unsupported replay http_version: {other}")),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_replay_client(
    upstream_insecure: bool,
    proxy: &crate::upstream_proxy::UpstreamProxy,
    request: &EditableRequest,
    target: Option<&RequestTargetOverride>,
    http_version: Option<Version>,
    timeouts: RequestTimeouts,
    as_written: Option<&AsWritten>,
    holds: Option<reqwest::HoldsEach>,
) -> Result<ProxyClient> {
    let mut builder = timeouts.apply(
        proxy
            .apply(traffic_client_builder())?
            .use_rustls_tls()
            .redirect(Policy::none())
            .danger_accept_invalid_certs(upstream_insecure),
    );
    if let Some(as_written) = as_written {
        builder = as_written.on(builder);
    }
    if let Some(holds) = holds {
        builder = builder.hold_writes(holds);
    }

    // Force HTTP version if specified
    match http_version {
        Some(Version::HTTP_10 | Version::HTTP_11) => {
            builder = builder.http1_only();
        }
        Some(Version::HTTP_2) => {
            builder = builder.http2_prior_knowledge();
        }
        Some(_) | None => {
            // Auto-negotiate (default)
        }
    }

    let server = build_replay_outbound_uri_authority(request, target)?;
    if let Some(address) = address_under_host_name(request, target)? {
        let address = (address.ip().to_string(), address.port());
        let led = proxy.elsewhere(&address.0, address.1);
        let (server, port) = led.unwrap_or(address);
        let server = crate::upstream_proxy::authority_of(&server, port);
        builder = crate::upstream_proxy::dial_only(builder, &server)?;
    }
    // HTTP/2 says `Host` where a URL says the server. An HTTP proxy that reads
    // the request would go by it.
    let is_http1 = http_version.is_some_and(|version| version < Version::HTTP_2);
    if !is_http1 && chain_asked_for(proxy, request, target)?.is_none() {
        let url = url_of_its_server(request, server.as_deref())?;
        let host = HeaderValue::from_str(host_as_written(request));
        if host.is_ok_and(|host| !host_is_authority_of(&host, &url)) {
            builder = builder.connects_to(url);
        }
    }

    builder
        .build()
        .context("failed to build replay HTTP client")
}

fn build_replay_exchange_request(
    request: &EditableRequest,
    target: Option<&RequestTargetOverride>,
) -> Result<EditableRequest> {
    crate::api::validate_runnable_editable_request(request).map_err(anyhow::Error::msg)?;
    let Some(target) = target else {
        return Ok(request.clone());
    };

    let target_host = target.host.trim();
    let target_port = target.port.trim();
    let target_scheme = target.scheme.trim();
    if target_host.is_empty() && target_port.is_empty() && target_scheme.is_empty() {
        return Ok(request.clone());
    }

    let mut rewritten = request.clone();
    if !target_scheme.is_empty() {
        rewritten.scheme = target_scheme.to_ascii_lowercase();
    }

    let request_authority = parse_request_authority(&request.host, &rewritten.scheme)?;
    let target_authority = if target_host.is_empty() {
        None
    } else {
        Some(parse_replay_target_authority(
            target_host,
            &rewritten.scheme,
        )?)
    };
    replay_target_port(
        target_port,
        &rewritten.scheme,
        target_authority
            .as_ref()
            .and_then(|authority| authority.port)
            .or(request_authority.port),
    )?;
    crate::api::validate_runnable_editable_request(&rewritten).map_err(anyhow::Error::msg)?;
    Ok(rewritten)
}

/// The host and port a target override connects to. Nothing when it names none.
fn replay_dial_target(
    request: &EditableRequest,
    target: Option<&RequestTargetOverride>,
) -> Result<Option<(String, u16)>> {
    let Some(target) = target else {
        return Ok(None);
    };
    if target.host.trim().is_empty() && target.port.trim().is_empty() {
        return Ok(None);
    }
    let request_authority = parse_request_authority(&request.host, &request.scheme)?;
    let target_authority = if target.host.trim().is_empty() {
        None
    } else {
        Some(parse_replay_target_authority(
            target.host.trim(),
            &request.scheme,
        )?)
    };
    let target_port = replay_target_port(
        target.port.trim(),
        &request.scheme,
        target_authority
            .as_ref()
            .and_then(|authority| authority.port)
            .or(request_authority.port),
    )?;
    let dial_host = target_authority.map_or(request_authority.host, |authority| authority.host);
    Ok(Some((dial_host, target_port)))
}

/// The address that a request over TLS connects to under the name in its `Host`,
/// which is then the name in its URL too: so one asks the server behind a CDN for
/// a site. A target of any other kind is named itself.
fn address_under_host_name(
    request: &EditableRequest,
    target: Option<&RequestTargetOverride>,
) -> Result<Option<SocketAddr>> {
    let dialed = replay_dial_target(request, target)?;
    let Some((host, port)) = dialed.filter(|_| request.scheme.eq_ignore_ascii_case("https")) else {
        return Ok(None);
    };
    let named = parse_request_authority(&request.host, &request.scheme)?.host;
    let address = host
        .parse()
        .ok()
        .filter(|_: &IpAddr| named.parse::<IpAddr>().is_err());
    Ok(address.map(|ip| SocketAddr::new(ip, port)))
}

/// The same name for a WebSocket of Replay, which makes its connection itself and
/// so gets there through an upstream proxy too. `None` if TLS has no such name.
pub(crate) fn websocket_name_at_address(url: &Uri, handshake: &[HeaderRecord]) -> Option<String> {
    let address = url.host()?.trim_matches(['[', ']']);
    address.parse::<IpAddr>().ok()?;
    let host = as_written::named(handshake, "host")?.value.trim();
    let named = parse_request_authority(host, "https").ok()?.host;
    let name = rustls::pki_types::ServerName::try_from(&*named);
    matches!(name, Ok(rustls::pki_types::ServerName::DnsName(_))).then_some(named)
}

/// The server in the URL of a request with a target of its own. The name in TLS,
/// the certificate that is checked and what a chain is asked for are those of
/// the URL, and `Host` is what the request says.
fn build_replay_outbound_uri_authority(
    request: &EditableRequest,
    target: Option<&RequestTargetOverride>,
) -> Result<Option<String>> {
    let Some((dial_host, target_port)) = replay_dial_target(request, target)? else {
        return Ok(None);
    };
    let request_authority = parse_request_authority(&request.host, &request.scheme)?;
    let request_port = request_authority
        .port
        .unwrap_or(default_port_for_scheme(&request.scheme)?);
    if dial_host.eq_ignore_ascii_case(&request_authority.host) && target_port == request_port {
        return Ok(None);
    }
    if address_under_host_name(request, target)?.is_some() {
        return Ok(Some(build_authority_without_port(&request_authority.host)));
    }
    Ok(Some(server_authority(
        &request.scheme,
        &dial_host,
        target_port,
    )))
}

/// The host of an authority and its port, the scheme's own where it says none.
fn host_and_port(authority: &str, scheme: &str) -> Result<(String, u16)> {
    let parsed = parse_request_authority(authority, scheme)?;
    let port = parsed
        .port
        .map_or_else(|| default_port_for_scheme(scheme), Ok)?;
    Ok((parsed.host, port))
}

fn parse_request_authority(authority: &str, scheme: &str) -> Result<ParsedAuthority> {
    let parsed = url::Url::parse(&format!("{scheme}://{authority}"))
        .with_context(|| format!("failed to parse request authority {authority}"))?;
    let host = parsed
        .host_str()
        // URL hosts retain IPv6 brackets; IpAddr and socket resolution do not.
        .map(|host| {
            host.trim_start_matches('[')
                .trim_end_matches(']')
                .to_string()
        })
        .ok_or_else(|| anyhow!("request is missing a valid authority"))?;
    Ok(ParsedAuthority {
        host,
        port: parsed.port(),
    })
}

fn parse_replay_target_authority(authority: &str, scheme: &str) -> Result<ParsedAuthority> {
    let authority = authority.trim();
    let normalized = if authority.contains(':')
        && !authority.starts_with('[')
        && authority.parse::<IpAddr>().is_ok()
    {
        format!("[{authority}]")
    } else {
        authority.to_string()
    };
    parse_request_authority(&normalized, scheme)
}

fn replay_target_port(target_port: &str, scheme: &str, request_port: Option<u16>) -> Result<u16> {
    if target_port.is_empty() {
        return Ok(request_port.unwrap_or(default_port_for_scheme(scheme)?));
    }

    let port = target_port
        .parse::<u16>()
        .with_context(|| format!("invalid replay target port: {target_port}"))?;
    if port == 0 {
        anyhow::bail!("invalid replay target port: {target_port}");
    }
    Ok(port)
}

fn default_port_for_scheme(scheme: &str) -> Result<u16> {
    match scheme.to_ascii_lowercase().as_str() {
        "https" => Ok(443),
        "http" => Ok(80),
        other => Err(anyhow!("unsupported request scheme for replay: {other}")),
    }
}

/// The host and the port of a target that names them.
pub(crate) fn host_of_target(target: &RequestTargetOverride, scheme: &str) -> Result<String> {
    let authority = parse_replay_target_authority(&target.host, scheme)?;
    let port = replay_target_port(target.port.trim(), scheme, authority.port)?;
    Ok(format!(
        "{}:{port}",
        build_authority_without_port(&authority.host)
    ))
}

fn build_authority_without_port(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') && !host.ends_with(']') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

struct ParsedAuthority {
    host: String,
    port: Option<u16>,
}

async fn handle_request(
    request: Request<Incoming>,
    state: Arc<AppState>,
    peer_addr: SocketAddr,
    bound: Option<Arc<SessionContext>>,
) -> Result<Response<Body>, Infallible> {
    let (session, _session_owner) = match bound {
        // A session port holds its session's one writable context, so its
        // requests never ask which session is active.
        Some(session) => {
            let owner = remember_active_proxy_session_owner(session.id(), PROXY_WORK_HTTP_REQUEST);
            (session, owner)
        }
        None => state.session_with_proxy_owner().await,
    };
    if_cut(|cut| cut.session = Some(session.clone()));
    let response = if request.method() == Method::CONNECT {
        handle_connect(request, state, session, peer_addr).await
    } else {
        handle_http(request, state, session, peer_addr).await
    };

    Ok(response)
}

fn cancelled_intercept_response(method: &str) -> Response<Body> {
    let mut response = text_response_for_method(
        StatusCode::SERVICE_UNAVAILABLE,
        "Proxy intercept cancelled for a forced session switch.".to_owned(),
        method,
    );
    response
        .headers_mut()
        .insert(CONNECTION, HeaderValue::from_static("close"));
    response
}

async fn run_abortable_intercept_wait<F: Future>(
    session_id: Uuid,
    future: F,
) -> std::result::Result<F::Output, futures_util::future::Aborted> {
    let task_id = Uuid::new_v4();
    let (abort, registration) = AbortHandle::new_pair();
    // Only the queue wait is cancellable, never transaction journaling. The
    // caller must not forward on cancellation, and leaves the row to the guard
    // that kept what was held.
    // Its service can also disappear on disconnect, so unregister on Drop.
    let _registration_guard =
        remember_session_task(session_id, task_id, PROXY_WORK_HTTP_REQUEST, abort);
    Abortable::new(future, registration).await
}

struct SessionTaskRegistration {
    session_id: Uuid,
    task_id: Uuid,
}

impl Drop for SessionTaskRegistration {
    fn drop(&mut self) {
        forget_session_task(self.session_id, self.task_id);
    }
}

async fn handle_connect(
    request: Request<Incoming>,
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    peer_addr: SocketAddr,
) -> Response<Body> {
    let started_at = Utc::now();
    let started = Instant::now();
    let request_http_version = request.version();
    let target = match connect_target(request.uri()) {
        Ok(target) => target,
        Err(error) => {
            warn!(%peer_addr, ?error, "invalid CONNECT target");
            return record_connect_rejection(
                &state,
                &session,
                request.uri(),
                request.headers(),
                started_at,
                started,
                StatusCode::BAD_REQUEST,
                error.to_string(),
                request_http_version,
            )
            .await;
        }
    };
    if let Err(error) = validate_connect_host_header(request.headers(), &target) {
        warn!(%peer_addr, ?error, target = %target, "invalid CONNECT Host header");
        return record_connect_rejection(
            &state,
            &session,
            request.uri(),
            request.headers(),
            started_at,
            started,
            StatusCode::BAD_REQUEST,
            error.to_string(),
            request_http_version,
        )
        .await;
    }
    // A passthrough tunnel carries whatever the client sends, so what another
    // machine may not reach is refused here as well as per request.
    let tunnel = Uri::builder()
        .scheme("http")
        .authority(target.as_str())
        .path_and_query("/")
        .build();
    if let Ok(uri) = &tunnel {
        if remote_client_is_refused(&state, &session, peer_addr.ip(), uri).await {
            return refuse_connect_once(
                &state,
                &session,
                request.uri(),
                request.headers(),
                started_at,
                started,
                StatusCode::FORBIDDEN,
                REMOTE_GUARDED_MESSAGE.to_string(),
                request_http_version,
            )
            .await;
        }
        // A tunnel to one of Sniper's own proxy listeners, the main one or a
        // session's port, comes back in as a local client.
        if let Some(proxy_addr) = own_proxy_listener_for(&state, &session, uri).await {
            return refuse_connect_once(
                &state,
                &session,
                request.uri(),
                request.headers(),
                started_at,
                started,
                StatusCode::LOOP_DETECTED,
                format!(
                    "CONNECT target resolves to Sniper's own proxy listener ({proxy_addr}); refusing to open a proxy loop."
                ),
                request_http_version,
            )
            .await;
        }
    }
    // Only a tunnel that is never read is refused here. One that Sniper reads
    // ends in Sniper: each request in it is refused with an answer the browser
    // shows, and History lists it whole.
    let passthrough = session.runtime.is_passthrough(&target).await;
    if passthrough {
        if let Err(refusal) = session
            .runtime
            .upstream_proxy()
            .await
            .check_destination(&target)
        {
            log_blocked_tunnel(&session, &refusal).await;
            return refuse_connect_once(
                &state,
                &session,
                request.uri(),
                request.headers(),
                started_at,
                started,
                StatusCode::FORBIDDEN,
                refusal.to_string(),
                request_http_version,
            )
            .await;
        }
    }
    let request_capture = MessageRecord::from_headers_and_body(
        request.headers(),
        &[],
        state.config.body_preview_bytes,
    );
    let upgrade = hyper::upgrade::on(request);

    if special_host::is_special_host(&target) {
        let state = state.clone();
        let session = session.clone();
        spawn_tracked_proxy_task(session.id(), PROXY_WORK_TUNNEL, async move {
            if let Err(error) = serve_special_host_tls(
                upgrade,
                state,
                session,
                target.clone(),
                request_capture,
                started_at,
                started,
                request_http_version,
            )
            .await
            {
                warn!(?error, "special host TLS handler failed");
            }
        });
    } else if passthrough {
        let authority = target
            .parse::<Authority>()
            .expect("validated CONNECT authority");
        let upstream = match dial_tunnel_target(&session, &authority).await {
            Ok(upstream) => upstream,
            Err(error) => {
                warn!(
                    %peer_addr,
                    ?error,
                    target = %target,
                    "passthrough tunnel upstream connect failed before CONNECT response"
                );
                let message =
                    format!("Passthrough tunnel failed to connect to upstream: {error:#}");
                let status = StatusCode::BAD_GATEWAY;
                let (response, answer) = synthetic_error_response(status, &message, &state);
                let record = with_record_http_versions(
                    TransactionRecord::tunnel(
                        started_at,
                        target.clone(),
                        Some(status.as_u16()),
                        started.elapsed().as_millis() as u64,
                        request_capture,
                        vec![message],
                    )
                    .with_response(answer),
                    Some(request_http_version),
                    Some(Version::HTTP_11),
                );
                insert_and_persist_quiet(
                    &state,
                    &session,
                    record,
                    "passthrough tunnel connect failure",
                )
                .await;
                return response;
            }
        };
        let state = state.clone();
        let session = session.clone();
        let target = target.clone();
        // Idle transport as a task; its relay holds the session while bytes
        // pass (`TunnelActivity`).
        spawn_tracked_proxy_task(session.id(), PROXY_WORK_TUNNEL, async move {
            if let Err(error) = serve_passthrough_tunnel(
                upgrade,
                upstream,
                state.clone(),
                session.clone(),
                target.clone(),
                request_capture,
                started_at,
                started,
                request_http_version,
                peer_addr,
            )
            .await
            {
                warn!(%peer_addr, ?error, target = %target, "passthrough tunnel failed");
            }
        });
    } else {
        let failure_state = state.clone();
        let failure_session = session.clone();
        let failure_target = target.clone();
        let failure_capture = request_capture.clone();
        let failure_started_at = started_at;
        let failure_started = started;
        let failure_request_http_version = request_http_version;

        spawn_tracked_proxy_task(session.id(), PROXY_WORK_TUNNEL, async move {
            if let Err(error) = serve_connect_tunnel(
                upgrade,
                state.clone(),
                session.clone(),
                target,
                request_capture,
                started_at,
                started,
                peer_addr,
                request_http_version,
            )
            .await
            {
                warn!(%peer_addr, ?error, target = %failure_target, "CONNECT tunnel failed");
                record_connect_tunnel(
                    &failure_state,
                    &failure_session,
                    failure_target,
                    failure_capture,
                    failure_started_at,
                    failure_started,
                    failure_request_http_version,
                    vec![format!("{error}; {AFTER_CONNECT_OK}")],
                    error.downcast_ref().cloned(),
                )
                .await;
            }
        });
    }

    Response::builder()
        .status(StatusCode::OK)
        .body(Body::empty())
        .unwrap_or_else(|_| {
            text_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to build CONNECT response",
            )
        })
}

async fn handle_http(
    request: Request<Incoming>,
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    peer_addr: SocketAddr,
) -> Response<Body> {
    handle_forwardable_request(request, state, session, peer_addr, "http", None, false).await
}

async fn handle_forwardable_request(
    mut request: Request<Incoming>,
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    peer_addr: SocketAddr,
    default_scheme: &str,
    authority_override: Option<String>,
    secure_special_host: bool,
) -> Response<Body> {
    let started_at = Utc::now();
    let started = Instant::now();
    let is_websocket = is_websocket_upgrade_headers(request.headers());
    if is_websocket {
        if let Some(message) =
            websocket_upgrade_validation_error(request.method(), request.headers())
        {
            return record_http_rejection(
                &state,
                &session,
                RejectedRequestIdentity::from_request(
                    request.method(),
                    request.uri(),
                    request.headers(),
                    default_scheme,
                    authority_override.as_deref(),
                ),
                request.headers(),
                &[],
                Some(request.version()),
                started_at,
                started,
                StatusCode::BAD_REQUEST,
                message.to_string(),
                "invalid websocket upgrade",
            )
            .await;
        }
    }
    let on_upgrade = is_websocket.then(|| hyper::upgrade::on(&mut request));
    let (mut parts, body) = request.into_parts();
    name_site_in_host(&mut parts, authority_override.is_some());
    if let Err(error) = validate_forwardable_host_headers(&parts.headers) {
        return record_http_rejection(
            &state,
            &session,
            RejectedRequestIdentity::from_request(
                &parts.method,
                &parts.uri,
                &parts.headers,
                default_scheme,
                authority_override.as_deref(),
            ),
            &parts.headers,
            &[],
            Some(parts.version),
            started_at,
            started,
            StatusCode::BAD_REQUEST,
            error.to_string(),
            "invalid Host header",
        )
        .await;
    }
    let absolute_uri = match resolve_absolute_uri(
        &parts.uri,
        &parts.headers,
        default_scheme,
        authority_override.as_deref(),
        parts.extensions.get::<AskedName>(),
    ) {
        Ok(uri) => uri,
        Err(error) => {
            return record_http_rejection(
                &state,
                &session,
                RejectedRequestIdentity::from_request(
                    &parts.method,
                    &parts.uri,
                    &parts.headers,
                    default_scheme,
                    authority_override.as_deref(),
                ),
                &parts.headers,
                &[],
                Some(parts.version),
                started_at,
                started,
                StatusCode::BAD_REQUEST,
                error.to_string(),
                "invalid proxy request uri",
            )
            .await
        }
    };
    if remote_client_is_refused(&state, &session, peer_addr.ip(), &absolute_uri).await {
        return refuse_http_once(
            &state,
            &session,
            RejectedRequestIdentity::from_absolute_uri(&parts.method, &absolute_uri),
            &parts.headers,
            Some(parts.version),
            started_at,
            started,
            StatusCode::FORBIDDEN,
            REMOTE_GUARDED_MESSAGE.to_string(),
            "remote client guard",
        )
        .await;
    }
    if let Some(proxy_addr) = own_proxy_listener_for(&state, &session, &absolute_uri).await {
        return refuse_http_once(
            &state,
            &session,
            RejectedRequestIdentity::from_absolute_uri(&parts.method, &absolute_uri),
            &parts.headers,
            Some(parts.version),
            started_at,
            started,
            StatusCode::LOOP_DETECTED,
            format!(
                "Request targets Sniper's own proxy listener ({proxy_addr}); refusing to forward to avoid a proxy loop. Point the client at a real destination, or open http://sniper for the certificate portal."
            ),
            "proxy loop guard",
        )
        .await;
    }

    if let Err(message) = validate_supported_transfer_encoding(&parts.headers) {
        return record_http_rejection(
            &state,
            &session,
            RejectedRequestIdentity::from_absolute_uri(&parts.method, &absolute_uri),
            &parts.headers,
            &[],
            Some(parts.version),
            started_at,
            started,
            StatusCode::BAD_REQUEST,
            message,
            "unsupported request transfer encoding",
        )
        .await;
    }
    let max_preview = state.config.body_preview_bytes;
    let mut body = body;
    // What asks Sniper itself is not passed on, whatever its size.
    let passes = on_upgrade.is_none()
        && !special_host::is_special_host(absolute_uri.host().unwrap_or_default());
    let (request_bytes, live) = if passes && LiveBody::fits(&session, &parts, &absolute_uri).await {
        let live = LiveBody::new(Bytes::new(), body, parts.version, max_preview);
        (Bytes::new(), Some(live))
    } else {
        match collect_body(&mut body).await {
            Ok(bytes) => (bytes, None),
            Err(BodyCollectionError::TooLarge { read, .. }) if passes => {
                let live = LiveBody::new(read, body, parts.version, max_preview);
                (Bytes::new(), Some(live))
            }
            Err(BodyCollectionError::Ended { error, read }) => {
                warn!(%peer_addr, ?error, "a request ended before its body did");
                let request = editable_request_from_parts(&parts, &read, &absolute_uri);
                return answer_a_cut_upload(
                    state,
                    session,
                    parts,
                    request,
                    BodyCollectionError::Read(error).to_string(),
                    (started_at, started),
                );
            }
            Err(error) => {
                warn!(%peer_addr, ?error, "failed to read request body");
                let status = error.status();
                return record_http_rejection(
                    &state,
                    &session,
                    RejectedRequestIdentity::from_absolute_uri(&parts.method, &absolute_uri),
                    &parts.headers,
                    &[],
                    Some(parts.version),
                    started_at,
                    started,
                    status,
                    error.to_string(),
                    "proxy request body rejected",
                )
                .await;
            }
        }
    };

    if_cut(|cut| cut.body = request_bytes.clone());

    // Each step on the way of a request is boxed: held in one another, they need
    // more than the 2 MB of stack that a thread has in a debug build.
    if let Some(on_upgrade) = on_upgrade {
        return Box::pin(forward_websocket_request(
            parts,
            request_bytes,
            absolute_uri,
            on_upgrade,
            state,
            session,
            peer_addr,
            started_at,
            started,
            secure_special_host,
        ))
        .await;
    }

    Box::pin(forward_http_request(
        parts,
        request_bytes,
        live,
        absolute_uri,
        state,
        session,
        peer_addr,
        started_at,
        started,
        secure_special_host,
    ))
    .await
}

/// The URL may name the site alone, and the tunnel only where it goes.
fn name_site_in_host(parts: &mut Parts, in_tunnel: bool) {
    if let Some(authority) = parts.uri.authority() {
        parts.headers = with_host(std::mem::take(&mut parts.headers), authority.as_str());
    }
    // HTTP/2 names the site in the URI, as HTTP/1.1 does in `Host`. In a tunnel
    // neither decides where the request goes.
    if in_tunnel && parts.version == Version::HTTP_2 {
        if let Some(path) = parts.uri.path_and_query().cloned() {
            parts.uri = path.into();
        }
    }
}

#[derive(Debug)]
enum BodyCollectionError {
    /// With what was read of it. The rest is still to come.
    TooLarge {
        limit: usize,
        read: Bytes,
    },
    /// The connection ended before the body did. With what came of it.
    Ended {
        error: String,
        read: Bytes,
    },
    Read(String),
}

impl BodyCollectionError {
    fn status(&self) -> StatusCode {
        match self {
            Self::TooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
            Self::Ended { .. } | Self::Read(_) => StatusCode::BAD_REQUEST,
        }
    }
}

impl std::fmt::Display for BodyCollectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge { limit, .. } => {
                write!(f, "request body exceeds {} bytes", limit)
            }
            Self::Ended { error, .. } | Self::Read(error) => {
                write!(f, "body collection failed: {error}")
            }
        }
    }
}

async fn collect_body(body: &mut Incoming) -> std::result::Result<Bytes, BodyCollectionError> {
    let mut bytes = BytesMut::new();
    while let Some(frame) = body.frame().await {
        let frame = match frame {
            Ok(frame) => frame,
            Err(error) if is_the_end_of_a_connection(&error) => {
                return Err(BodyCollectionError::Ended {
                    error: error.to_string(),
                    read: bytes.freeze(),
                })
            }
            Err(error) => return Err(BodyCollectionError::Read(error.to_string())),
        };
        if let Ok(data) = frame.into_data() {
            bytes.extend_from_slice(&data);
            if bytes.len() > MAX_PROXY_REQUEST_BODY_BYTES {
                return Err(BodyCollectionError::TooLarge {
                    limit: MAX_PROXY_REQUEST_BODY_BYTES,
                    read: bytes.freeze(),
                });
            }
        }
    }
    Ok(bytes.freeze())
}

/// Whether the connection ended under a body. The client of one that is written
/// wrong is there, and reads why.
fn is_the_end_of_a_connection(error: &hyper::Error) -> bool {
    let cause = std::error::Error::source(error);
    cause
        .and_then(|cause| cause.downcast_ref::<std::io::Error>())
        .is_some_and(|cause| {
            use std::io::ErrorKind::*;
            matches!(
                cause.kind(),
                UnexpectedEof | ConnectionReset | ConnectionAborted | BrokenPipe
            )
        })
}

/// How long the word that a client is gone may take to come back.
const CUT_UPLOAD_PAUSE: Duration = Duration::from_millis(250);

/// Refuses an upload that ended before its body did, and makes its row. A
/// client that closed its connection looks like one that closed its sending
/// half alone and reads the answer. Only the first has a socket that takes
/// nothing more once a part of the answer has come there, so the answer goes
/// out in two parts, and hyper drops one that it cannot send.
fn answer_a_cut_upload(
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    client: Parts,
    request: EditableRequest,
    message: String,
    since: (chrono::DateTime<Utc>, Instant),
) -> Response<Body> {
    // The task below makes the row.
    if_cut(|cut| cut.note = None);
    let (says, hears) = tokio::sync::mpsc::channel::<String>(1);
    let (first, last) = message.split_at(message.len() - 1);
    let parts = [first.to_string(), last.to_string()];
    let id = session.id();
    spawn_tracked_proxy_task(id, PROXY_WORK_CAPTURE_TASK, async move {
        for part in parts {
            let _ = says.send(part).await;
            tokio::time::sleep(CUT_UPLOAD_PAUSE).await;
        }
        // The pauses are no part of how long it took.
        let since = (since.0, since.1 + CUT_UPLOAD_PAUSE * 2);
        if says.is_closed() {
            let note = CLIENT_LEFT_IN_UPLOAD_NOTE;
            // It makes the row as it goes.
            KeepsUnansweredRequest::of(&state, &session, &request, since, Some(&client), note)
                .await;
            return;
        }
        drop(says);
        let (started_at, started) = since;
        record_http_rejection(
            &state,
            &session,
            RejectedRequestIdentity::of_editable(&request),
            &client.headers,
            &request.body_bytes(),
            Some(client.version),
            started_at,
            started,
            StatusCode::BAD_REQUEST,
            message,
            "proxy request body rejected",
        )
        .await;
    });
    let parts = futures_util::stream::unfold(hears, |mut hears| async {
        let part = hears.recv().await?;
        Some((Ok::<_, std::convert::Infallible>(part), hears))
    });
    let mut answer = text_response(StatusCode::BAD_REQUEST, "");
    answer.headers_mut().remove(CONTENT_LENGTH);
    *answer.body_mut() = Body::from_stream(parts);
    answer
}

/// The body of a request that is passed on as it comes, and what is kept of it:
/// one that is over the limit, and that of a gRPC call. The client may wait for
/// an answer there before it says more, so to read such a body to its end first
/// is to wait for ever.
struct LiveBody {
    body: reqwest::Body,
    heard: Heard,
    over_limit: bool,
}

type Heard = Arc<Mutex<HeardBody>>;

#[derive(Default)]
struct HeardBody {
    /// The first bytes, as many as a row keeps. Whoever looks at them holds
    /// their `Arc`, and the body goes on meanwhile.
    first: Arc<Vec<u8>>,
    size: usize,
    /// The size that its `Content-Length` gives.
    promised: Option<usize>,
    /// The client left in the middle of it.
    broke_off: bool,
    /// All of it was given on.
    whole: bool,
}

impl LiveBody {
    fn new(read: Bytes, rest: Incoming, version: Version, max_preview: usize) -> Self {
        // A site that is down takes nothing, and the row has this nevertheless.
        let mut first = Vec::new();
        append_body_preview(&mut first, &read, max_preview);
        let rest_size = hyper::body::Body::size_hint(&rest).exact();
        let heard = Arc::new(Mutex::new(HeardBody {
            first: Arc::new(first),
            size: read.len(),
            promised: rest_size.map(|rest| read.len() + rest as usize),
            broke_off: false,
            whole: false,
        }));
        let over_limit = !read.is_empty();
        let body = ReadOn {
            read,
            rest,
            over_h2: version == Version::HTTP_2,
            heard: heard.clone(),
            max_preview,
        };
        Self {
            body: reqwest::Body::wrap(body),
            heard,
            over_limit,
        }
    }

    /// Whether this is a gRPC call that nothing here has to read first:
    /// Intercept shows a whole request. A rule never runs on the body of one.
    async fn fits(session: &SessionContext, parts: &Parts, absolute_uri: &Uri) -> bool {
        if parts.version != Version::HTTP_2 || !is_grpc(&parts.headers) {
            return false;
        }
        let request = editable_request_from_parts(parts, &Bytes::new(), absolute_uri);
        !holds_request(session, &request).await
            && !special_host::is_special_host(&request.host)
            && !should_buffer_for_response_intercept(session, &request).await
    }
}

/// What was read of a body, and then the rest of it. It says its size, so that
/// a `Content-Length` goes on to the site and does not turn into chunks.
struct ReadOn {
    read: Bytes,
    rest: Incoming,
    over_h2: bool,
    heard: Heard,
    max_preview: usize,
}

impl hyper::body::Body for ReadOn {
    type Data = Bytes;
    type Error = axum::BoxError;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<std::result::Result<Frame<Bytes>, axum::BoxError>>> {
        if !self.read.is_empty() {
            let read = std::mem::take(&mut self.read);
            let ended = self.rest.is_end_stream();
            (self.heard.lock().unwrap_or_else(|it| it.into_inner())).whole = ended;
            return std::task::Poll::Ready(Some(Ok(Frame::data(read))));
        }
        let frame = std::task::ready!(std::pin::Pin::new(&mut self.rest).poll_frame(context));
        let frame = match frame {
            // hyper tells of a stream that its client cancelled as of one that
            // ended, and the server would take the part for the whole.
            None if self.over_h2 && !self.rest.is_end_stream() => {
                Some(Err("the client cancelled its request".into()))
            }
            frame => frame.map(|frame| frame.map_err(Into::into)),
        };
        let ended = self.rest.is_end_stream();
        let mut heard = self.heard.lock().unwrap_or_else(|error| error.into_inner());
        match &frame {
            Some(Ok(frame)) => {
                if let Some(data) = frame.data_ref() {
                    heard.size = heard.size.saturating_add(data.len());
                    append_body_preview(Arc::make_mut(&mut heard.first), data, self.max_preview);
                }
            }
            Some(Err(_)) => heard.broke_off = true,
            None => {}
        }
        heard.whole = frame.is_none() || ended && !heard.broke_off;
        drop(heard);
        std::task::Poll::Ready(frame)
    }

    fn is_end_stream(&self) -> bool {
        self.read.is_empty() && self.rest.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        match self.rest.size_hint().exact() {
            Some(rest) => SizeHint::with_exact(rest + self.read.len() as u64),
            None => SizeHint::default(),
        }
    }
}

/// Local IP addresses across every interface on this host. Shared by listeners
/// that must distinguish same-machine traffic from connections made by another
/// host.
pub(crate) fn local_interface_ips() -> Vec<IpAddr> {
    #[cfg(test)]
    if let Some(ips) = TEST_INTERFACE_IPS.with(|ips| ips.borrow().clone()) {
        return ips;
    }
    platform_interface_ips()
}

#[cfg(test)]
thread_local! {
    static TEST_INTERFACE_IPS: std::cell::RefCell<Option<Vec<IpAddr>>> =
        const { std::cell::RefCell::new(None) };
}

/// Runs `run` on this thread as on a machine whose interfaces have `ips`.
#[cfg(test)]
pub(crate) fn with_interface_ips<T>(ips: Vec<IpAddr>, run: impl FnOnce() -> T) -> T {
    TEST_INTERFACE_IPS.with(|slot| *slot.borrow_mut() = Some(ips));
    let result = run();
    TEST_INTERFACE_IPS.with(|slot| *slot.borrow_mut() = None);
    result
}

#[cfg(unix)]
fn platform_interface_ips() -> Vec<IpAddr> {
    use std::net::{Ipv4Addr, Ipv6Addr};

    let mut addrs = Vec::new();
    // SAFETY: getifaddrs allocates a linked list we walk read-only and free via
    // freeifaddrs; every pointer is null-checked before dereference.
    unsafe {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifap) != 0 {
            return addrs;
        }
        let mut cur = ifap;
        while !cur.is_null() {
            let ifa = &*cur;
            if !ifa.ifa_addr.is_null() {
                match (*ifa.ifa_addr).sa_family as i32 {
                    libc::AF_INET => {
                        let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                        // s_addr is in network byte order; to_ne_bytes yields the
                        // in-memory octets [a, b, c, d] regardless of host endianness.
                        addrs.push(IpAddr::V4(Ipv4Addr::from(
                            sin.sin_addr.s_addr.to_ne_bytes(),
                        )));
                    }
                    libc::AF_INET6 => {
                        let sin6 = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                        addrs.push(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr)));
                    }
                    _ => {}
                }
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(ifap);
    }
    addrs
}

#[cfg(windows)]
fn platform_interface_ips() -> Vec<IpAddr> {
    use std::net::{Ipv4Addr, Ipv6Addr};
    use windows_sys::Win32::{
        Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR},
        NetworkManagement::IpHelper::{
            GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
            GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
        },
        Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6},
    };

    let mut size = 15 * 1024u32;
    for _ in 0..3 {
        // u64 supplies the alignment required by IP_ADAPTER_ADDRESSES. Keep
        // the buffer alive while walking the linked lists owned by Windows.
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let first = buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: the buffer has at least `size` bytes and proper alignment;
        // all pointers returned by the API are consumed before it is dropped.
        unsafe {
            let result = GetAdaptersAddresses(
                AF_UNSPEC as u32,
                GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER,
                std::ptr::null(),
                first,
                &mut size,
            );
            if result == ERROR_BUFFER_OVERFLOW {
                continue;
            }
            if result != NO_ERROR {
                return Vec::new();
            }
            let mut ips = Vec::new();
            let mut adapter = first;
            while !adapter.is_null() {
                let mut address = (*adapter).FirstUnicastAddress;
                while !address.is_null() {
                    let socket = (*address).Address.lpSockaddr;
                    let length = (*address).Address.iSockaddrLength as usize;
                    if !socket.is_null() {
                        match (*socket).sa_family {
                            AF_INET if length >= std::mem::size_of::<SOCKADDR_IN>() => {
                                let socket = &*socket.cast::<SOCKADDR_IN>();
                                ips.push(IpAddr::V4(Ipv4Addr::from(
                                    socket.sin_addr.S_un.S_addr.to_ne_bytes(),
                                )));
                            }
                            AF_INET6 if length >= std::mem::size_of::<SOCKADDR_IN6>() => {
                                let socket = &*socket.cast::<SOCKADDR_IN6>();
                                ips.push(IpAddr::V6(Ipv6Addr::from(socket.sin6_addr.u.Byte)));
                            }
                            _ => {}
                        }
                    }
                    address = (*address).Next;
                }
                adapter = (*adapter).Next;
            }
            return ips;
        }
    }
    Vec::new()
}

pub(crate) fn host_belongs_to_this_machine(host: &str, bound_ip: IpAddr) -> bool {
    // Read the host as the outbound client will. WHATWG's parser, which reqwest
    // uses, takes `127.1`, `0` and `0x7f.1` for IPv4 addresses and drops a
    // trailing dot; Rust's own parser takes none of them, so each reached this
    // listener as another host and the loop below was never caught.
    let ip = match url::Host::parse(host) {
        Ok(url::Host::Ipv4(ip)) => IpAddr::V4(ip),
        Ok(url::Host::Ipv6(ip)) => ip.to_canonical(),
        Ok(url::Host::Domain(name)) => {
            let clean = name.trim_end_matches('.');
            return clean == "localhost" || clean.ends_with(".localhost");
        }
        Err(_) => return false,
    };
    ip_belongs_to_this_machine(ip, bound_ip)
}

pub(crate) fn ip_belongs_to_this_machine(ip: IpAddr, bound_ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    let bound_ip = bound_ip.to_canonical();
    if ip.is_loopback() || ip.is_unspecified() {
        return true;
    }
    if bound_ip.is_unspecified() {
        local_interface_ips().iter().any(|local| *local == ip)
    } else {
        ip == bound_ip
    }
}

fn target_port(uri: &Uri) -> Option<u16> {
    uri.authority()?.port_u16().or_else(|| {
        uri.scheme_str()
            .and_then(|scheme| default_port_for_scheme(scheme).ok())
    })
}

const REMOTE_GUARDED_MESSAGE: &str =
    "Sniper listens on this port, so another machine cannot reach it through the proxy, by address or by name.";

/// What a client on another machine is refused through the proxy: a port Sniper
/// listens on, at any address of this machine. The UI trusts a connection from
/// this machine, and the proxy's own outbound one is such a connection, so a
/// phone using a proxy bound beyond loopback would otherwise reach the UI's API
/// past `remote_ui_auth_guard`. A tunnel to the proxy's own port arrives there as
/// a local client and goes on to the UI the same way. The loopback ports a
/// browser Sniper opened is driven through (`browser::driver_ports`) hand over
/// its logged-in sessions.
///
/// Any address of this machine counts: a UI on every interface is announced as
/// 127.0.0.1 and answers, and trusts this machine, on the others. A name on one
/// of these ports is refused without a lookup, because the connection looks the
/// name up again and an answer checked here says nothing about where it lands.
///
/// A client on this machine reaches these directly anyway, and the browser Sniper
/// opens sends loopback traffic through the proxy, the UI included; other local
/// ports, a dev server for one, stay open to a phone.
fn remote_client_targets(client: IpAddr, uri: &Uri, ports: &[u16]) -> bool {
    if client.to_canonical().is_loopback() {
        return false;
    }
    let Some(authority) = uri.authority() else {
        return false;
    };
    if !target_port(uri).is_some_and(|port| ports.contains(&port)) {
        return false;
    }
    // Sniper answers its own page itself and never dials it.
    if special_host::is_special_host(authority.host()) {
        return false;
    }
    let anywhere = IpAddr::from(std::net::Ipv4Addr::UNSPECIFIED);
    match url::Host::parse(authority.host()) {
        Ok(url::Host::Ipv4(ip)) => ip_belongs_to_this_machine(ip.into(), anywhere),
        Ok(url::Host::Ipv6(ip)) => ip_belongs_to_this_machine(ip.to_canonical(), anywhere),
        Ok(url::Host::Domain(_)) | Err(_) => true,
    }
}

/// `remote_client_targets` for the ports that only Sniper has now: the UI, its
/// proxy listeners and the driver ports of the browsers it opened.
async fn remote_client_reaches_guarded(state: &AppState, client: IpAddr, uri: &Uri) -> bool {
    if client.to_canonical().is_loopback() {
        return false;
    }
    let mut ports: Vec<u16> = state
        .own_listeners()
        .refused_to_remote()
        .iter()
        .map(SocketAddr::port)
        .collect();
    ports.extend(crate::browser::driver_ports());
    remote_client_targets(client, uri, &ports)
}

/// Whether a client on another machine asks for one of the ports below, by the
/// server that it names or by the one that Connect elsewhere leads it to.
async fn remote_client_is_refused(
    state: &AppState,
    session: &SessionContext,
    client: IpAddr,
    uri: &Uri,
) -> bool {
    let led = session.runtime.led_elsewhere(uri).await;
    for uri in [Some(uri), led.as_ref()].into_iter().flatten() {
        if remote_client_reaches_guarded(state, client, uri).await
            || remote_client_reaches_relay(state, session, client, uri).await
        {
            return true;
        }
    }
    false
}

/// What a client on another machine is refused as well: the port of a TCP or
/// UDP relay listener, where the target is this machine. The proxy's
/// connection would arrive at the relay from this machine, which a relay that
/// listens for this machine only, or for listed devices, lets in.
///
/// A relay often takes the port of the service it relays, 443 for a TLS relay.
/// So, unlike the ports of `remote_client_reaches_guarded`, a name on a relay's
/// port is looked up and refused only when it is this machine. With every name
/// refused, each HTTPS request a phone made got 403 while a relay listened on
/// 443.
// ponytail: looked up once, as in `name_resolves_to_own_listener`, so DNS that
// answers differently on the connect still reaches the relay. That client is
// relayed to the relay's own target then, and to nothing else of Sniper's.
async fn remote_client_reaches_relay(
    state: &AppState,
    session: &SessionContext,
    client: IpAddr,
    uri: &Uri,
) -> bool {
    for relay in state.own_listeners().relays() {
        // An address of this machine, a name, or a host that does not parse.
        if !remote_client_targets(client, uri, &[relay.port()]) {
            continue;
        }
        let named = uri.authority().is_some_and(|authority| {
            matches!(url::Host::parse(authority.host()), Ok(url::Host::Domain(_)))
        });
        if !named || resolves_to_own_listener(session, uri, relay).await {
            return true;
        }
    }
    false
}

/// True when `uri` resolves back to the proxy's own listener, which would make
/// the proxy forward the request to itself and spin in a tight loop until the
/// process exhausts sockets. Port must match the listener; only then is the
/// (potentially costly) host check performed.
pub(crate) fn request_targets_own_listener(uri: &Uri, proxy_addr: SocketAddr) -> bool {
    uri.authority().is_some_and(|authority| {
        target_port(uri) == Some(proxy_addr.port())
            && host_belongs_to_this_machine(authority.host(), proxy_addr.ip())
    })
}

/// A name the request would reach this listener by: `localtest.me` resolves to
/// 127.0.0.1 for anyone, so any page browsed through Sniper could start the loop
/// with one fetch. Only a name on the listener's port is looked up, and only
/// where this machine makes the connection: directly, or through a chain that
/// runs on this machine and so connects from it. A chain elsewhere resolves the
/// name itself and comes here, if at all, as the other machine it is.
///
/// The server that Connect elsewhere leads the request to is looked at as well,
/// an address too: the caller has seen the one that `uri` names alone.
async fn name_resolves_to_own_listener(
    session: &SessionContext,
    uri: &Uri,
    proxy_addr: SocketAddr,
) -> bool {
    if let Some(led) = session.runtime.led_elsewhere(uri).await {
        if request_targets_own_listener(&led, proxy_addr)
            || resolves_to_own_listener(session, &led, proxy_addr).await
        {
            return true;
        }
    }
    resolves_to_own_listener(session, uri, proxy_addr).await
}

// ponytail: checks the name once, so DNS that answers differently on the
// connect (rebinding) still loops; a reqwest resolver that refuses the
// listener's address would close that.
async fn resolves_to_own_listener(
    session: &SessionContext,
    uri: &Uri,
    proxy_addr: SocketAddr,
) -> bool {
    let Some(authority) = uri.authority() else {
        return false;
    };
    if target_port(uri) != Some(proxy_addr.port()) {
        return false;
    }
    let chain = session.runtime.upstream_proxy().await;
    name_leads_here(&chain, authority.host(), proxy_addr).await
}

/// Whether `host` is a name that leads to this machine at the address of `at`.
/// A chain on another machine looks the name up there.
async fn name_leads_here(
    chain: &crate::upstream_proxy::UpstreamProxy,
    host: &str,
    at: SocketAddr,
) -> bool {
    let Ok(url::Host::Domain(name)) = url::Host::parse(host) else {
        return false;
    };
    if chain.enabled && !chain.bypasses(&name) && !chain.is_on_this_machine() {
        return false;
    }
    let lookup = tokio::net::lookup_host((name.as_str(), at.port()));
    let Ok(Ok(mut addresses)) = tokio::time::timeout(LOOP_LOOKUP_TIMEOUT, lookup).await else {
        return false;
    };
    let here = addresses.any(|address| ip_belongs_to_this_machine(address.ip(), at.ip()));
    here
}

const LOOP_LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);

fn resolve_absolute_uri(
    uri: &Uri,
    headers: &HeaderMap,
    default_scheme: &str,
    authority_override: Option<&str>,
    asked: Option<&AskedName>,
) -> Result<Uri> {
    if uri.scheme().is_some() && uri.authority().is_some() {
        validate_authority_for_client_input(
            uri.authority()
                .context("absolute-form request URI is missing authority")?,
            "absolute-form request authority",
        )?;
        if let Some(authority_override) = authority_override {
            let target = validate_absolute_uri_matches_authority_override(
                uri,
                default_scheme,
                authority_override,
                asked,
            )?;
            if let Some(target) = target {
                let mut parts = uri.clone().into_parts();
                parts.authority = Some(target);
                return Ok(Uri::from_parts(parts)?);
            }
        }
        return Ok(uri.clone());
    }

    let authority = if let Some(authority) = authority_override {
        parse_client_authority(authority, "CONNECT tunnel authority")?.to_string()
    } else {
        let host_header = headers
            .get(HOST)
            .context("missing Host header for origin-form request")?
            .to_str()
            .context("invalid Host header")?;
        parse_client_authority(host_header, "Host header")?.to_string()
    };
    let path = uri
        .path_and_query()
        .map(|value| value.as_str())
        .unwrap_or("/");
    if path == "*" {
        bail!("star-form request targets are not supported by proxy forwarding");
    }

    Uri::builder()
        .scheme(default_scheme)
        .authority(authority)
        .path_and_query(path)
        .build()
        .map_err(|error| anyhow!("failed to build absolute URI: {error}"))
}

/// `Host` may name another site than the one the request goes to: that is how a
/// server's other sites are looked for. It is sent as it is written, and never
/// decides where the request goes when the URL or the tunnel does.
fn validate_forwardable_host_headers(headers: &HeaderMap) -> Result<()> {
    let mut host_headers = headers.get_all(HOST).iter();
    let host_header = host_headers.next();
    if host_headers.next().is_some() {
        bail!("multiple Host headers are not supported");
    }
    if let Some(host_header) = host_header {
        let host_header = host_header.to_str().context("invalid Host header")?;
        parse_client_authority(host_header, "Host header")?;
    }
    Ok(())
}

/// Gives the tunnel's own authority where the URI names what the client asks
/// for in it: the request goes where the tunnel does.
fn validate_absolute_uri_matches_authority_override(
    uri: &Uri,
    default_scheme: &str,
    authority_override: &str,
    asked: Option<&AskedName>,
) -> Result<Option<Authority>> {
    let uri_authority = uri
        .authority()
        .context("absolute-form request URI is missing authority")?;
    validate_authority_for_client_input(uri_authority, "absolute-form request authority")?;
    let override_authority =
        parse_client_authority(authority_override, "CONNECT tunnel authority")?;
    let scheme = uri.scheme_str().unwrap_or(default_scheme);
    if !scheme.eq_ignore_ascii_case(default_scheme) {
        bail!("absolute-form request scheme does not match CONNECT tunnel scheme: {scheme}");
    }
    let uri_port = uri_authority
        .port_u16()
        .unwrap_or(default_port_for_scheme(scheme)?);
    let override_port = override_authority
        .port_u16()
        .ok_or_else(|| anyhow!("CONNECT tunnel authority must include a port"))?;
    let named = asked.is_some_and(|name| name.is(uri_authority.host()));
    let same = authority_hosts_equivalent(uri_authority.host(), override_authority.host());
    if !(same || named) || uri_port != override_port {
        bail!(
            "absolute-form request authority does not match CONNECT tunnel authority: {}",
            uri_authority
        );
    }
    Ok((!same).then_some(override_authority))
}

fn parse_client_authority(authority: &str, label: &str) -> Result<Authority> {
    let authority: Authority = authority
        .parse()
        .with_context(|| format!("invalid {label}: {authority}"))?;
    validate_authority_for_client_input(&authority, label)?;
    Ok(authority)
}

fn validate_authority_for_client_input(authority: &Authority, label: &str) -> Result<()> {
    if authority.as_str().contains('@') {
        bail!("{label} must not include URI userinfo");
    }
    let host = authority.host();
    if host.is_empty() || host == "[]" {
        bail!("{label} must include a host");
    }
    if authority_has_invalid_explicit_port(authority) {
        bail!("{label} includes an invalid port: {authority}");
    }
    if authority.port().is_some() && authority.port_u16().is_none() {
        bail!("{label} includes an invalid port: {authority}");
    }
    Ok(())
}

fn authority_has_invalid_explicit_port(authority: &Authority) -> bool {
    if authority.port_u16().is_some() {
        return false;
    }
    let raw = authority.as_str();
    if raw.ends_with(']') {
        return false;
    }
    let Some((host_part, port_part)) = raw.rsplit_once(':') else {
        return false;
    };
    if port_part.is_empty() {
        return true;
    }
    if host_part.starts_with('[') || !host_part.contains(':') {
        return true;
    }
    false
}

fn authority_hosts_equivalent(left: &str, right: &str) -> bool {
    let left = left
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(left);
    let right = right
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(right);
    left.eq_ignore_ascii_case(right)
}

fn connect_target(uri: &Uri) -> Result<String> {
    if uri.scheme().is_some() {
        return Err(anyhow!(
            "CONNECT request target must be authority-form host:port"
        ));
    }
    let target = uri
        .authority()
        .map(|authority| authority.as_str())
        .unwrap_or_else(|| uri.path().trim());
    if target.is_empty() {
        return Err(anyhow!("CONNECT request is missing authority"));
    }
    let authority = parse_client_authority(target, "CONNECT target authority")?;
    authority
        .port_u16()
        .ok_or_else(|| anyhow!("CONNECT target authority must include a port: {target}"))?;
    Ok(authority.to_string())
}

fn validate_connect_host_header(headers: &HeaderMap, target: &str) -> Result<()> {
    let mut host_headers = headers.get_all(HOST).iter();
    let Some(host_header) = host_headers.next() else {
        return Ok(());
    };
    if host_headers.next().is_some() {
        bail!("multiple Host headers are not supported for CONNECT");
    }

    let host_header = host_header
        .to_str()
        .context("invalid CONNECT Host header")?;
    let header_authority = parse_client_authority(host_header, "CONNECT Host header")?;
    let target_authority = parse_client_authority(target, "CONNECT target authority")?;
    let target_port = target_authority
        .port_u16()
        .ok_or_else(|| anyhow!("CONNECT target authority must include a port: {target}"))?;
    let header_port = header_authority.port_u16().unwrap_or(target_port);

    if !authority_hosts_equivalent(header_authority.host(), target_authority.host())
        || header_port != target_port
    {
        bail!("CONNECT Host header does not match CONNECT target authority");
    }
    Ok(())
}

fn rebuild_response(
    headers: HeaderMap,
    status: StatusCode,
    body: Bytes,
    request_method: &str,
) -> Response<Body> {
    let mut sanitized = headers;
    let upstream_content_length = sanitized.get(CONTENT_LENGTH).cloned();
    strip_hop_by_hop_headers(&mut sanitized);
    if response_must_not_include_content_length(status) {
        take_out_header(&mut sanitized, &CONTENT_LENGTH);
    } else if request_method.eq_ignore_ascii_case("HEAD") || status == StatusCode::NOT_MODIFIED {
        if let Some(value) = upstream_content_length {
            sanitized.insert(CONTENT_LENGTH, value);
        }
    } else {
        sanitized.insert(CONTENT_LENGTH, HeaderValue::from(body.len()));
    }

    let wire_body = if response_must_not_include_body(status, request_method) {
        Bytes::new()
    } else {
        body
    };

    let mut response = Response::new(Body::from(wire_body));
    *response.status_mut() = status;
    *response.headers_mut() = sanitized;
    response
}

/// The upstream's own words beside the status. Without them the client gets the
/// usual ones, and `<none>` for a status that has none.
fn with_reason(mut response: Response<Body>, reason: Option<ReasonPhrase>) -> Response<Body> {
    if let Some(reason) = reason {
        response.extensions_mut().insert(reason);
    }
    response
}

/// Sends `trailers` after the body. An HTTP/1.1 client gets none after a body
/// that has a length.
fn with_trailers(response: Response<Body>, trailers: HeaderMap) -> Response<Body> {
    if trailers.is_empty() {
        return response;
    }
    let trailers = std::future::ready(Some(Ok(trailers)));
    response.map(|body| Body::new(body.with_trailers(trailers)))
}

/// `length` is the body's, where the upstream's framing gave it. Without it the
/// client gets chunks, and a download cannot show how far it is.
fn rebuild_streaming_response(
    headers: HeaderMap,
    status: StatusCode,
    body: Body,
    length: Option<u64>,
    request_method: &str,
) -> Response<Body> {
    let mut sanitized = headers;
    let upstream_content_length = sanitized.get(CONTENT_LENGTH).cloned();
    let names_trailers = sanitized.get(TRAILER).cloned();
    strip_hop_by_hop_headers(&mut sanitized);
    // hyper sends an HTTP/1.1 client the trailers that are named here, and
    // compares the names in lower case.
    let named = names_trailers.filter(|_| length.is_none());
    if let Some(Ok(names)) =
        named.map(|names| HeaderValue::from_bytes(&names.as_bytes().to_ascii_lowercase()))
    {
        sanitized.insert(TRAILER, names);
    }
    if response_must_not_include_content_length(status) {
        take_out_header(&mut sanitized, &CONTENT_LENGTH);
    } else if request_method.eq_ignore_ascii_case("HEAD") || status == StatusCode::NOT_MODIFIED {
        if let Some(value) = upstream_content_length {
            sanitized.insert(CONTENT_LENGTH, value);
        }
    } else if let Some(length) = length {
        // Not the header: beside chunks it can name another length.
        sanitized.insert(CONTENT_LENGTH, HeaderValue::from(length));
    } else {
        take_out_header(&mut sanitized, &CONTENT_LENGTH);
    }

    let wire_body = if response_must_not_include_body(status, request_method) {
        Body::empty()
    } else {
        body
    };

    let mut response = Response::new(wire_body);
    *response.status_mut() = status;
    *response.headers_mut() = sanitized;
    response
}

fn response_must_not_include_content_length(status: StatusCode) -> bool {
    status.is_informational()
        || status == StatusCode::NO_CONTENT
        || status == StatusCode::RESET_CONTENT
}

pub(crate) fn response_must_not_include_body(status: StatusCode, request_method: &str) -> bool {
    request_method.eq_ignore_ascii_case("HEAD")
        || status.is_informational()
        || status == StatusCode::NO_CONTENT
        || status == StatusCode::RESET_CONTENT
        || status == StatusCode::NOT_MODIFIED
}

fn response_allows_synthesized_content_length(status: StatusCode) -> bool {
    !response_must_not_include_content_length(status) && status != StatusCode::NOT_MODIFIED
}

/// Takes a header out and leaves the rest in their order. `HeaderMap::remove`
/// puts the last one in the place of the one it takes.
fn take_out_header(headers: &mut HeaderMap, name: &HeaderName) {
    if headers.contains_key(name) {
        let rest = headers.iter().filter(|(kept, _)| *kept != name);
        *headers = rest
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
    }
}

fn strip_hop_by_hop_headers(headers: &mut HeaderMap) {
    let connection_tokens = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| {
            value
                .split(',')
                .map(|token| token.trim().to_ascii_lowercase())
                .filter(|token| !token.is_empty() && token != "te")
        })
        .collect::<Vec<_>>();
    // Trailers are passed on, and gRPC servers refuse a call that does not ask.
    let takes_trailers = headers.get_all(TE).iter().any(|value| {
        let mut codings = value.as_bytes().split(|byte| *byte == b',');
        codings.any(|coding| coding.trim_ascii().eq_ignore_ascii_case(b"trailers"))
    });
    if takes_trailers {
        headers.insert(TE, HeaderValue::from_static("trailers"));
    } else {
        take_out_header(headers, &TE);
    }

    for header in [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "proxy-connection",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        take_out_header(headers, &HeaderName::from_static(header));
    }

    for token in connection_tokens {
        if let Ok(name) = HeaderName::from_bytes(token.as_bytes()) {
            take_out_header(headers, &name);
        }
    }
}

/// The headers of a request as the origin gets them, each where it was written.
fn outbound_request_headers(
    request_headers: &HeaderMap,
    body: &[u8],
    host: Option<HeaderValue>,
    keeps_hop_by_hop: bool,
) -> HeaderMap {
    let mut headers = request_headers.clone();
    if !keeps_hop_by_hop {
        strip_hop_by_hop_headers(&mut headers);
    }
    let mut lengths = request_headers.get_all(CONTENT_LENGTH).iter();
    let says_zero = lengths.any(|value| value.as_bytes().trim_ascii() == b"0");
    // The client adds one that is missing, as the last header.
    if says_zero || (!body.is_empty() && headers.contains_key(CONTENT_LENGTH)) {
        headers.insert(CONTENT_LENGTH, HeaderValue::from(body.len()));
    } else {
        take_out_header(&mut headers, &CONTENT_LENGTH);
    }
    match host {
        Some(host) => drop(headers.insert(HOST, host)),
        None => take_out_header(&mut headers, &HOST),
    }
    headers
}

fn validate_supported_transfer_encoding(headers: &HeaderMap) -> std::result::Result<(), String> {
    let codings = transfer_encoding_tokens(headers)?;
    if codings.is_empty() || (codings.len() == 1 && codings[0].eq_ignore_ascii_case("chunked")) {
        return Ok(());
    }
    Err(format!(
        "unsupported Transfer-Encoding chain: {}",
        codings.join(", ")
    ))
}

fn transfer_encoding_tokens(headers: &HeaderMap) -> std::result::Result<Vec<String>, String> {
    let mut codings = Vec::new();
    for value in headers.get_all(TRANSFER_ENCODING) {
        let value = value
            .to_str()
            .map_err(|_| "invalid Transfer-Encoding header".to_string())?;
        codings.extend(
            value
                .split(',')
                .map(|coding| coding.trim().to_ascii_lowercase())
                .filter(|coding| !coding.is_empty()),
        );
    }
    Ok(codings)
}

/// Says on the row what became of a Transfer-Encoding that a request not sent
/// as written names. A proxied request and one sent over HTTP/2 go out without
/// it, and the HTTP client frames the body of a template's request itself, so
/// `xchunked` goes out as `xchunked, chunked` over a chunked body. The row keeps
/// the header as written, and a tester who wrote it to see which of two servers
/// reads it as chunked has to know that the origin received something else.
fn note_transfer_encoding_as_sent(
    notes: &mut Vec<String>,
    headers: &HeaderMap,
    is_proxied: bool,
    over_http2: bool,
    has_body: bool,
) {
    let named = headers
        .get_all(TRANSFER_ENCODING)
        .iter()
        .map(|value| String::from_utf8_lossy(value.as_bytes()).trim().to_string())
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    if named.is_empty() {
        return;
    }
    notes.push(if is_proxied {
        format!("Transfer-Encoding: {named} was not sent: a proxied request goes out with its Content-Length.")
    } else if over_http2 {
        format!("Transfer-Encoding: {named} was not sent: HTTP/2 has none.")
    } else if has_body {
        format!("Transfer-Encoding went out as `{named}, chunked` over a chunked body with no Content-Length: the HTTP client frames the body of a request that names one.")
    } else {
        format!("Transfer-Encoding: {named} was not sent: the request has no body.")
    });
}

/// Says on the row which headers a request went out without because HTTP/2 has
/// none for a connection. Some are not among those `handed` to the HTTP client,
/// and it takes out the others. Transfer-Encoding has a note of its own.
fn note_left_out_over_http2(notes: &mut Vec<String>, written: &HeaderMap, handed: &HeaderMap) {
    let of_connection = handed.get(CONNECTION).and_then(|value| value.to_str().ok());
    let named = of_connection.unwrap_or_default().split(',').map(str::trim);
    let left_out = written.keys().filter(|name| match name.as_str() {
        "host" | "content-length" | "transfer-encoding" => false,
        "connection" | "keep-alive" | "proxy-connection" | "upgrade" => true,
        "te" if handed.get(TE).is_some_and(|value| value != "trailers") => true,
        name => !handed.contains_key(name) || named.clone().any(|it| it.eq_ignore_ascii_case(name)),
    });
    let left_out = left_out.map(HeaderName::as_str).collect::<Vec<_>>();
    if !left_out.is_empty() {
        notes.push(format!("Not sent over HTTP/2: {}.", left_out.join(", ")));
    }
}

/// Says on the row of a relayed request which of its lines did not go on: a
/// `Host` after the first, and a header that its client names in `Connection`.
/// Each browser names what is of the connection alone, and that needs no word.
fn note_kept_from_the_server(notes: &mut Vec<String>, written: &HeaderMap, sent: &HeaderMap) {
    let mut hosts = written.get_all(HOST).iter().skip(1).peekable();
    // The upgrade of a WebSocket has them all.
    if hosts.peek().is_some() && sent.get_all(HOST).iter().count() < 2 {
        let hosts = hosts.map(|host| String::from_utf8_lossy(host.as_bytes()));
        let hosts = hosts.collect::<Vec<_>>().join(", ");
        notes.push(format!(
            "Not sent: Host: {hosts}. Only the first Host went out."
        ));
    }
    let of_connection = [
        "http2-settings",
        "keep-alive",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ];
    let named = written.get_all(CONNECTION).iter();
    let named = named.filter_map(|value| value.to_str().ok());
    let named = named.flat_map(|value| value.split(',')).map(str::trim);
    let kept = named.filter(|name| {
        written.contains_key(*name)
            && !sent.contains_key(*name)
            && !of_connection.iter().any(|it| name.eq_ignore_ascii_case(it))
    });
    let kept = kept.collect::<Vec<_>>().join(", ");
    if !kept.is_empty() {
        notes.push(format!(
            "Not sent: {kept}. The Connection header names it, so it was for the proxy alone."
        ));
    }
}

fn text_response(status: StatusCode, message: impl Into<String>) -> Response<Body> {
    text_response_for_method(status, message, "GET")
}

fn text_response_for_method(
    status: StatusCode,
    message: impl Into<String>,
    request_method: &str,
) -> Response<Body> {
    let message = message.into();
    let len = message.len();
    let body = local_response_wire_body(status, request_method, message.into_bytes());
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    if response_allows_synthesized_content_length(status) {
        if let Ok(value) = HeaderValue::from_str(&len.to_string()) {
            response.headers_mut().insert(CONTENT_LENGTH, value);
        }
    }
    response
}

struct RejectedRequestIdentity {
    method: String,
    scheme: String,
    host: String,
    path: String,
}

impl RejectedRequestIdentity {
    fn of_editable(request: &EditableRequest) -> Self {
        Self {
            method: request.method.clone(),
            scheme: request.scheme.clone(),
            host: request.host.clone(),
            path: request.path.clone(),
        }
    }

    fn from_request(
        method: &Method,
        uri: &Uri,
        headers: &HeaderMap,
        default_scheme: &str,
        authority_override: Option<&str>,
    ) -> Self {
        let scheme = uri.scheme_str().unwrap_or(default_scheme).to_string();
        let host = authority_override
            .map(str::to_string)
            .or_else(|| uri.authority().map(|authority| authority.to_string()))
            .or_else(|| {
                headers
                    .get(HOST)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "<unknown>".to_string());
        let path = uri
            .path_and_query()
            .map(|value| value.as_str().to_string())
            .unwrap_or_else(|| "/".to_string());
        Self {
            method: method.to_string(),
            scheme,
            host,
            path,
        }
    }

    fn from_absolute_uri(method: &Method, uri: &Uri) -> Self {
        Self {
            method: method.to_string(),
            scheme: uri.scheme_str().unwrap_or("http").to_string(),
            host: uri
                .authority()
                .map(|authority| authority.to_string())
                .unwrap_or_else(|| "<unknown>".to_string()),
            path: uri
                .path_and_query()
                .map(|value| value.as_str().to_string())
                .unwrap_or_else(|| "/".to_string()),
        }
    }
}

/// The refusals of Sniper's own making that this run has listed in a session's
/// history: a request for what another machine may not reach, one that would
/// loop, and one outside a Scope that blocks. A client asks for the same thing
/// again and again with nobody at it. A program pointed straight at the proxy port, as if a server were
/// there, polls it every few seconds, and each refusal as a row filled the
/// history without end. Such a refusal is listed once, and what repeats it is
/// answered and not listed. A request that is wrong in itself is the
/// operator's own and is listed each time. Not saved: a restart lists each
/// once more, and so does a cleared history or a changed Scope.
#[derive(Default)]
pub struct ListedRefusals(std::sync::Mutex<RefusalsListed>);

#[derive(Default)]
struct RefusalsListed {
    requests: std::collections::HashSet<(String, String, String)>,
    /// Hosts outside a Scope that blocks. Apart from the requests, so that a
    /// client that fills those does not hide a host that is blocked.
    hosts: std::collections::HashSet<(String, &'static str)>,
}

impl ListedRefusals {
    /// How many distinct refusals a run lists. Past it none is: a client that
    /// asks for a new path each time must not fill the history either.
    const LIMIT: usize = 256;
    /// The same for blocked hosts, of which a day of browsing meets many.
    const HOSTS: usize = 4096;

    /// True the first time this refusal is seen, which is when it is listed.
    /// A request is the same one whatever its query.
    fn first(&self, method: &str, host: &str, path: &str) -> bool {
        let path = path.split(['?', '#']).next().unwrap_or_default();
        let mut listed = self.0.lock().expect("listed refusals lock poisoned");
        listed.requests.len() < Self::LIMIT
            && listed.requests.insert((
                method.to_string(),
                host.to_ascii_lowercase(),
                path.to_string(),
            ))
    }

    /// The same for a host outside Scope, once for a request and once for a
    /// tunnel.
    fn first_host(&self, refusal: &str, what: &'static str) -> bool {
        let mut listed = self.0.lock().expect("listed refusals lock poisoned");
        listed.hosts.len() < Self::HOSTS && listed.hosts.insert((refusal.to_string(), what))
    }

    /// Lists each refusal once more.
    pub(crate) fn forget(&self) {
        *self.0.lock().expect("listed refusals lock poisoned") = Default::default();
    }
}

/// Whether this refusal gets a row: the first time only. While capture is
/// paused nothing does, and the first one after it is still the first.
async fn lists_refusal(session: &SessionContext, method: &str, host: &str, path: &str) -> bool {
    session.runtime.http_capture_enabled().await
        && session.listed_refusals.first(method, host, path)
}

/// What the one row of a refusal says after its reason, so that a person who
/// sees the client still asking knows where the other rows are.
const REPEATS_NOT_LISTED: &str = "Repeats of it are not listed.";

/// Refuses a request on Sniper's own account, and lists it the first time
/// only: see `ListedRefusals`.
#[allow(clippy::too_many_arguments)]
async fn refuse_http_once(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    identity: RejectedRequestIdentity,
    request_headers: &HeaderMap,
    request_http_version: Option<Version>,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    status: StatusCode,
    message: String,
    context: &'static str,
) -> Response<Body> {
    if !lists_refusal(session, &identity.method, &identity.host, &identity.path).await {
        return synthetic_error_response_for_method(status, &message, state, &identity.method).0;
    }
    let note = format!("Proxy rejected request: {message} {REPEATS_NOT_LISTED}");
    record_noted_http_rejection(
        state,
        session,
        identity,
        request_headers,
        &[],
        request_http_version,
        started_at,
        started,
        status,
        message,
        vec![note],
        context,
    )
    .await
}

/// Asks Scope about a request: where it connects, and the names it asks for
/// there, the one of TLS in `asked` and those of its `Host`.
fn check_scope(
    proxy: &crate::upstream_proxy::UpstreamProxy,
    connects_to: &str,
    asked: Option<&str>,
    request: &EditableRequest,
) -> std::result::Result<(), crate::upstream_proxy::OutsideScope> {
    proxy.check_destination(connects_to)?;
    let named = request.named_hosts().map(crate::scope::host_without_port);
    asked
        .into_iter()
        .chain(named)
        .try_for_each(|name| proxy.check_asked_name(name))
}

/// Whether Sniper itself refuses a request that nothing was done to yet.
async fn is_refused(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    request: &EditableRequest,
    uri: &Uri,
    asked: Option<&AskedName>,
) -> bool {
    if let Some(client) = current_client_address() {
        if remote_client_is_refused(state, session, client, uri).await {
            return true;
        }
    }
    let proxy = session.runtime.upstream_proxy().await;
    let asked = asked.map(|AskedName(name)| &**name);
    own_proxy_listener_for(state, session, uri).await.is_some()
        || check_scope(&proxy, &request.host, asked, request).is_err()
}

/// Refuses a request whose target is outside a Scope that blocks. Asked after
/// Intercept and Match & Replace, which may name another target. Listed once
/// for a host, whatever the path: one page asks such a host for many files.
async fn refuse_outside_scope(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    request: &EditableRequest,
    asked: Option<&AskedName>,
    request_http_version: Version,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
) -> Option<Response<Body>> {
    let proxy = session.runtime.upstream_proxy().await;
    let asked = asked.map(|AskedName(name)| &**name);
    let message = check_scope(&proxy, &request.host, asked, request)
        .err()?
        .to_string();
    let status = StatusCode::FORBIDDEN;
    let first = session.runtime.http_capture_enabled().await
        && session.listed_refusals.first_host(&message, "request");
    if !first {
        return Some(
            synthetic_error_response_for_method(status, &message, state, &request.method).0,
        );
    }
    let note = format!("Proxy rejected request: {message} {REPEATS_NOT_LISTED}");
    let refused = record_noted_http_rejection(
        state,
        session,
        RejectedRequestIdentity::of_editable(request),
        &header_map_from_records(&request.headers),
        &[],
        Some(request_http_version),
        started_at,
        started,
        status,
        message,
        vec![note],
        "out of scope",
    )
    .await;
    Some(refused)
}

/// Says once for a host, in the Logger, that a tunnel to it was blocked.
/// Such a tunnel has no request to list, and the History screen hides CONNECT.
async fn log_blocked_tunnel(
    session: &SessionContext,
    refusal: &crate::upstream_proxy::OutsideScope,
) {
    let message = refusal.to_string();
    if session.listed_refusals.first_host(&message, "tunnel") {
        session
            .event_log
            .push_about(
                EventLevel::Warn,
                "proxy",
                "Blocked out of scope",
                message,
                "scope",
            )
            .await;
    }
}

/// `refuse_http_once`, for a tunnel.
#[allow(clippy::too_many_arguments)]
async fn refuse_connect_once(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    uri: &Uri,
    request_headers: &HeaderMap,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    status: StatusCode,
    message: String,
    request_http_version: Version,
) -> Response<Body> {
    let target = uri
        .authority()
        .map(|authority| authority.to_string())
        .unwrap_or_else(|| uri.path().trim().to_string());
    if !lists_refusal(session, "CONNECT", &target, "").await {
        return synthetic_error_response(status, &message, state).0;
    }
    let note = format!("Proxy rejected CONNECT: {message} {REPEATS_NOT_LISTED}");
    record_noted_connect_rejection(
        state,
        session,
        uri,
        request_headers,
        started_at,
        started,
        status,
        message,
        note,
        request_http_version,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn record_http_rejection(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    identity: RejectedRequestIdentity,
    request_headers: &HeaderMap,
    request_body: &[u8],
    request_http_version: Option<Version>,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    status: StatusCode,
    message: String,
    context: &'static str,
) -> Response<Body> {
    let note = format!("Proxy rejected request: {message}");
    record_noted_http_rejection(
        state,
        session,
        identity,
        request_headers,
        request_body,
        request_http_version,
        started_at,
        started,
        status,
        message,
        vec![note],
        context,
    )
    .await
}

/// `message` is what the client reads; `notes` are what the row says.
#[allow(clippy::too_many_arguments)]
async fn record_noted_http_rejection(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    identity: RejectedRequestIdentity,
    request_headers: &HeaderMap,
    request_body: &[u8],
    request_http_version: Option<Version>,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    status: StatusCode,
    message: String,
    notes: Vec<String>,
    context: &'static str,
) -> Response<Body> {
    let request_capture = MessageRecord::from_headers_and_body(
        request_headers,
        request_body,
        state.config.body_preview_bytes,
    );
    let (response, response_capture) =
        synthetic_error_response_for_method(status, &message, state, &identity.method);
    let record = with_record_http_versions(
        TransactionRecord::http(
            started_at,
            identity.method,
            identity.scheme,
            identity.host,
            normalize_request_path(&identity.path),
            Some(status.as_u16()),
            started.elapsed().as_millis() as u64,
            request_capture,
            Some(response_capture),
            notes,
            None,
            None,
        ),
        request_http_version,
        Some(Version::HTTP_11),
    );
    insert_and_persist_quiet(state, session, record, context).await;
    response
}

async fn record_connect_rejection(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    uri: &Uri,
    request_headers: &HeaderMap,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    status: StatusCode,
    message: String,
    request_http_version: Version,
) -> Response<Body> {
    let note = format!("Proxy rejected CONNECT: {message}");
    record_noted_connect_rejection(
        state,
        session,
        uri,
        request_headers,
        started_at,
        started,
        status,
        message,
        note,
        request_http_version,
    )
    .await
}

/// `message` is what the client reads; `note` is what the row says.
#[allow(clippy::too_many_arguments)]
async fn record_noted_connect_rejection(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    uri: &Uri,
    request_headers: &HeaderMap,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    status: StatusCode,
    message: String,
    note: String,
    request_http_version: Version,
) -> Response<Body> {
    let target = uri
        .authority()
        .map(|authority| authority.to_string())
        .unwrap_or_else(|| uri.path().trim().to_string())
        .if_empty_then("<unknown>");
    let request_capture =
        MessageRecord::from_headers_and_body(request_headers, &[], state.config.body_preview_bytes);
    let (response, response_capture) = synthetic_error_response(status, &message, state);
    let record = with_record_http_versions(
        TransactionRecord::tunnel(
            started_at,
            target,
            Some(status.as_u16()),
            started.elapsed().as_millis() as u64,
            request_capture,
            vec![note],
        )
        .with_response(response_capture),
        Some(request_http_version),
        Some(Version::HTTP_11),
    );
    insert_and_persist_quiet(state, session, record, "invalid connect target").await;
    response
}

async fn record_connect_post_ok_tunnel_failure(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    target: String,
    request_capture: MessageRecord,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    note: String,
    request_http_version: Version,
) {
    record_connect_tunnel(
        state,
        session,
        target,
        request_capture,
        started_at,
        started,
        request_http_version,
        vec![format!("{note}; {AFTER_CONNECT_OK}")],
        None,
    )
    .await;
}

const AFTER_CONNECT_OK: &str = "CONNECT 200 had already been sent to the client";

/// Records a CONNECT tunnel the proxy answered with 200, and what became of it.
/// Gives the id of its row.
#[allow(clippy::too_many_arguments)]
async fn record_connect_tunnel(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    target: String,
    request_capture: MessageRecord,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    request_http_version: Version,
    notes: Vec<String>,
    unread: Option<UnreadTls>,
) -> Uuid {
    let mut record = with_record_http_versions(
        TransactionRecord::tunnel(
            started_at,
            target,
            Some(StatusCode::OK.as_u16()),
            started.elapsed().as_millis() as u64,
            request_capture,
            notes,
        ),
        Some(request_http_version),
        Some(Version::HTTP_11),
    );
    record.unread = unread;
    let id = record.id;
    insert_and_persist_quiet(state, session, record, "connect tunnel").await;
    id
}

/// What a client speaks through a CONNECT tunnel, told by its first bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TunnelStart {
    Tls,
    Http,
    /// Anything else, or a server that speaks first.
    Other,
}

/// How long a quiet client may wait before the target is dialled to hear
/// whether it speaks first, as SMTP and MySQL do. TLS clients speak at once.
const TUNNEL_QUIET: Duration = Duration::from_millis(500);
/// A mail server may hold its greeting for several seconds before speaking, so
/// allow well past that, but still bound the wait so a silent client and silent
/// peer cannot pin descriptors forever.
const TUNNEL_SILENT_TIMEOUT: Duration = Duration::from_secs(30);
/// How much of a tunnel's first line is read to tell HTTP from anything else.
const TUNNEL_HEAD_BYTES: usize = 8 * 1024;
const TLS_ACCEPT_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 10 });
/// A client that closes a new TLS connection within this time and has sent no
/// request did not like the certificate. One that only opened it early, as
/// browsers do, keeps it for longer.
const TLS_DROPPED: Duration = Duration::from_secs(1);
const WEBSOCKET_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_WEBSOCKET_HANDSHAKE_HEAD_BYTES: usize = 64 * 1024;

fn is_http_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// Whether a request line can have this byte beside its spaces. Clients send
/// UTF-8 in a URL as it is.
fn is_request_line_byte(byte: u8) -> bool {
    byte.is_ascii_graphic() || !byte.is_ascii()
}

fn looks_like_http_request_line(line: &[u8]) -> bool {
    if line == b"PRI * HTTP/2.0" {
        return true;
    }
    let mut parts = line.split(|byte| *byte == b' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    !method.is_empty()
        && method.iter().all(|byte| is_http_token_byte(*byte))
        && !target.is_empty()
        && target.iter().all(|byte| is_request_line_byte(*byte))
        && std::str::from_utf8(target).is_ok()
        && matches!(version, b"HTTP/1.1" | b"HTTP/1.0")
}

/// Whether this is UTF-8, or would be with the rest of its last character.
fn is_utf8_so_far(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).map_or_else(|error| error.error_len().is_none(), |_| true)
}

/// Whether a text without a line break is the beginning of a request line with
/// a long target, such as a sign-in link. It may be cut anywhere behind that.
fn begins_a_long_request_line(head: &[u8]) -> bool {
    let mut parts = head.splitn(3, |byte| *byte == b' ');
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return false;
    };
    let version = parts.next().unwrap_or_default();
    method.iter().all(|byte| is_http_token_byte(*byte))
        && [&b"/"[..], b"http://", b"https://"]
            .iter()
            .any(|start| target.starts_with(start))
        && target.iter().all(|byte| is_request_line_byte(*byte))
        && [b"HTTP/1.1\r", b"HTTP/1.0\r"]
            .iter()
            .any(|line_end| line_end.starts_with(version))
}

/// Tells what a tunnel's first bytes are, or `None` while too few have come.
/// `complete` says no more are coming in time.
fn tunnel_start(head: &[u8], complete: bool) -> Option<TunnelStart> {
    match head {
        // Nothing came: the TLS path reports the tunnel as it always has.
        [] => complete.then_some(TunnelStart::Tls),
        [0x16, 0x03, version, ..] if *version <= 0x04 => Some(TunnelStart::Tls),
        [0x16] | [0x16, 0x03] if !complete => None,
        [first, ..] if is_http_token_byte(*first) => {
            match head.iter().position(|byte| *byte == b'\n') {
                Some(end) => {
                    let line = head[..end].strip_suffix(b"\r").unwrap_or(&head[..end]);
                    Some(if looks_like_http_request_line(line) {
                        TunnelStart::Http
                    } else {
                        TunnelStart::Other
                    })
                }
                // A request line is printable, so any other byte settles it.
                None if !head
                    .iter()
                    .all(|byte| is_request_line_byte(*byte) || matches!(byte, b' ' | b'\r'))
                    || !is_utf8_so_far(head) =>
                {
                    Some(TunnelStart::Other)
                }
                None if head.len() >= TUNNEL_HEAD_BYTES && begins_a_long_request_line(head) => {
                    Some(TunnelStart::Http)
                }
                None => complete.then_some(TunnelStart::Other),
            }
        }
        _ => Some(TunnelStart::Other),
    }
}

/// Dials a CONNECT tunnel's target the way the session reaches it, and says
/// whether that went through the upstream proxy.
async fn dial_tunnel_target(
    session: &SessionContext,
    authority: &Authority,
) -> Result<(tokio::net::TcpStream, bool)> {
    let proxy = session.runtime.upstream_proxy().await;
    let host = authority.host().trim_matches(['[', ']']);
    if let Err(refusal) = proxy.check_destination(host) {
        log_blocked_tunnel(session, &refusal).await;
        return Err(refusal.into());
    }
    let port = authority.port_u16().unwrap_or(443);
    let stream = proxy.connect(host, port).await?;
    Ok((stream, proxy.is_way_to(host, port)))
}

/// Returns true once the server sends at least one byte, or false if the
/// server closes or errors without speaking.
async fn speaks(server: &tokio::net::TcpStream) -> bool {
    let mut byte = [0; 1];
    matches!(server.peek(&mut byte).await, Ok(read) if read > 0)
}

/// Whether a tunnel's target speaks before its client does, within `wait`.
/// When neither has spoken by then, the target has not: the tunnel goes the
/// client's way, where a client that starts TLS late is still decrypted and
/// one that never starts is closed. Handing a silent tunnel to the target as
/// raw bytes let the TLS that a waiting client sent later go by unread.
async fn target_speaks_first(
    client_speaks: impl std::future::Future<Output = ()>,
    target_speaks: impl std::future::Future<Output = bool>,
    wait: Duration,
) -> bool {
    tokio::time::timeout(wait, async {
        tokio::select! {
            _ = client_speaks => false,
            spoke = target_speaks => spoke,
        }
    })
    .await
    .unwrap_or(false)
}

/// `stream` with what was read from it already before the rest.
fn after(read: impl AsRef<[u8]> + Send + Unpin + 'static, stream: Box<dyn Io>) -> Box<dyn Io> {
    use tokio::io::AsyncReadExt as _;
    if read.as_ref().is_empty() {
        return stream;
    }
    let (rest, write) = tokio::io::split(stream);
    Box::new(tokio::io::join(
        std::io::Cursor::new(read).chain(rest),
        write,
    ))
}

/// Dials a CONNECT tunnel's target and speaks TLS with it, asking for `name`
/// as the client did.
async fn dial_tunnel_target_over_tls(
    session: &SessionContext,
    authority: &Authority,
    name: &str,
    alpn: Vec<Vec<u8>>,
) -> Result<(tokio_rustls::client::TlsStream<tokio::net::TcpStream>, bool)> {
    let proxy = session.runtime.upstream_proxy().await;
    if let Err(refusal) = proxy.check_asked_name(name) {
        log_blocked_tunnel(session, &refusal).await;
        return Err(refusal.into());
    }
    let (stream, via_proxy) = dial_tunnel_target(session, authority)
        .await
        .map_err(|error| anyhow!("CONNECT tunnel could not reach the target: {error}"))?;
    let insecure = session.runtime.upstream_insecure().await;
    let stream = crate::tcp_capture::connect_tls(stream, name, insecure, alpn)
        .await
        .map_err(|_| anyhow!("TLS handshake with the target {authority} failed"))?;
    Ok((stream, via_proxy))
}

/// Tells what a client speaks inside its TLS, as `sniff_tunnel` does outside
/// it: its end, and the target's when it is not HTTP and was dialled to hear
/// whether it speaks first.
async fn sniff_decrypted(
    mut client: impl Io + 'static,
    session: &SessionContext,
    authority: &Authority,
    name: &str,
) -> (Box<dyn Io>, TunnelStart, Option<(Box<dyn Io>, bool)>) {
    use tokio::io::AsyncReadExt as _;
    let mut seen = Vec::new();
    let mut upstream = None;
    let heard = tokio::time::timeout(TUNNEL_QUIET, client.read_buf(&mut seen)).await;
    if heard.is_err() {
        let dialled = dial_tunnel_target_over_tls(session, authority, name, Vec::new()).await;
        if let Ok((mut server, via_proxy)) = dialled {
            let mut greeting = Vec::new();
            let client_speaks = async {
                let _ = client.read_buf(&mut seen).await;
            };
            let server_speaks =
                async { matches!(server.read_buf(&mut greeting).await, Ok(read) if read > 0) };
            let server_first =
                target_speaks_first(client_speaks, server_speaks, TUNNEL_SILENT_TIMEOUT).await;
            let server = (after(greeting, Box::new(server)), via_proxy);
            if server_first {
                return (
                    after(seen, Box::new(client)),
                    TunnelStart::Other,
                    Some(server),
                );
            }
            upstream = Some(server);
        }
    }
    let told = |seen: &[u8], complete| match tunnel_start(seen, complete) {
        // Nothing came, and it is served as it always was.
        Some(TunnelStart::Tls) if seen.is_empty() => Some(TunnelStart::Http),
        Some(TunnelStart::Tls) => Some(TunnelStart::Other),
        start => start,
    };
    let deadline = tokio::time::Instant::now() + TUNNEL_QUIET;
    let start = loop {
        let complete = seen.len() >= TUNNEL_HEAD_BYTES || tokio::time::Instant::now() >= deadline;
        if let Some(start) = told(&seen, complete) {
            break start;
        }
        let more = tokio::time::timeout_at(deadline, client.read_buf(&mut seen)).await;
        if !matches!(more, Ok(Ok(read)) if read > 0) {
            // Closed, failed, or quiet until the deadline: decide on what came.
            break told(&seen, true).unwrap_or(TunnelStart::Other);
        }
    };
    (after(seen, Box::new(client)), start, upstream)
}

/// Takes the client's end of a CONNECT tunnel and tells what it speaks
/// without consuming it. A target dialled to hear whether it speaks first
/// comes back only for `TunnelStart::Other`; otherwise it is closed at once.
/// The last value says that it was dialled and could not be reached.
async fn sniff_tunnel(
    upgraded: hyper::upgrade::Upgraded,
    session: &SessionContext,
    authority: &Authority,
) -> (
    Box<dyn Io>,
    TunnelStart,
    Option<(tokio::net::TcpStream, bool)>,
    Option<tokio::time::Instant>,
) {
    // Only the proxy's own socket can be peeked; anything else is TLS, as before.
    let parts = match upgraded.downcast::<TokioIo<tokio::net::TcpStream>>() {
        Ok(parts) => parts,
        Err(upgraded) => {
            let client = Box::new(TokioIo::new(upgraded));
            return (client, TunnelStart::Tls, None, None);
        }
    };
    let socket = parts.io.into_inner();
    // Bytes the client sent along with the CONNECT come first.
    let buffered = parts.read_buf;
    let mut upstream = None;
    let mut unreachable = None;
    if buffered.is_empty()
        && tokio::time::timeout(TUNNEL_QUIET, socket.readable())
            .await
            .is_err()
    {
        upstream = dial_tunnel_target(session, authority).await.ok();
        if let Some((server, _)) = &upstream {
            let client_speaks = async {
                let _ = socket.readable().await;
            };
            let server_first =
                target_speaks_first(client_speaks, speaks(server), TUNNEL_SILENT_TIMEOUT).await;
            if server_first {
                return (Box::new(socket), TunnelStart::Other, upstream, None);
            }
        } else {
            // What the client says is still told apart: one that waited for a
            // greeting, and then speaks no TLS, got an alert of TLS.
            let deadline = tokio::time::Instant::now() + TLS_ACCEPT_TIMEOUT;
            let _ = tokio::time::timeout_at(deadline, socket.readable()).await;
            unreachable = Some(deadline);
        }
    }
    let mut head = vec![0; TUNNEL_HEAD_BYTES];
    let mut seen = buffered.to_vec();
    let deadline = tokio::time::Instant::now() + TUNNEL_QUIET;
    let mut peeked = false;
    let start = loop {
        let complete = seen.len() >= TUNNEL_HEAD_BYTES || tokio::time::Instant::now() >= deadline;
        if let Some(start) = tunnel_start(&seen, complete) {
            break start;
        }
        if peeked {
            // A peek returns what is there at once; give the rest a moment.
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        peeked = true;
        match tokio::time::timeout_at(deadline, socket.peek(&mut head)).await {
            Ok(Ok(read)) if read > 0 => seen = [&buffered[..], &head[..read]].concat(),
            // Closed, failed, or quiet until the deadline: decide on what came.
            _ => break tunnel_start(&seen, true).unwrap_or(TunnelStart::Other),
        }
    };
    let client = after(buffered, Box::new(socket));
    // Close any preconnected upstream socket immediately when the tunnel is
    // handled as TLS or HTTP instead of raw TCP relay.
    let upstream = if matches!(start, TunnelStart::Other) {
        upstream
    } else {
        None
    };
    (client, start, upstream, unreachable)
}

/// The host of a tunnel that was not read. `asked` is the name in its TLS hello,
/// which says more than the address that some clients open a tunnel to.
fn unread_host(authority: &Authority, asked: Option<&str>) -> String {
    let address = authority.host().trim_matches(['[', ']']);
    match asked.filter(|_| address.parse::<IpAddr>().is_ok()) {
        Some(name) => shown_host(&format!("{name}:{}", authority.port_u16().unwrap_or(443))),
        None => shown_host(authority.as_str()),
    }
}

/// The error of a tunnel whose TLS was to be read and could not be: `reason`
/// goes on its row, and `error` to the program's own log.
fn unread_tls(
    authority: &Authority,
    asked: Option<&str>,
    reason: UnreadReason,
    error: std::io::Error,
) -> anyhow::Error {
    let host = unread_host(authority, asked);
    anyhow::Error::new(error).context(UnreadTls { host, reason })
}

/// Serves a CONNECT tunnel by what its client speaks: TLS is decrypted and
/// its requests recorded, plain HTTP is recorded as it is, and anything else,
/// or a server that speaks first, is relayed and recorded in TCP history. The
/// error is the note recorded for the tunnel.
async fn serve_connect_tunnel(
    upgrade: hyper::upgrade::OnUpgrade,
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    target: String,
    connect_capture: MessageRecord,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    peer_addr: SocketAddr,
    request_http_version: Version,
) -> Result<()> {
    let authority: Authority = target
        .parse()
        .with_context(|| format!("invalid CONNECT target authority: {target}"))?;
    let upgraded = upgrade
        .await
        .map_err(|error| anyhow!("CONNECT upgrade failed: {error}"))?;
    let (mut client, start, upstream, unreachable) =
        sniff_tunnel(upgraded, &session, &authority).await;
    // Kept in the error as it is: its row says why a client was not read.
    let mitm_failed = |error: anyhow::Error| {
        let note = format!("HTTPS MITM failed: {error}");
        error.context(note)
    };
    match start {
        TunnelStart::Tls => {
            let deadline =
                unreachable.unwrap_or_else(|| tokio::time::Instant::now() + TLS_ACCEPT_TIMEOUT);
            let mut heard = Vec::new();
            let hello = read_client_hello(&mut client, &mut heard);
            let hello = match tokio::time::timeout_at(deadline, hello).await {
                Ok(Ok(hello)) => hello,
                // It waited for a server that is not there to speak first.
                _ if heard.is_empty() && unreachable.is_some() => {
                    bail!("CONNECT tunnel could not reach the target, and its client sent nothing")
                }
                Ok(Err(error)) => {
                    let reason = UnreadReason::of_handshake(&error);
                    return Err(mitm_failed(unread_tls(&authority, None, reason, error)));
                }
                Err(late) => {
                    let reason = if heard.is_empty() {
                        UnreadReason::Silent
                    } else {
                        UnreadReason::HandshakeFailed
                    };
                    return Err(mitm_failed(unread_tls(
                        &authority,
                        None,
                        reason,
                        late.into(),
                    )));
                }
            };
            let asked = hello
                .client_hello()
                .server_name()
                .and_then(|name| AskedName::in_tunnel_to(authority.host(), name));
            // The CONNECT was asked for by its host; the name comes only now.
            if let Some(AskedName(name)) = &asked {
                if session.runtime.is_passthrough(name).await {
                    let proxy = session.runtime.upstream_proxy().await;
                    if let Err(refusal) = proxy.check_asked_name(name) {
                        log_blocked_tunnel(&session, &refusal).await;
                        if lists_refusal(&session, "CONNECT", &target, name).await {
                            bail!("{refusal} {REPEATS_NOT_LISTED}");
                        }
                        return Ok(());
                    }
                    let upstream = dial_tunnel_target(&session, &authority).await?;
                    let relayed = relay_passthrough_tunnel(
                        after(heard, client),
                        upstream,
                        state,
                        session,
                        target,
                        connect_capture,
                        started_at,
                        started,
                        request_http_version,
                        peer_addr,
                    )
                    .await;
                    // The tunnel's own row says how it ended.
                    if let Err(error) = relayed {
                        warn!(%peer_addr, ?error, "passthrough tunnel failed");
                    }
                    return Ok(());
                }
            }
            serve_https_mitm(
                client,
                hello,
                asked,
                deadline,
                state,
                session,
                authority,
                connect_capture,
                started_at,
                started,
                peer_addr,
                request_http_version,
            )
            .await
            .map_err(mitm_failed)
        }
        TunnelStart::Http => {
            record_connect_tunnel(
                &state,
                &session,
                target,
                connect_capture,
                started_at,
                started,
                request_http_version,
                vec![
                    "Plain HTTP through the tunnel; its requests are recorded as they pass."
                        .to_string(),
                ],
                None,
            )
            .await;
            serve_tunnel_requests(client, "http", state, session, peer_addr, authority, None).await;
            Ok(())
        }
        TunnelStart::Other => {
            let (upstream, via_proxy) = match upstream {
                Some(upstream) => upstream,
                None => dial_tunnel_target(&session, &authority)
                    .await
                    .map_err(|error| {
                        anyhow!("CONNECT tunnel could not reach the target: {error}")
                    })?,
            };
            let neither = "Neither TLS nor HTTP: relayed and recorded in TCP history.";
            let mut notes = vec![neither.to_string()];
            notes.extend(led_tunnel_note(&session, "https", &target).await);
            record_connect_tunnel(
                &state,
                &session,
                target.clone(),
                connect_capture,
                started_at,
                started,
                request_http_version,
                notes,
                None,
            )
            .await;
            let upstream = (Box::new(upstream) as Box<dyn Io>, via_proxy);
            relay_raw_tunnel(&session, client, upstream, peer_addr, target, false).await;
            Ok(())
        }
    }
}

/// Relays a tunnel that carries no HTTP, and records it in TCP history.
/// `decrypted` says that both ends are in TLS.
async fn relay_raw_tunnel(
    session: &SessionContext,
    client: Box<dyn Io>,
    (upstream, via_proxy): (Box<dyn Io>, bool),
    peer_addr: SocketAddr,
    target: String,
    decrypted: bool,
) {
    let peer = SocketAddr::new(peer_addr.ip().to_canonical(), peer_addr.port());
    // A raw CONNECT relay can carry live traffic, which an idle browser
    // keep-alive socket does not: it holds the session for switches while
    // bytes pass.
    let activity = TunnelActivity::new(session.id());
    // The TCP record holds how the relay went.
    let _ = relay_marking_activity(
        activity.clone(),
        session.tcp_capture.relay_tunnel(
            Box::new(MarksTunnelActivity {
                stream: client,
                activity,
            }),
            upstream,
            peer.to_string(),
            target,
            TcpSource::Connect,
            via_proxy,
            decrypted,
        ),
    )
    .await;
}

trait EmptyStringExt {
    fn if_empty_then(self, fallback: &str) -> String;
}

impl EmptyStringExt for String {
    fn if_empty_then(self, fallback: &str) -> String {
        if self.is_empty() {
            fallback.to_string()
        } else {
            self
        }
    }
}

fn local_response_wire_body(status: StatusCode, request_method: &str, body: Vec<u8>) -> Vec<u8> {
    if response_must_not_include_body(status, request_method) {
        Vec::new()
    } else {
        body
    }
}

fn build_local_response(status: StatusCode, headers: HeaderMap, body: Vec<u8>) -> Response<Body> {
    build_local_response_for_method(status, headers, body, "GET")
}

fn build_local_response_for_method(
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
    request_method: &str,
) -> Response<Body> {
    let body = local_response_wire_body(status, request_method, body);
    let len = body.len();
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    if response_allows_synthesized_content_length(status)
        && !response_must_not_include_body(status, request_method)
    {
        if let Ok(value) = HeaderValue::from_str(&len.to_string()) {
            response.headers_mut().insert(CONTENT_LENGTH, value);
        }
    } else if response_must_not_include_content_length(status) {
        response.headers_mut().remove(CONTENT_LENGTH);
    }
    response
}

async fn serve_special_host_tls(
    upgrade: hyper::upgrade::OnUpgrade,
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    connect_target: String,
    connect_capture: MessageRecord,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    request_http_version: Version,
) -> Result<()> {
    let upgraded = match upgrade.await {
        Ok(upgraded) => upgraded,
        Err(error) => {
            let message = format!("CONNECT upgrade failed for special host: {error}");
            record_connect_post_ok_tunnel_failure(
                &state,
                &session,
                connect_target.clone(),
                connect_capture,
                started_at,
                started,
                message.clone(),
                request_http_version,
            )
            .await;
            return Err(anyhow!(message));
        }
    };
    let upgraded = TokioIo::new(upgraded);
    let acceptor: TlsAcceptor = match state.certificates.tls_acceptor() {
        Ok(acceptor) => acceptor,
        Err(error) => {
            let message = format!("failed to build special host TLS certificate: {error}");
            record_connect_post_ok_tunnel_failure(
                &state,
                &session,
                connect_target.clone(),
                connect_capture,
                started_at,
                started,
                message.clone(),
                request_http_version,
            )
            .await;
            return Err(anyhow!(message));
        }
    };
    let tls_stream = match tokio::time::timeout(TLS_ACCEPT_TIMEOUT, acceptor.accept(upgraded)).await
    {
        Ok(Ok(tls_stream)) => tls_stream,
        Ok(Err(error)) => {
            let message = format!("TLS handshake failed for special host: {error}");
            record_connect_post_ok_tunnel_failure(
                &state,
                &session,
                connect_target.clone(),
                connect_capture,
                started_at,
                started,
                message.clone(),
                request_http_version,
            )
            .await;
            return Err(anyhow!(message));
        }
        Err(_) => {
            let message = "TLS handshake timed out for special host".to_string();
            record_connect_post_ok_tunnel_failure(
                &state,
                &session,
                connect_target.clone(),
                connect_capture,
                started_at,
                started,
                message.clone(),
                request_http_version,
            )
            .await;
            return Err(anyhow!(message));
        }
    };

    let request_authority = special_host_record_authority(&connect_target);
    let record = with_record_http_versions(
        TransactionRecord::tunnel(
            started_at,
            connect_target,
            Some(StatusCode::OK.as_u16()),
            started.elapsed().as_millis() as u64,
            connect_capture,
            vec![
                "CONNECT tunnel terminated locally for the Sniper certificate portal.".to_string(),
            ],
        ),
        Some(request_http_version),
        Some(Version::HTTP_11),
    );
    insert_and_persist_quiet(&state, &session, record, "special-host tunnel").await;

    let io = TokioIo::new(tls_stream);
    let special_host_authority = request_authority.clone();
    let service = service_fn(move |request| {
        handle_special_host_request(
            request,
            state.clone(),
            session.clone(),
            special_host_authority.clone(),
        )
    });
    let mut builder = AutoBuilder::new(TokioExecutor::new());
    builder
        .http1()
        .preserve_header_case(true)
        .title_case_headers(true);
    if let Err(error) = builder.serve_connection(io, service).await {
        warn!(
            ?error,
            "special host HTTP serving failed after CONNECT was recorded"
        );
    }
    Ok(())
}

fn special_host_record_authority(connect_target: &str) -> String {
    match connect_target.parse::<Authority>() {
        Ok(authority) if authority.port_u16() == Some(443) => authority.host().to_string(),
        _ => connect_target.to_string(),
    }
}

async fn serve_passthrough_tunnel(
    upgrade: hyper::upgrade::OnUpgrade,
    upstream: (tokio::net::TcpStream, bool),
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    target: String,
    request_capture: MessageRecord,
    started_at: chrono::DateTime<chrono::Utc>,
    started: Instant,
    request_http_version: Version,
    peer_addr: SocketAddr,
) -> Result<()> {
    let upgraded = match upgrade.await {
        Ok(upgraded) => upgraded,
        Err(error) => {
            let message = format!("CONNECT upgrade failed for passthrough tunnel: {error}");
            record_connect_post_ok_tunnel_failure(
                &state,
                &session,
                target,
                request_capture,
                started_at,
                started,
                message.clone(),
                request_http_version,
            )
            .await;
            return Err(anyhow!(message));
        }
    };
    relay_passthrough_tunnel(
        Box::new(TokioIo::new(upgraded)),
        upstream,
        state,
        session,
        target,
        request_capture,
        started_at,
        started,
        request_http_version,
        peer_addr,
    )
    .await
}

/// Relays a tunnel that Sniper does not decrypt.
#[allow(clippy::too_many_arguments)]
async fn relay_passthrough_tunnel(
    client_stream: Box<dyn Io>,
    (upstream_stream, via_proxy): (tokio::net::TcpStream, bool),
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    target: String,
    request_capture: MessageRecord,
    started_at: chrono::DateTime<chrono::Utc>,
    started: Instant,
    request_http_version: Version,
    peer_addr: SocketAddr,
) -> Result<()> {
    let led = led_tunnel_note(&session, "https", &target).await;
    let with_led = |note| [Some(note), led.clone()].into_iter().flatten().collect();
    let record = with_record_http_versions(
        TransactionRecord::tunnel(
            started_at,
            target.clone(),
            Some(StatusCode::OK.as_u16()),
            0,
            request_capture,
            with_led("SSL passthrough tunnel established.".to_string()),
        ),
        Some(request_http_version),
        Some(Version::HTTP_11),
    );
    let record_id = record.id;
    let mut _record_protection = None;
    if session.runtime.http_capture_enabled().await {
        let (insert_outcome, protection) = session
            .store
            .insert_in_progress(with_client_address(record))
            .await;
        _record_protection = Some(protection);
        persist_transaction_insert_outcome(&state, &session, insert_outcome).await;
    }

    // Its bytes are kept in TCP history, still undecrypted.
    let peer = SocketAddr::new(peer_addr.ip().to_canonical(), peer_addr.port());
    let activity = TunnelActivity::new(session.id());
    let result = relay_marking_activity(
        activity.clone(),
        session.tcp_capture.relay_tunnel(
            Box::new(MarksTunnelActivity {
                stream: client_stream,
                activity,
            }),
            Box::new(upstream_stream),
            peer.to_string(),
            target,
            TcpSource::Passthrough,
            via_proxy,
            false,
        ),
    )
    .await;

    let notes: Vec<String> = with_led(match &result {
        Ok((client_to_server, server_to_client)) => {
            format!(
                "SSL passthrough: {client_to_server} bytes sent, {server_to_client} bytes received"
            )
        }
        Err(error) => {
            format!("SSL passthrough tunnel error after CONNECT 200 was sent: {error}")
        }
    });

    let _ = update_transaction_record_quiet(
        &state,
        &session,
        record_id,
        "passthrough tunnel completion",
        |record| {
            record.duration_ms = started.elapsed().as_millis() as u64;
            record.notes = notes.clone();
        },
    )
    .await;

    result.context("passthrough tunnel relay failed")?;
    Ok(())
}

/// Reads a client's TLS hello, and leaves the bytes that were read in `heard`: a
/// tunnel that is not decrypted after all is relayed from its start.
async fn read_client_hello(
    client: &mut Box<dyn Io>,
    heard: &mut Vec<u8>,
) -> std::io::Result<rustls::server::Accepted> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let mut acceptor = rustls::server::Acceptor::default();
    let mut chunk = [0; 4096];
    loop {
        let read = client.read(&mut chunk).await?;
        if read == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        heard.extend_from_slice(&chunk[..read]);
        let mut unread = &chunk[..read];
        while !unread.is_empty() {
            acceptor.read_tls(&mut unread)?;
        }
        match acceptor.accept() {
            Ok(Some(accepted)) => return Ok(accepted),
            Ok(None) => {}
            Err((error, mut alert)) => {
                let mut answer = Vec::new();
                alert.write_all(&mut answer)?;
                let _ = client.write_all(&answer).await;
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, error));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn serve_https_mitm(
    client: Box<dyn Io>,
    hello: rustls::server::Accepted,
    asked: Option<AskedName>,
    deadline: tokio::time::Instant,
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    authority: Authority,
    connect_capture: MessageRecord,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    peer_addr: SocketAddr,
    request_http_version: Version,
) -> Result<()> {
    // The name the client asks for: one that looked it up itself opened the
    // tunnel to an address, and it checks the certificate for the name.
    let name = hello
        .client_hello()
        .server_name()
        .unwrap_or(authority.host())
        .to_owned();
    let offered: Vec<Vec<u8>> = hello
        .client_hello()
        .alpn()
        .map(|protocols| protocols.map(<[u8]>::to_vec).collect())
        .unwrap_or_default();
    let mut config = state
        .certificates
        .server_config_for_host(&name)
        .with_context(|| format!("failed to build MITM certificate for {name}"))?;
    // A client that names its protocol, and none that is HTTP, gets the one its
    // server chooses: MQTT and mail clients take no other.
    let mut upstream = None;
    let speaks_http1 = offered.iter().any(|name| name.starts_with(b"http/"));
    let speaks_http2 = offered.iter().any(|name| name == b"h2");
    if speaks_http2 && !speaks_http1 {
        // A gRPC client. A browser names both and gets HTTP/1.1.
        let mut http2 = (*config).clone();
        http2.alpn_protocols = vec![b"h2".to_vec()];
        config = Arc::new(http2);
    } else if !offered.is_empty() && !speaks_http1 {
        let (server, via_proxy) =
            dial_tunnel_target_over_tls(&session, &authority, &name, offered).await?;
        let mut chosen = (*config).clone();
        chosen.alpn_protocols = Vec::from_iter(server.get_ref().1.alpn_protocol().map(Vec::from));
        config = Arc::new(chosen);
        upstream = Some((Box::new(server) as Box<dyn Io>, via_proxy));
    }
    let handshake = tokio_rustls::StartHandshake::from_parts(hello, client).into_stream(config);
    let unread = |reason, error: std::io::Error| unread_tls(&authority, Some(&name), reason, error);
    let tls_stream = tokio::time::timeout_at(deadline, handshake)
        .await
        .map_err(|late| unread(UnreadReason::HandshakeFailed, late.into()))?
        .map_err(|error| unread(UnreadReason::of_handshake(&error), error))?;
    let opened = Instant::now();
    // A browser names HTTP in the handshake. One that names nothing is known by
    // what it says.
    let named = tls_stream.get_ref().1.alpn_protocol().is_some();
    let (client, start, upstream): (Box<dyn Io>, _, _) = match upstream {
        Some(upstream) => (Box::new(tls_stream), TunnelStart::Other, Some(upstream)),
        None if named => (Box::new(tls_stream), TunnelStart::Http, None),
        None => sniff_decrypted(tls_stream, &session, &authority, &name).await,
    };
    if start != TunnelStart::Http {
        let upstream = match upstream {
            Some(upstream) => upstream,
            None => {
                let (server, via_proxy) =
                    dial_tunnel_target_over_tls(&session, &authority, &name, Vec::new()).await?;
                (Box::new(server) as Box<dyn Io>, via_proxy)
            }
        };
        let target = authority.as_str().to_string();
        let mut notes = vec![crate::model::DECRYPTED_TCP_NOTE.to_string()];
        notes.extend(led_tunnel_note(&session, "https", &target).await);
        record_connect_tunnel(
            &state,
            &session,
            target.clone(),
            connect_capture,
            started_at,
            started,
            request_http_version,
            notes,
            None,
        )
        .await;
        relay_raw_tunnel(&session, client, upstream, peer_addr, target, true).await;
        return Ok(());
    }
    let row = record_connect_tunnel(
        &state,
        &session,
        authority.as_str().to_string(),
        connect_capture,
        started_at,
        started,
        request_http_version,
        vec![format!(
            "HTTPS MITM terminated locally and is forwarding upstream traffic for {}.",
            authority.host()
        )],
        None,
    )
    .await;
    let (tunnel_state, tunnel_session) = (state.clone(), session.clone());
    let requested = serve_tunnel_requests(
        client,
        "https",
        tunnel_state,
        tunnel_session,
        peer_addr,
        authority.clone(),
        asked,
    )
    .await;
    if !requested && opened.elapsed() < TLS_DROPPED {
        let host = unread_host(&authority, Some(&name));
        update_transaction_record_quiet(&state, &session, row, "dropped TLS", |record| {
            let reason = UnreadReason::NoRequest;
            record.notes = vec![format!("HTTPS MITM ended for {host}: {reason}.")];
            record.unread = Some(UnreadTls {
                host: host.clone(),
                reason,
            });
        })
        .await;
    }
    Ok(())
}

/// Goes with the answer to a request that its server reset. An HTTP/2 client gets
/// that reset in place of the answer, and by its reason knows whether it can
/// send the request again: one to a 502 may be sent twice.
#[derive(Clone, Debug)]
struct ResetByServer(Arc<dyn std::error::Error + Send + Sync>);

impl std::fmt::Display for ResetByServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the server reset the request")
    }
}

impl std::error::Error for ResetByServer {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&*self.0)
    }
}

/// Serves the HTTP requests a CONNECT tunnel carries, decrypted or plain, and
/// says whether any came.
async fn serve_tunnel_requests<I>(
    io: I,
    scheme: &'static str,
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    peer_addr: SocketAddr,
    authority: Authority,
    asked: Option<AskedName>,
) -> bool
where
    I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let connect_authority = authority.to_string();
    let authority_in_tunnel = authority.clone();
    let log_session = session.clone();
    let requested = Arc::new(AtomicBool::new(false));
    let request_came = requested.clone();
    let client = CLIENT_CONNECTION.try_with(Arc::clone).ok();
    let service = service_fn(move |mut request: Request<Incoming>| {
        request_came.store(true, Ordering::Relaxed);
        let over_h2 = request.version() == Version::HTTP_2;
        let asked = match over_h2.then(|| site_named_by(&request)).flatten() {
            // The name that the server goes by, whatever TLS was asked for.
            Some(name) => AskedName::in_tunnel_to(authority_in_tunnel.host(), name.host()),
            None => asked.clone().or_else(|| {
                (scheme == "http")
                    .then(|| AskedName::of_plain_request(&authority_in_tunnel, &request))
                    .flatten()
            }),
        };
        if let Some(asked) = asked {
            request.extensions_mut().insert(asked);
        }
        let read = ReadRequest::new(
            &request,
            &state,
            Some(&session),
            scheme,
            Some(connect_authority.clone()),
        );
        let answer = read.until_answered(handle_tunnel_request(
            request,
            state.clone(),
            session.clone(),
            peer_addr,
            connect_authority.clone(),
            scheme,
        ));
        // hyper runs each HTTP/2 stream in a task of its own.
        let client = client.clone();
        async move {
            let Ok(mut answer) = match client {
                Some(client) => CLIENT_CONNECTION.scope(client, answer).await,
                None => answer.await,
            };
            match answer.extensions_mut().remove::<ResetByServer>() {
                Some(reset) => Err(reset),
                None => Ok(answer),
            }
        }
    });
    let mut builder = AutoBuilder::new(TokioExecutor::new());
    builder
        .http1()
        .preserve_header_case(true)
        .title_case_headers(true);
    builder
        .http2()
        .initial_connection_window_size(HTTP2_CONNECTION_WINDOW)
        // The server's own limit holds. hyper has one of 200.
        .max_concurrent_streams(None)
        .max_header_list_size(HTTP2_MAX_HEADERS);
    if let Err(error) = builder
        .serve_connection_with_upgrades(TokioIo::new(io), service)
        .await
    {
        warn!(%peer_addr, target = %authority, %error, scheme, "HTTP serving failed after CONNECT was recorded");
        if let Some(error) = error.downcast_ref::<hyper::Error>() {
            let whose = format!("from {} to {authority}", peer_addr.ip().to_canonical());
            log_unread_request(&log_session, error, &whose).await;
            requested.fetch_or(error.is_parse(), Ordering::Relaxed);
        }
    }
    requested.load(Ordering::Relaxed)
}

async fn handle_special_host_request(
    request: Request<Incoming>,
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    request_authority: String,
) -> Result<Response<Body>, Infallible> {
    let started_at = Utc::now();
    let started = Instant::now();
    let (parts, mut body) = request.into_parts();
    let request_http_version = parts.version;
    let path = parts
        .uri
        .path_and_query()
        .map(|value| value.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());
    let body_bytes = match collect_body(&mut body).await {
        Ok(bytes) => bytes,
        Err(error) => {
            let message = error.to_string();
            let request_capture = MessageRecord::from_headers_and_body(
                &parts.headers,
                &[],
                state.config.body_preview_bytes,
            );
            let (response, response_capture) = synthetic_error_response_for_method(
                error.status(),
                &message,
                &state,
                parts.method.as_str(),
            );
            insert_and_persist_quiet(
                &state,
                &session,
                with_record_http_versions(
                    TransactionRecord::http(
                        started_at,
                        parts.method.to_string(),
                        "https".to_string(),
                        request_authority.clone(),
                        path,
                        Some(error.status().as_u16()),
                        started.elapsed().as_millis() as u64,
                        request_capture,
                        Some(response_capture),
                        vec![message],
                        None,
                        None,
                    ),
                    Some(request_http_version),
                    Some(Version::HTTP_11),
                ),
                "special host body collection failed",
            )
            .await;
            return Ok(response);
        }
    };
    let request_capture = MessageRecord::from_headers_and_body(
        &parts.headers,
        body_bytes.as_ref(),
        state.config.body_preview_bytes,
    );
    let proxy_addr = state.proxy_addr_for_session(session.id()).await;
    let response = special_host::respond(&path, &parts.method, state.as_ref(), true, proxy_addr);
    let special_host::SpecialHostResponse {
        status,
        headers,
        body,
        notes,
    } = response;
    let response_body = local_response_wire_body(status, parts.method.as_str(), body);
    let response_capture = MessageRecord::from_headers_and_body(
        &headers,
        response_body.as_ref(),
        state.config.body_preview_bytes,
    );

    insert_and_persist_quiet(
        &state,
        &session,
        with_record_http_versions(
            TransactionRecord::http(
                started_at,
                parts.method.to_string(),
                "https".to_string(),
                request_authority,
                path,
                Some(status.as_u16()),
                started.elapsed().as_millis() as u64,
                request_capture,
                Some(response_capture),
                notes,
                None,
                None,
            ),
            Some(request_http_version),
            Some(Version::HTTP_11),
        ),
        "special-host request",
    )
    .await;

    Ok(build_local_response_for_method(
        status,
        headers,
        response_body,
        parts.method.as_str(),
    ))
}

async fn handle_tunnel_request(
    request: Request<Incoming>,
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    peer_addr: SocketAddr,
    connect_authority: String,
    scheme: &'static str,
) -> Result<Response<Body>, Infallible> {
    // Register in-flight requests inside a CONNECT tunnel so a non-forced
    // session switch does not mistake the tunnel for an idle keep-alive socket.
    let _owner = remember_active_proxy_session_owner(session.id(), PROXY_WORK_HTTP_REQUEST);
    Ok(handle_forwardable_request(
        request,
        state,
        session,
        peer_addr,
        scheme,
        Some(connect_authority),
        scheme == "https",
    )
    .await)
}

async fn forward_http_request(
    parts: Parts,
    request_bytes: Bytes,
    live: Option<LiveBody>,
    absolute_uri: Uri,
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    peer_addr: SocketAddr,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    secure_special_host: bool,
) -> Response<Body> {
    let request_http_version = parts.version;
    let asked = parts.extensions.get::<AskedName>().cloned();
    let editable_request = editable_request_from_parts(&parts, &request_bytes, &absolute_uri);
    let client_request = editable_request.clone();
    let resolution = match &live {
        // Intercept shows a whole request, and was asked about a gRPC call.
        Some(_) => Ok(InterceptResolution::Forward {
            request: editable_request,
            edited: false,
            by_agent: false,
            unspaced: Vec::new(),
        }),
        None => {
            maybe_intercept_request(
                &state,
                session.clone(),
                peer_addr,
                editable_request,
                false,
                (started_at, started),
                Some(&parts),
            )
            .await
        }
    };
    let (intercepted_request, intercept_edited, by_agent, unspaced) = match resolution {
        Err(_) => return cancelled_intercept_response(parts.method.as_str()),
        Ok(InterceptResolution::Forward {
            request,
            edited,
            by_agent,
            unspaced,
        }) => (request, edited, by_agent, unspaced),
        Ok(InterceptResolution::Drop) => {
            let mut dropped = build_dropped_transaction(
                state.as_ref(),
                client_request,
                started_at,
                started,
                "Request dropped in intercept.",
                Some(request_http_version),
            );
            name_headers_as_the_client(&mut dropped.record.request.headers, &parts).await;
            insert_and_persist_quiet(&state, &session, dropped.record, "dropped request").await;
            return dropped.response;
        }
    };
    let agent_asked = by_agent.then(|| destination(&intercepted_request));
    let typed = intercept_edited.then(|| intercepted_request.headers.clone());
    let typed = typed.unwrap_or_default();
    let intercept_original = intercept_edited
        .then(|| intercept_request_original(&client_request, state.config.body_preview_bytes));
    let (mut forwarded_request, mut notes, match_replace_original, request_color) = match &live {
        // A rule replaces in a whole one.
        Some(live) if live.over_limit => {
            let note = format!(
                "The request body is over {} MiB: it is passed on as it comes. Intercept and Replace left the request alone, and only the first part of the body is kept.",
                MAX_PROXY_REQUEST_BODY_BYTES >> 20
            );
            (intercepted_request, vec![note], None, None)
        }
        _ => {
            let applied = apply_request_match_replace(
                session.as_ref(),
                UsedIn::Proxy,
                intercepted_request,
                (!intercept_edited).then_some(&parts),
                state.config.body_preview_bytes,
            );
            match applied.await {
                Ok(applied) => applied,
                Err(answered) => {
                    let version = Some(request_http_version);
                    let given = answered.or_original(intercept_original);
                    let answer = given.to_client(&state, &session, started_at, started, version);
                    return Box::pin(answer).await;
                }
            }
        }
    };
    // What the client actually sent wins: match/replace only ever saw the edited
    // request, so its capture is not the true original once intercept changed it.
    let mut original_request_capture = intercept_original.or(match_replace_original);
    if let Some(original) = &mut original_request_capture {
        name_headers_as_the_client(&mut original.message.headers, &parts).await;
    }
    // When neither Intercept nor Request Match & Replace mutated the request,
    // forward the original raw `HeaderMap` bytes so non-UTF-8 `obs-text` header
    // values pass through intact instead of undergoing lossy UTF-8 round-tripping.
    let raw_request_headers =
        (!intercept_edited && original_request_capture.is_none()).then(|| {
            settle_raw_request_headers(
                normalize_h2_cookie_headers_if_needed(parts.headers, Some(request_http_version)),
                live.is_none().then_some(request_bytes.len()),
                absolute_uri
                    .authority()
                    .map_or("", |authority| authority.as_str()),
            )
        });

    // Re-check remote-client and proxy-loop guards whenever Intercept or
    // Match & Replace rewrote the request target/host so a remote proxy client
    // cannot pivot into Sniper's own listeners via a post-guard rewrite.
    if intercept_edited || original_request_capture.is_some() {
        if let Some(refusal) = refuse_mutated_request(
            &state,
            &session,
            peer_addr.ip(),
            &forwarded_request,
            intercept_edited,
            notes.clone(),
            request_http_version,
            started_at,
            started,
        )
        .await
        {
            return refusal;
        }
    }
    if let Some(refusal) = refuse_outside_scope(
        &state,
        &session,
        &forwarded_request,
        asked.as_ref(),
        request_http_version,
        started_at,
        started,
    )
    .await
    {
        return refusal;
    }

    let upstream_insecure = session.runtime.upstream_insecure().await;
    let upstream_proxy = session.runtime.upstream_proxy().await;
    let mut as_written = None;
    // An HTTP/2 client's server may speak nothing else, and a connection that is
    // signed in is not left: there the row says what stayed here.
    let by_a_rule = !intercept_edited
        && original_request_capture.is_some()
        && request_http_version != Version::HTTP_2
        && rule_wrote_for_the_relay(&client_request, &forwarded_request)
        && !needs_its_own_connection(session.id(), &forwarded_request);
    if by_a_rule {
        take_out_h2c_offer(&mut forwarded_request.headers);
    }
    if (intercept_edited || by_a_rule) && !special_host::is_special_host(&forwarded_request.host) {
        let written = edit_as_written(
            &state,
            &session,
            &upstream_proxy,
            &mut forwarded_request,
            request_http_version,
            // It chose nothing in a request that it let go as it came.
            agent_asked.filter(|_| intercept_edited),
            (&typed, &unspaced),
            &mut notes,
        );
        as_written = match written.await {
            Ok(written) => written,
            // A rule changed it since it was let go, or the relay writes it.
            Err(why) => {
                return record_http_rejection(
                    &state,
                    &session,
                    RejectedRequestIdentity::of_editable(&forwarded_request),
                    &header_map_from_records(&forwarded_request.headers),
                    &forwarded_request.body_bytes(),
                    Some(request_http_version),
                    started_at,
                    started,
                    StatusCode::BAD_REQUEST,
                    why.to_string(),
                    "edited request",
                )
                .await
            }
        };
    }
    // An edit or a rule gave the names, where one changed the request.
    let mut came_with = parts.extensions;
    if raw_request_headers.is_none() && request_http_version != Version::HTTP_2 {
        let named = Box::pin(extensions_that_name(&forwarded_request.headers)).await;
        came_with.extend(named.unwrap_or_default());
    }
    let route = forward_route(
        session.id(),
        upstream_insecure,
        &upstream_proxy,
        &forwarded_request,
        asked.as_ref(),
        request_http_version,
        as_written.as_ref(),
        host_as_written(&client_request) != host_as_written(&forwarded_request),
    );
    let ForwardRoute {
        client,
        named,
        peer,
    } = match route {
        Ok(route) => route,
        Err(_) => {
            return text_response_for_method(
                StatusCode::BAD_GATEWAY,
                "Invalid upstream proxy configuration".to_string(),
                &forwarded_request.method,
            )
        }
    };
    // Told apart here once: whether an answer waits for its whole body depends
    // on them too.
    let came = original_request_capture.as_ref();
    let response_rules = (session.match_replace)
        .applying_to_answer(
            UsedIn::Proxy,
            &forwarded_request.host,
            &forwarded_request.path,
            came.map_or(&forwarded_request.path, |it| &it.path),
        )
        .await;
    // A rule or an edit can have asked for the head alone. Its length is of a
    // body that this client would wait for.
    let lacks_its_body =
        forwarded_request.method.eq_ignore_ascii_case("HEAD") && parts.method != http::Method::HEAD;
    if !special_host::is_special_host(&forwarded_request.host) {
        let mut response = Box::pin(execute_streaming_http_exchange(
            state.clone(),
            session.clone(),
            &client,
            forwarded_request,
            started_at,
            started,
            notes,
            secure_special_host,
            original_request_capture,
            Some(request_http_version),
            None,
            named.as_deref(),
            SocketPeerCapture::ForwardedHttp(peer),
            request_color,
            response_rules,
            raw_request_headers,
            Some(came_with),
            live,
            as_written,
        ))
        .await;
        if lacks_its_body {
            response.headers_mut().remove(CONTENT_LENGTH);
        }
        return response;
    }

    let response_method = forwarded_request.method.clone();
    let exchange = execute_http_exchange(
        state.clone(),
        session.clone(),
        &client,
        forwarded_request,
        started_at,
        started,
        notes,
        secure_special_host,
        original_request_capture,
        Some(request_http_version),
        None,
        named.as_deref(),
        None,
        SocketPeerCapture::ForwardedHttp(peer),
        request_color,
        UsedIn::Proxy,
        None,
        raw_request_headers,
        Some(came_with),
        None,
    )
    .await;
    pass_on_whole_answer(&state, session, exchange, &response_method).await
}

/// Sends on an answer that was read whole, and makes its row. Intercept holds
/// it first, if it is on.
async fn pass_on_whole_answer(
    state: &Arc<AppState>,
    session: Arc<SessionContext>,
    exchange: ExecutedExchange,
    response_method: &str,
) -> Response<Body> {
    let mut record = exchange.record;
    let mut trailers = HeaderMap::new();
    let client_response = match exchange.response {
        Ok(response) => {
            trailers.clone_from(&response.trailers);
            let intercepted = maybe_intercept_response(
                state,
                session.clone(),
                &record,
                (response.status, response.reason.as_ref()),
                &response.headers,
                &response.body,
            )
            .await;
            match intercepted {
                Err(_) => return cancelled_intercept_response(response_method),
                Ok(ResponseInterceptResolution::PassThrough) => {
                    // No intercept — use original raw bytes directly to avoid
                    // lossy UTF-8 conversion that corrupts gzip/br bodies.
                    response.for_client(response_method)
                }
                Ok(ResponseInterceptResolution::Forward {
                    response: edited,
                    edited: was_edited,
                }) => {
                    if !was_edited {
                        // Operator forwarded untouched (or Forward All / queue
                        // eviction): preserve the original raw headers and
                        // compressed body verbatim, just like PassThrough.
                        response.for_client(response_method)
                    } else {
                        let mut headers = verbatim_header_map_from_records(&edited.headers);
                        keep_bytes_that_came(&mut headers, &response.headers);
                        let body = Bytes::from(edited.body_bytes());
                        let status = StatusCode::from_u16(edited.status)
                            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                        keep_server_answer(&mut record, status);
                        record.status = Some(status.as_u16());
                        record.response = Some(MessageRecord::from_headers_and_body(
                            &headers,
                            body.as_ref(),
                            state.config.body_preview_bytes,
                        ));
                        let reason = match edited.reason {
                            Some(words) => ReasonPhrase::try_from(words).ok(),
                            // The server's belong to the status they came with.
                            None => response.reason.filter(|_| status == response.status),
                        };
                        with_reason(
                            rebuild_response(headers, status, body, response_method),
                            reason,
                        )
                    }
                }
                Ok(ResponseInterceptResolution::Drop) => {
                    let message = "Response dropped in intercept.";
                    let (response, response_capture) = synthetic_error_response_for_method(
                        StatusCode::BAD_GATEWAY,
                        message,
                        state,
                        response_method,
                    );
                    keep_server_answer(&mut record, StatusCode::BAD_GATEWAY);
                    record.status = Some(StatusCode::BAD_GATEWAY.as_u16());
                    record.response = Some(response_capture);
                    record = record.with_response_http_version(Version::HTTP_11);
                    record.notes.push(message.to_string());
                    // They say how the dropped answer went.
                    trailers.clear();
                    record.response_trailers.clear();
                    response
                }
            }
        }
        Err(error) => text_response_for_method(error.status, error.message, response_method),
    };

    store_record_and_scan(state, &session, record).await;
    with_trailers(client_response, trailers)
}

/// Keeps what the server actually sent before an edit or a drop of the held
/// response overwrites it, so the history view has an original to show and
/// passive scans read the upstream status.
fn keep_server_answer(record: &mut TransactionRecord, shown: StatusCode) {
    if record.original_response.is_none() {
        record.original_response = record.response.clone();
    }
    // Its status too, when it changes: the scan judges the server by what is
    // kept here.
    if record.original_status.is_none() && record.status != Some(shown.as_u16()) {
        record.original_status = record.status;
    }
}

async fn forward_websocket_request(
    parts: Parts,
    request_bytes: Bytes,
    absolute_uri: Uri,
    on_upgrade: hyper::upgrade::OnUpgrade,
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    peer_addr: SocketAddr,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    secure_special_host: bool,
) -> Response<Body> {
    let request_http_version = parts.version;
    let asked = parts.extensions.get::<AskedName>().cloned();
    let client_request_headers = parts.headers.clone();
    let editable_request = editable_request_from_parts(&parts, &request_bytes, &absolute_uri);
    let client_request = editable_request.clone();
    let (forwarded_request, ws_intercept_edited, agent_asked, unspaced) =
        match maybe_intercept_request(
            &state,
            session.clone(),
            peer_addr,
            editable_request,
            true,
            (started_at, started),
            Some(&parts),
        )
        .await
        {
            Err(_) => return cancelled_intercept_response(parts.method.as_str()),
            Ok(InterceptResolution::Forward {
                request,
                edited,
                by_agent,
                unspaced,
            }) => {
                let agent_asked = by_agent.then(|| destination(&request));
                (request, edited, agent_asked, unspaced)
            }
            Ok(InterceptResolution::Drop) => {
                let mut dropped = build_dropped_transaction(
                    state.as_ref(),
                    client_request,
                    started_at,
                    started,
                    "WebSocket upgrade dropped in intercept.",
                    Some(request_http_version),
                );
                name_headers_as_the_client(&mut dropped.record.request.headers, &parts).await;
                insert_and_persist_quiet(
                    &state,
                    &session,
                    dropped.record,
                    "dropped websocket upgrade",
                )
                .await;
                return dropped.response;
            }
        };
    let typed = ws_intercept_edited.then(|| forwarded_request.headers.clone());
    let ws_intercept_original = ws_intercept_edited
        .then(|| intercept_request_original(&client_request, state.config.body_preview_bytes));
    let applied = apply_request_match_replace(
        session.as_ref(),
        UsedIn::Proxy,
        forwarded_request,
        (!ws_intercept_edited).then_some(&parts),
        state.config.body_preview_bytes,
    );
    let (mut forwarded_request, mut request_notes, match_replace_original, request_color) =
        match applied.await {
            Ok(applied) => applied,
            // An edit in Intercept made a request like any other of it.
            Err(answered) => {
                let version = Some(request_http_version);
                let given = answered.or_original(ws_intercept_original);
                let answer = given.to_client(&state, &session, started_at, started, version);
                return Box::pin(answer).await;
            }
        };
    let mut original_request_capture = ws_intercept_original.or(match_replace_original);
    if let Some(original) = &mut original_request_capture {
        name_headers_as_the_client(&mut original.message.headers, &parts).await;
    }
    // Where the agent's edit went was checked while it was held.
    if agent_asked.is_some_and(|asked| asked != destination(&forwarded_request)) {
        return record_http_rejection(
            &state,
            &session,
            RejectedRequestIdentity::of_editable(&forwarded_request),
            &header_map_from_records(&forwarded_request.headers),
            &forwarded_request.body_bytes(),
            Some(request_http_version),
            started_at,
            started,
            StatusCode::BAD_REQUEST,
            NAMED_BY_A_RULE.to_string(),
            "edited websocket upgrade",
        )
        .await;
    }
    // Intercept or a rule may have changed where it goes, as for HTTP.
    if original_request_capture.is_some() {
        if let Some(refusal) = refuse_mutated_request(
            &state,
            &session,
            peer_addr.ip(),
            &forwarded_request,
            false,
            request_notes.clone(),
            request_http_version,
            started_at,
            started,
        )
        .await
        {
            return refusal;
        }
    }
    if let Some(refusal) = refuse_outside_scope(
        &state,
        &session,
        &forwarded_request,
        asked.as_ref(),
        request_http_version,
        started_at,
        started,
    )
    .await
    {
        return refusal;
    }

    if !is_websocket_upgrade_editable(&forwarded_request) {
        let response_method = forwarded_request.method.clone();
        let route = forward_route(
            session.id(),
            session.runtime.upstream_insecure().await,
            &session.runtime.upstream_proxy().await,
            &forwarded_request,
            asked.as_ref(),
            request_http_version,
            None,
            host_as_written(&client_request) != host_as_written(&forwarded_request),
        );
        let ForwardRoute { client, named, .. } = match route {
            Ok(route) => route,
            Err(_) => {
                return text_response_for_method(
                    StatusCode::BAD_GATEWAY,
                    "Invalid upstream proxy configuration".to_string(),
                    &forwarded_request.method,
                )
            }
        };
        let exchange = execute_http_exchange(
            state.clone(),
            session.clone(),
            &client,
            forwarded_request,
            started_at,
            started,
            merge_notes(
                request_notes,
                vec!["Request left intercept without websocket upgrade headers.".to_string()],
            ),
            secure_special_host,
            original_request_capture,
            Some(request_http_version),
            None,
            named.as_deref(),
            None,
            SocketPeerCapture::Disabled,
            request_color,
            UsedIn::Proxy,
            None,
            None,
            None,
            None,
        )
        .await;
        let record = exchange.record.clone();
        store_record_and_scan(&state, &session, record).await;
        return match exchange.response {
            Ok(response) => response.for_client(&response_method),
            Err(error) => text_response_for_method(error.status, error.message, &response_method),
        };
    }

    // Put back where a rule took it out, as in HTTP. An edit goes out as it is.
    if !ws_intercept_edited && as_written::named(&forwarded_request.headers, "host").is_none() {
        let host = HeaderRecord {
            name: "Host".to_string(),
            value: forwarded_request.host.clone(),
        };
        forwarded_request.headers.insert(0, host);
    }
    let request_headers = header_map_from_records(&forwarded_request.headers);
    let mut request_capture = MessageRecord::from_headers_and_body(
        &request_headers,
        &forwarded_request.body_bytes(),
        state.config.body_preview_bytes,
    );
    // As they were written: a map has them in lower case.
    let written = &mut request_capture.headers;
    written.clone_from(&forwarded_request.headers);
    if original_request_capture.is_none() {
        name_headers_as_the_client(written, &parts).await;
    }
    let request_path = normalize_request_path(&forwarded_request.path);
    if let Some(message) =
        websocket_upgrade_validation_error_for_editable(&forwarded_request, &request_headers)
    {
        return ExchangeMeta::from_request(
            &forwarded_request,
            request_path,
            started_at,
            started,
            request_capture,
            original_request_capture,
            Some(request_http_version),
        )
        .persist_error_quiet(
            &state,
            &session,
            StatusCode::BAD_REQUEST,
            message.to_string(),
            merge_notes(
                request_notes,
                vec![format!("Invalid WebSocket handshake: {message}")],
            ),
            None,
            request_color,
            "invalid edited websocket upgrade",
        )
        .await;
    }

    if special_host::is_special_host(&forwarded_request.host) {
        let response_method = forwarded_request.method.clone();
        let exchange = execute_http_exchange(
            state.clone(),
            session.clone(),
            &build_client(
                session.id(),
                session.runtime.upstream_insecure().await,
                &Default::default(),
            )
            .expect("direct client"),
            forwarded_request,
            started_at,
            started,
            merge_notes(
                request_notes,
                vec![
                    "WebSocket upgrades are not supported on the Sniper bootstrap host."
                        .to_string(),
                ],
            ),
            secure_special_host,
            original_request_capture,
            Some(request_http_version),
            None,
            None,
            None,
            SocketPeerCapture::Disabled,
            request_color,
            UsedIn::Proxy,
            None,
            None,
            None,
            None,
        )
        .await;
        insert_and_persist_quiet(
            &state,
            &session,
            exchange.record.clone(),
            "special-host websocket request",
        )
        .await;
        return match exchange.response {
            Ok(response) => rebuild_response(
                response.headers,
                response.status,
                response.body,
                &response_method,
            ),
            Err(error) => text_response_for_method(error.status, error.message, &response_method),
        };
    }

    let ws_meta = ExchangeMeta::from_request(
        &forwarded_request,
        request_path.clone(),
        started_at,
        started,
        request_capture.clone(),
        original_request_capture.clone(),
        Some(request_http_version),
    );
    if_cut(|cut| cut.note = Some(CLIENT_LEFT_BEFORE_ANSWER_NOTE));
    let mut handshake = request_capture.headers.clone();
    if !ws_intercept_edited && !rule_wrote_for_the_relay(&client_request, &forwarded_request) {
        // What the client's own Connection names is between it and the proxy.
        let named = request_headers.get_all(CONNECTION).iter();
        let named = named.filter_map(|value| value.to_str().ok());
        let named = named.flat_map(|value| value.split(',')).map(str::trim);
        let named = named.filter(|name| !["host", "upgrade"].contains(&&*name.to_lowercase()));
        let named = named.collect::<Vec<_>>();
        handshake.retain(|it| !named.iter().any(|name| it.name.eq_ignore_ascii_case(name)));
        let sent = header_map_from_records(&handshake);
        note_kept_from_the_server(&mut request_notes, &request_headers, &sent);
    }
    request_notes.extend(as_written::settle_upgrade(&mut handshake, ""));
    let unspaced = places_in(&handshake, &typed.unwrap_or_default(), &unspaced);
    request_notes.extend(as_written::unspaced_note(&handshake, &unspaced));
    let connected = connect_upstream_websocket(
        &forwarded_request,
        (&handshake, &unspaced),
        &client_request_headers,
        session.runtime.upstream_insecure().await,
        &session.runtime.upstream_proxy().await,
        asked.as_ref().map(|AskedName(name)| &**name),
    )
    .await;
    if !matches!(connected, Err(UpstreamWebSocketConnectError::Other(_))) {
        let (scheme, host) = (&forwarded_request.scheme, &forwarded_request.host);
        request_notes.extend(led_tunnel_note(&session, scheme, host).await);
    }
    if_cut(|cut| cut.note = None);
    let response = match connected {
        Ok(response) => response,
        Err(error) => {
            let UpstreamWebSocketConnectError::Http {
                status,
                line,
                headers,
                body,
                cut,
            } = error
            else {
                // Of a status that the server gave the row says enough, as in
                // HTTP: a page tries again every second.
                let url = websocket_url(&forwarded_request).unwrap_or_default();
                error.log(&session, "proxy", &url, Some(ws_meta.id)).await;
                let message = format!("WebSocket connect failed: {}", error.why(true));
                let notes = merge_notes(request_notes, vec![message.clone()]);
                return ws_meta
                    .persist_error_quiet(
                        &state,
                        &session,
                        StatusCode::BAD_GATEWAY,
                        message,
                        notes,
                        None,
                        request_color,
                        "websocket connect failure",
                    )
                    .await;
            };
            let (response_capture, flaw) = MessageRecord::from_answer(
                &headers,
                &body,
                body.len(),
                state.config.body_preview_bytes,
                cut.is_none(),
            );
            let mut notes = vec![format!("Upstream WebSocket handshake returned HTTP {line}")];
            notes.extend(cut.map(|cut| format!("The response body is incomplete: {cut:#}")));
            notes.extend(flaw);
            let record = ws_meta.into_record(
                status,
                Some(response_capture),
                merge_notes(request_notes, notes),
                None,
                Version::HTTP_11,
                None,
            );
            insert_and_persist_quiet(
                &state,
                &session,
                with_auto_color(record, request_color),
                "websocket upstream http response",
            )
            .await;
            return rebuild_response(headers, status, body, &forwarded_request.method);
        }
    };

    let response_headers = match build_websocket_client_response_headers(
        &client_request_headers,
        response.upstream_headers.clone(),
    ) {
        Ok(headers) => headers,
        Err(error) => {
            let message = format!("Invalid WebSocket handshake: {error}");
            let notes = merge_notes(request_notes, vec![message.clone()]);
            return ws_meta
                .persist_error_quiet(
                    &state,
                    &session,
                    StatusCode::BAD_REQUEST,
                    message,
                    notes,
                    None,
                    request_color,
                    "invalid websocket handshake",
                )
                .await;
        }
    };
    let original_response_capture = MessageRecord::from_headers_and_body(
        &response_headers,
        &[],
        state.config.body_preview_bytes,
    );
    let rules = (session.match_replace)
        .applying_to(
            UsedIn::Proxy,
            &forwarded_request.host,
            &forwarded_request.path,
        )
        .await;
    let applied_response = match_replace::apply_response_rules_with_bodyless(
        response_headers,
        Bytes::new(),
        rules,
        response_must_not_include_body(StatusCode::SWITCHING_PROTOCOLS, &forwarded_request.method),
    );
    let response_color = applied_response
        .annotations
        .color
        .clone()
        .or(request_color.clone());
    request_notes.extend(applied_response.annotations.notes.clone());
    let original_response_capture = applied_response
        .traffic_changed
        .then_some(original_response_capture);
    if applied_response.traffic_changed {
        session
            .event_log
            .push_about(
                EventLevel::Info,
                "match_replace",
                "Rules applied",
                applied_response.notes.join(" | "),
                "replace",
            )
            .await;
    }
    if let Some(error) = websocket_response_validation_error(
        &client_request_headers,
        &response.upstream_headers,
        &applied_response.headers,
    ) {
        let message = format!("Invalid WebSocket handshake response: {error}");
        let notes = merge_notes(
            merge_notes(request_notes, applied_response.notes),
            vec![message.clone()],
        );
        return ws_meta
            .persist_error_quiet(
                &state,
                &session,
                StatusCode::BAD_REQUEST,
                message,
                notes,
                original_response_capture,
                response_color,
                "invalid websocket response",
            )
            .await;
    }

    let response_capture = MessageRecord::from_headers_and_body(
        &applied_response.headers,
        &[],
        state.config.body_preview_bytes,
    );
    let capture_enabled = session.runtime.websocket_capture_enabled().await;
    let http_record = ws_meta.into_record(
        StatusCode::SWITCHING_PROTOCOLS,
        Some(response_capture.clone()),
        merge_notes(
            merge_notes(request_notes, applied_response.notes),
            vec![websocket_upgrade_transaction_note(capture_enabled).to_string()],
        ),
        original_response_capture,
        Version::HTTP_11,
        None,
    );
    let id = Uuid::new_v4();
    let about = if capture_enabled {
        ("websockets", id)
    } else {
        ("history", http_record.id)
    };
    let row = http_record.id;
    insert_and_persist_quiet(
        &state,
        &session,
        with_auto_color(http_record, response_color),
        "websocket upgrade transaction",
    )
    .await;
    // Not by `store_record_and_scan`: it tells the auto scan, which sends.
    if let Some(record) = session.store.shared(row).await {
        scan_record_for_session(&state, &session, record);
    }
    session
        .event_log
        .push_about(
            EventLevel::Info,
            "websocket",
            "Session opened",
            format!(
                "{}{}",
                forwarded_request.host,
                target_for_the_log(&request_path)
            ),
            about,
        )
        .await;

    let recorder = capture_enabled.then(|| {
        let recorder = WebSocketRecorder::start(&state, &session, id, started);
        recorder.open(WebSocketSessionRecord {
            id,
            sequence: 0,
            started_at,
            closed_at: None,
            duration_ms: None,
            scheme: forwarded_request.scheme.clone(),
            host: forwarded_request.host.clone(),
            path: request_path.clone(),
            status: Some(StatusCode::SWITCHING_PROTOCOLS.as_u16()),
            request: request_capture,
            response: Some(response_capture),
            frames: Vec::new(),
            notes: vec!["Live relay established.".to_string()],
        });
        recorder
    });
    persist_session_state_quiet(&session);

    let relay_id = Uuid::new_v4();
    let (relay_abort, relay_registration) = AbortHandle::new_pair();
    remember_live_websocket_relay(relay_id, recorder.clone(), &session, relay_abort);

    spawn_tracked_proxy_task(session.id(), PROXY_WORK_WEBSOCKET, async move {
        let relay = relay_websocket_session(on_upgrade, response, recorder.clone());
        // Both sockets are closed by now, before their end is recorded: that
        // waits for the frames still to be written.
        let ended = Abortable::new(relay, relay_registration).await;
        match ended {
            Ok(Err(error)) => {
                warn!(
                    %peer_addr,
                    host = %forwarded_request.host,
                    path = %request_path,
                    ?error,
                    "websocket relay failed"
                );
                if let Some(recorder) = &recorder {
                    recorder.close(format!("Relay error: {error}")).await;
                }
            }
            Err(_aborted) => {
                close_aborted_live_websocket_relay(
                    relay_id,
                    recorder.as_ref(),
                    "Proxy shutdown closed the live WebSocket relay.",
                )
                .await;
            }
            Ok(Ok(close_note)) => {
                if let Some(recorder) = &recorder {
                    recorder.close(close_note.clone()).await;
                    session
                        .event_log
                        .push_about(
                            EventLevel::Info,
                            "websocket",
                            "Session closed",
                            format!(
                                "{}{}: {close_note}",
                                forwarded_request.host,
                                target_for_the_log(&request_path)
                            ),
                            about,
                        )
                        .await;
                    persist_session_state_quiet(&session);
                }
            }
        }
        forget_live_websocket_relay_unless_close_pending(relay_id);
    });

    build_local_response(
        StatusCode::SWITCHING_PROTOCOLS,
        applied_response.headers,
        Vec::new(),
    )
}

/// Whether Intercept stops this request.
async fn holds_request(session: &SessionContext, request: &EditableRequest) -> bool {
    session.runtime.intercept_enabled().await
        && !special_host::is_special_host(&request.host)
        && (!session.runtime.intercept_scope_only().await
            || session.runtime.is_in_scope(&request.host).await)
        && session.intercept_rules.matches_any(request).await
}

async fn maybe_intercept_request(
    state: &Arc<AppState>,
    session: Arc<SessionContext>,
    peer_addr: SocketAddr,
    request: EditableRequest,
    is_websocket: bool,
    (started_at, started): (chrono::DateTime<Utc>, Instant),
    client: Option<&Parts>,
) -> std::result::Result<InterceptResolution, futures_util::future::Aborted> {
    if !holds_request(&session, &request).await {
        return Ok(InterceptResolution::Forward {
            request,
            edited: false,
            by_agent: false,
            unspaced: Vec::new(),
        });
    }

    let id = Uuid::new_v4();
    let mut message = request_for_the_log(&request.method, &request.host, &request.path);
    if !peer_addr.ip().is_loopback() {
        message += &format!(" from {}", peer_addr.ip());
    }
    session
        .event_log
        .push_about(
            EventLevel::Info,
            "intercept",
            "Request queued",
            message,
            ("intercept", id),
        )
        .await;

    // Held from here until the operator decides, which can be longer than the
    // client waits.
    let mut kept = KeepsUnansweredRequest::of(
        state,
        &session,
        &request,
        (started_at, started),
        client,
        HELD_REQUEST_CUT_NOTE,
    )
    .await;
    if_cut(|cut| cut.note = None);
    let mut shown = with_decoded_body(&request).unwrap_or_else(|| request.clone());
    if let Some(client) = client {
        name_headers_as_the_client(&mut shown.headers, client).await;
    }
    if !is_websocket {
        take_out_h2c_offer(&mut shown.headers);
    }
    let resolution = run_abortable_intercept_wait(
        session.id(),
        session.intercepts.enqueue(InterceptRecord {
            id,
            started_at: Utc::now(),
            peer_addr: peer_addr.to_string(),
            request: shown,
            is_websocket,
        }),
    )
    .await
    .map(|resolution| match resolution {
        // What the client sent, and not the copy that the editor had.
        InterceptResolution::Forward { edited: false, .. } => InterceptResolution::Forward {
            request,
            edited: false,
            by_agent: false,
            unspaced: Vec::new(),
        },
        other => other,
    });
    if resolution.is_ok() {
        // The wait came back, so its caller decides what is recorded.
        kept.request = None;
        if_cut(|cut| cut.note = Some(CLIENT_LEFT_AT_ONCE_NOTE));
    } else {
        kept.note = HELD_REQUEST_SWITCHED_NOTE;
        // Only the cancelled consumer was closed. Keep other live queue entries
        // held even if activation subsequently fails or a different owner is busy.
        session.intercepts.discard_cancelled().await;
    }
    let held = session.intercepts.held().await;
    log_let_go(&session, &session.intercepts.let_go, held, "request").await;
    persist_session_state_quiet(&session);
    resolution
}

/// Takes out what a client offers its own connection, to go on in HTTP/2 there.
/// An edit goes out as the editor has it, and a server that takes the offer
/// answers with a 101 that nobody here can go on from.
fn take_out_h2c_offer(headers: &mut Vec<HeaderRecord>) {
    let is = |header: &HeaderRecord, name: &str| header.name.eq_ignore_ascii_case(name);
    let offers = |header: &HeaderRecord| {
        is(header, "upgrade") && header.value.trim().eq_ignore_ascii_case("h2c")
    };
    if !headers.iter().any(offers) {
        return;
    }
    headers.retain_mut(|header| {
        if is(header, "connection") {
            let tokens = header.value.split(',').map(str::trim);
            let kept = tokens.filter(|token| {
                !["upgrade", "http2-settings"].contains(&&*token.to_ascii_lowercase())
            });
            header.value = kept.collect::<Vec<_>>().join(", ");
            return !header.value.is_empty();
        }
        !is(header, "upgrade") && !is(header, "http2-settings")
    });
}

/// Says that a full queue sent on what it held, once for each time it is full,
/// and what went after that once there is room again. `held` is what the queue
/// holds now.
async fn log_let_go(
    session: &Arc<SessionContext>,
    let_go: &Arc<LetGo>,
    held: usize,
    what: &'static str,
) {
    if held < MAX_INTERCEPT_QUEUE_ENTRIES {
        say_let_go(session, let_go.take(), what).await;
    } else if let_go.untold() {
        let (session, let_go) = (session.clone(), let_go.clone());
        tokio::spawn(async move {
            // By then a burst is over, and one line has its number.
            tokio::time::sleep(Duration::from_secs(1)).await;
            say_let_go(&session, let_go.take(), what).await;
        });
    }
}

/// Intercept is on so that nothing leaves unseen, and no row says that these did.
async fn say_let_go(session: &Arc<SessionContext>, count: usize, what: &str) {
    if count == 0 {
        return;
    }
    let went = count_of(count, &format!("held {what}"));
    let message = format!(
        "{went} went on unedited, the oldest first. Intercept holds {MAX_INTERCEPT_QUEUE_ENTRIES} at most."
    );
    session
        .event_log
        .push_about(
            EventLevel::Warn,
            "intercept",
            "Intercept queue full",
            message,
            "intercept",
        )
        .await;
    persist_session_state_quiet(session);
}

async fn maybe_intercept_response(
    state: &Arc<AppState>,
    session: Arc<SessionContext>,
    record: &TransactionRecord,
    (status, reason): (StatusCode, Option<&ReasonPhrase>),
    headers: &HeaderMap,
    body: &Bytes,
) -> std::result::Result<ResponseInterceptResolution, futures_util::future::Aborted> {
    if !session.runtime.intercept_enabled().await {
        return Ok(ResponseInterceptResolution::PassThrough);
    }

    if special_host::is_special_host(&record.host) {
        return Ok(ResponseInterceptResolution::PassThrough);
    }
    if session.runtime.intercept_scope_only().await
        && !session.runtime.is_in_scope(&record.host).await
    {
        return Ok(ResponseInterceptResolution::PassThrough);
    }

    let editable_request = record.editable_request();
    if !session
        .intercept_rules
        .matches_any_response(&editable_request)
        .await
    {
        return Ok(ResponseInterceptResolution::PassThrough);
    }

    session
        .event_log
        .push_about(
            EventLevel::Info,
            "intercept",
            "Response queued",
            format!(
                "{} answered {}",
                request_for_the_log(&record.method, &record.host, &record.path),
                status.as_u16()
            ),
            ("history", record.id),
        )
        .await;

    let mut editable = editable_response_from_parts(status, headers, body);
    editable.reason = reason.map(|reason| String::from_utf8_lossy(reason.as_bytes()).into_owned());
    // Held from here until the operator decides, which can be longer than the
    // client waits.
    let mut kept = KeepsHeldAnswerRecord {
        state: state.clone(),
        session: session.clone(),
        record: Some(record.clone()),
        note: CLIENT_LEFT_HELD_ANSWER_NOTE,
    };
    let resolution = run_abortable_intercept_wait(
        session.id(),
        session
            .response_intercepts
            .enqueue(ResponseInterceptRecord {
                // The row it gets in History, so that one id finds it held
                // and let go.
                id: record.id,
                started_at: Utc::now(),
                scheme: record.scheme.clone(),
                host: record.host.clone(),
                method: record.method.clone(),
                path: record.path.clone(),
                status: status.as_u16(),
                response: editable.clone(),
            }),
    )
    .await;
    if resolution.is_ok() {
        // The wait came back, so its caller decides what is recorded.
        kept.record = None;
    } else {
        kept.note = HELD_ANSWER_SWITCHED_NOTE;
        // Only the cancelled consumer was closed. Keep other live queue entries
        // held even if activation subsequently fails or a different owner is busy.
        session.response_intercepts.discard_cancelled().await;
    }
    let held = session.response_intercepts.held().await;
    log_let_go(
        &session,
        &session.response_intercepts.let_go,
        held,
        "response",
    )
    .await;
    persist_session_state_quiet(&session);
    resolution
}

const CLIENT_LEFT_HELD_ANSWER_NOTE: &str =
    "The client's connection ended while Intercept held this response; it was not passed on.";

/// The record of an exchange whose answer Intercept holds, kept for the case
/// that the wait never comes back: the client gives up, and the request's
/// future is dropped with its connection. The request had gone out and the
/// server had answered, and with no row the operator could not find in
/// History what they had just seen held.
///
/// A wait that a forced switch cuts does come back, and nobody decided about
/// the answer: the exchange is stored here then too.
struct KeepsHeldAnswerRecord {
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    record: Option<TransactionRecord>,
    /// Says on the row what cut the wait short.
    note: &'static str,
}

impl Drop for KeepsHeldAnswerRecord {
    fn drop(&mut self) {
        let Some(mut record) = self.record.take() else {
            return;
        };
        // Nothing runs a task while the runtime goes down.
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        record.notes.push(self.note.to_string());
        let (state, session) = (self.state.clone(), self.session.clone());
        spawn_tracked_proxy_task(session.id(), PROXY_WORK_CAPTURE_TASK, async move {
            store_record_and_scan(&state, &session, record).await;
        });
    }
}

pub(crate) const BODY_RULES_DID_NOT_RUN_NOTE: &str =
    "The response was passed on as it arrived, so rules for the body did not run.";

const INTERCEPT_DID_NOT_HOLD_NOTE: &str =
    "The response was passed on as it arrived, so Intercept did not hold it.";

const HELD_REQUEST_CUT_NOTE: &str =
    "Not sent: the connection ended while Intercept held this request.";

const HELD_REQUEST_SWITCHED_NOTE: &str =
    "Not sent: the session stopped receiving while Intercept held this request.";

const HELD_ANSWER_SWITCHED_NOTE: &str =
    "The session stopped receiving while Intercept held this response; it was not passed on.";

const CLIENT_LEFT_IN_UPLOAD_NOTE: &str =
    "Not sent: the client's connection ended before its request was complete.";

const CLIENT_LEFT_BEFORE_ANSWER_NOTE: &str =
    "The client's connection ended before the server's answer was read; the request may have reached the server.";

const SEND_STOPPED_BEFORE_ANSWER_NOTE: &str =
    "The send was stopped before the server's answer was read; the request may have reached the server.";

/// What the row of a request is made of before its answer is there.
struct UnansweredRequest {
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    method: String,
    scheme: String,
    host: String,
    path: String,
    request: MessageRecord,
    /// What of the request passes as it comes: `request` was made before that.
    live: Option<(HeaderMap, Heard)>,
    notes: Vec<String>,
    original_request: Option<OriginalRequest>,
    request_version: Option<Version>,
    color: Option<String>,
}

impl UnansweredRequest {
    /// With the body as far as it has gone out.
    fn with_heard(mut self, max_preview: usize) -> Self {
        if let Some((headers, heard)) = &self.live {
            self.request = capture_heard(&self.request, headers, heard, max_preview);
            if let Some(original) = &mut self.original_request {
                has_body_of(&mut original.message, &self.request);
            }
        }
        self
    }
}

/// A request, kept from the moment it is sent until its answer is read. A row
/// is made of an exchange only when the answer is there. A client that gives
/// up first takes the request's future with its connection: the server had the
/// request, perhaps acted on it, and History had no row. Cancel in Replay and
/// a stopped attack drop what they had sent in the same way. A request that
/// Intercept holds is kept for as long as it waits there.
///
/// If the wait never comes back, this stores the request alone, with no
/// status and a note. A forced switch that cuts the tunnel a request came
/// through ends the wait the same way, and one that Intercept holds is stored
/// when the switch cuts that wait.
struct KeepsUnansweredRequest {
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    request: Option<UnansweredRequest>,
    /// Whether a client's connection carried it, or Sniper itself sends it.
    is_proxied: bool,
    /// Says on the row what cut the wait short.
    note: &'static str,
}

impl KeepsUnansweredRequest {
    /// Of a request that nothing was done to yet, as `client` sent it.
    async fn of(
        state: &Arc<AppState>,
        session: &Arc<SessionContext>,
        request: &EditableRequest,
        (started_at, started): (chrono::DateTime<Utc>, Instant),
        client: Option<&Parts>,
        note: &'static str,
    ) -> Self {
        let mut capture = MessageRecord::from_headers_and_body(
            &header_map_from_records(&request.headers),
            &request.body_bytes(),
            state.config.body_preview_bytes,
        );
        if let Some(client) = client {
            name_headers_as_the_client(&mut capture.headers, client).await;
        }
        Self {
            state: state.clone(),
            session: session.clone(),
            request: Some(UnansweredRequest {
                started_at,
                started,
                method: request.method.clone(),
                scheme: request.scheme.clone(),
                host: request.host.clone(),
                path: normalize_request_path(&request.path),
                request: capture,
                live: None,
                notes: Vec::new(),
                original_request: None,
                request_version: client.map(|client| client.version),
                color: None,
            }),
            is_proxied: true,
            note,
        }
    }

    /// The wait came back, with an answer or an error: the caller makes the
    /// row, of what this hands back.
    fn answered(mut self) -> UnansweredRequest {
        self.request.take().expect("kept until the wait comes back")
    }
}

impl Drop for KeepsUnansweredRequest {
    fn drop(&mut self) {
        let Some(request) = self.request.take() else {
            return;
        };
        let mut request = request.with_heard(self.state.config.body_preview_bytes);
        // Nothing runs a task while the runtime goes down.
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let is_proxied = self.is_proxied;
        request.notes.push(self.note.to_string());
        let record = with_auto_color(
            with_record_http_versions(
                TransactionRecord::http(
                    request.started_at,
                    request.method,
                    request.scheme,
                    request.host,
                    request.path,
                    None,
                    request.started.elapsed().as_millis() as u64,
                    request.request,
                    None,
                    request.notes,
                    request.original_request,
                    None,
                ),
                request.request_version,
                None,
            ),
            request.color,
        );
        let (state, session) = (self.state.clone(), self.session.clone());
        spawn_tracked_proxy_task(session.id(), PROXY_WORK_CAPTURE_TASK, async move {
            if is_proxied {
                store_record_and_scan(&state, &session, record).await;
            } else {
                store_record_and_scan_unconditionally(&state, &session, record).await;
            }
        });
    }
}

const CLIENT_LEFT_AT_ONCE_NOTE: &str = "Not sent: the client's connection ended first.";

#[derive(Default)]
struct IfCut {
    /// What its row says. `None` once a row or a `KeepsUnansweredRequest` has it.
    note: Option<&'static str>,
    /// `None` until the request has asked which session is active.
    session: Option<Arc<SessionContext>>,
    body: Bytes,
}

/// Does nothing for a request that no client sent, such as one of Replay.
fn if_cut(change: impl FnOnce(&mut IfCut)) {
    let _ = IF_CUT.try_with(|cut| change(&mut cut.lock().unwrap_or_else(|e| e.into_inner())));
}

/// A client's request, from the moment it is read until something else keeps
/// it. hyper drops a request's future with its client, and one that ends its
/// side right after the request is gone before that future ran at all: so this
/// is made where hyper hands the request over.
struct ReadRequest {
    state: Arc<AppState>,
    client: Parts,
    scheme: &'static str,
    /// Where the tunnel goes that it came through.
    tunnel: Option<String>,
    started: (chrono::DateTime<Utc>, Instant),
    cut: Arc<Mutex<IfCut>>,
}

impl ReadRequest {
    fn new(
        request: &Request<Incoming>,
        state: &Arc<AppState>,
        session: Option<&Arc<SessionContext>>,
        scheme: &'static str,
        tunnel: Option<String>,
    ) -> Self {
        let (mut client, ()) = Request::new(()).into_parts();
        client.method.clone_from(request.method());
        client.uri.clone_from(request.uri());
        client.version = request.version();
        client.headers.clone_from(request.headers());
        client.extensions.clone_from(request.extensions());
        let cut = IfCut {
            // Not for a CONNECT: what its tunnel carries is the request.
            note: (request.method() != Method::CONNECT).then_some(CLIENT_LEFT_AT_ONCE_NOTE),
            session: session.cloned(),
            body: Bytes::new(),
        };
        Self {
            state: state.clone(),
            client,
            scheme,
            tunnel,
            started: (Utc::now(), Instant::now()),
            cut: Arc::new(Mutex::new(cut)),
        }
    }

    /// Boxes `answer` before anything runs in it, for the stack of a thread.
    fn until_answered<F: Future>(self, answer: F) -> impl Future<Output = F::Output> {
        let answer = Box::pin(IF_CUT.scope(self.cut.clone(), answer));
        async move {
            let answer = answer.await;
            self.cut.lock().unwrap_or_else(|e| e.into_inner()).note = None;
            answer
        }
    }
}

impl Drop for ReadRequest {
    fn drop(&mut self) {
        let cut = std::mem::take(&mut *self.cut.lock().unwrap_or_else(|e| e.into_inner()));
        let (Some(note), Ok(runtime)) = (cut.note, tokio::runtime::Handle::try_current()) else {
            return;
        };
        let session = cut.session.map(|session| {
            let owner = remember_active_proxy_session_owner(session.id(), PROXY_WORK_CAPTURE_TASK);
            (session, owner)
        });
        let (state, started, scheme) = (self.state.clone(), self.started, self.scheme);
        let (none, ()) = Request::new(()).into_parts();
        let mut client = std::mem::replace(&mut self.client, none);
        let tunnel = self.tunnel.take();
        let work = async move {
            let (session, _owner) = match session {
                Some(session) => session,
                None => state.session_with_proxy_owner().await,
            };
            name_site_in_host(&mut client, tunnel.is_some());
            let asked = client.extensions.get::<AskedName>();
            let (uri, headers) = (&client.uri, &client.headers);
            let uri = resolve_absolute_uri(uri, headers, scheme, tunnel.as_deref(), asked)
                .unwrap_or_else(|_| uri.clone());
            let request = editable_request_from_parts(&client, &cut.body, &uri);
            // The row of a refusal is the one that says why (`ListedRefusals`).
            if is_refused(&state, &session, &request, &uri, asked).await {
                return;
            }
            // It makes the row as it goes.
            KeepsUnansweredRequest::of(&state, &session, &request, started, Some(&client), note)
                .await;
        };
        match CLIENT_CONNECTION.try_with(Arc::clone) {
            Ok(connection) => runtime.spawn(CLIENT_CONNECTION.scope(connection, work)),
            Err(_) => runtime.spawn(work),
        };
    }
}

/// Record proxied traffic, unless capture is paused.
///
/// Pausing stops the history filling up while the operator drives the target
/// through setup they do not want recorded. The request is still proxied — only
/// the record is dropped — so pausing never changes what the client sees.
async fn store_record_and_scan(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    record: TransactionRecord,
) {
    // This is its row, also when the client leaves while it is written.
    if_cut(|cut| cut.note = None);
    let (state, session) = (state.clone(), session.clone());
    in_a_task_of_its_own(session.id(), async move {
        if !session.runtime.http_capture_enabled().await {
            return;
        }
        // The auto scan hears of each host the proxy captures; replays and its own
        // requests take the unconditional path and never reach it.
        crate::templates::scan::observe(&state, &session, &record.scheme, &record.host).await;
        store_record_and_scan_unconditionally(&state, &session, record).await;
    })
    .await;
}

/// A client that leaves takes the task that answers it along, and a stopped
/// send ends where it is. The exchange was over by then, and is stored.
async fn in_a_task_of_its_own(session: Uuid, work: impl Future<Output = ()> + Send + 'static) {
    let (stored, is_stored) = tokio::sync::oneshot::channel::<()>();
    spawn_tracked_proxy_task(session, PROXY_WORK_CAPTURE_TASK, async move {
        let _stored = stored;
        work.await;
    });
    let _ = is_stored.await;
}

/// For a send that a person can stop. A template scan stores in its own worker
/// instead, because nothing may be written once its Stop has returned. The
/// record gets the number that its row has.
async fn store_sent_record(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    record: &mut TransactionRecord,
) {
    let (state, its_session, row) = (state.clone(), session.clone(), record.clone());
    in_a_task_of_its_own(session.id(), async move {
        store_record_and_scan_unconditionally(&state, &its_session, row).await;
    })
    .await;
    // Capture can have pushed the row out by now.
    if let Some(number) = crate::access::number_of(session, Some(record.id)).await {
        record.sequence = number;
    }
}

/// The same, for traffic the operator asked for by hand. A replay send is an
/// explicit action and its result is the answer to it, so pausing capture must
/// not swallow it.
pub(crate) async fn store_record_and_scan_unconditionally(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    record: TransactionRecord,
) {
    let id = record.id;
    let insert_outcome = insert_transaction_quiet(session, record, "captured transaction").await;
    if let Some(record) = session.store.shared(id).await {
        scan_record_for_session(state, session, record);
    }
    persist_transaction_insert_outcome(state, session, insert_outcome).await;
}

fn scan_record_for_session(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    record: Arc<TransactionRecord>,
) {
    let scanner = session.scanner.clone();
    let scan_generation = scanner.clear_generation();
    let scan_session = Arc::clone(session);
    let templates = Arc::clone(&state.templates);
    let vulndata = Arc::clone(&state.vulndata);
    spawn_tracked_proxy_task(session.id(), PROXY_WORK_CAPTURE_TASK, async move {
        let (include, exclude) = scan_session.runtime.scope_lists().await;
        if record.is_not_of_the_target(&include, &exclude) {
            return;
        }
        let config = scanner.get_config().await;
        let mut findings = crate::scanner::scan_for_session(scan_session.id(), &record, &config);
        if config.is_rule_enabled(crate::vulndata::findings::CATEGORY) {
            findings.extend(known_vulnerability_findings(&vulndata, &record).await);
        }
        if config.is_rule_enabled("jwt") {
            findings.extend(known_jwt_secret_findings(&scanner, &record).await);
        }
        if config.is_rule_enabled("auth") {
            let sent = crate::scanner::sent_links::finding(&record, &include, &exclude);
            findings.extend(sent);
        }
        if crate::scanner::asks_history(&record, &config) {
            let scope = (include, exclude);
            let more = findings_in_history(&scan_session, &record, config.clone(), scope).await;
            crate::scanner::add_from_history(&mut findings, more);
        }
        // What the checks found is looked up only for what they can have said.
        let may_be_told = |it: &crate::scanner::ScannerFinding| {
            crate::scanner::is_proved_by_inputs(it, &record)
                || it.title == crate::scanner::OPEN_REDIRECT
                || matches!(&*it.category, "cors" | "jwt")
        };
        if findings.iter().any(may_be_told) {
            let retested = crate::access::inputs::Retested::of(&scan_session).await;
            retested.leave_out(&record, &mut findings);
        }
        if config.enabled {
            findings.extend(passive_template_findings(&templates, &scan_session, record).await);
        }
        let mut accepted_findings = false;
        for finding in findings {
            accepted_findings |= scan_session
                .list_finding(finding, scan_generation)
                .await
                .is_some();
        }
        // Findings live in state.json, so persisting them no longer drags the
        // transactions along. Doing this as a full snapshot rewrote the whole
        // session document every PERSIST_DEBOUNCE while browsing — 11 rewrites
        // per 20 seconds on a real 1.35 GB session.
        if accepted_findings {
            persist_session_state_quiet(&scan_session);
        }
    });
}

/// The library versions a record names that the vulnerability data lists
/// advisories for. Like the passive templates, matching runs on the blocking
/// pool, and a record that finds no free permit skips it for Rescan.
async fn known_vulnerability_findings(
    vulndata: &crate::vulndata::VulnData,
    record: &Arc<TransactionRecord>,
) -> Vec<crate::scanner::ScannerFinding> {
    let Some(index) = vulndata.index() else {
        return Vec::new();
    };
    if !crate::vulndata::findings::may_name_a_library(record) {
        return Vec::new();
    }
    let Some(permit) = vulndata.try_permit() else {
        return Vec::new();
    };
    let record = Arc::clone(record);
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        crate::vulndata::findings::for_record(&index, &record)
    })
    .await
    .unwrap_or_default()
}

/// The tokens of a record that are signed with a secret anybody knows, by the
/// same rules: on the blocking pool, and only where a permit is free.
async fn known_jwt_secret_findings(
    scanner: &Arc<crate::scanner::ScannerStore>,
    record: &Arc<TransactionRecord>,
) -> Vec<crate::scanner::ScannerFinding> {
    if !crate::scanner::jwt_secrets::may_have_a_token(record) {
        return Vec::new();
    }
    let Some(permit) = crate::scanner::jwt_secrets::try_permit() else {
        return Vec::new();
    };
    let (scanner, record) = (Arc::clone(scanner), Arc::clone(record));
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        scanner.jwt_secrets.findings(&record)
    })
    .await
    .unwrap_or_default()
}

/// What the rows before a record tell of it, on the blocking pool too: they are
/// read from the disk.
async fn findings_in_history(
    session: &Arc<SessionContext>,
    record: &Arc<TransactionRecord>,
    config: crate::scanner::ScannerConfig,
    (include, exclude): (Vec<String>, Vec<String>),
) -> Vec<crate::scanner::ScannerFinding> {
    let permit = crate::scanner::returned_input::permit().await;
    let (session, record) = (Arc::clone(session), Arc::clone(record));
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let scope = (&include[..], &exclude[..]);
        crate::scanner::find_in_history(&session.store, &record, &config, scope, |finding| {
            session.scanner.is_listed(finding, &session.store)
        })
    })
    .await
    .unwrap_or_default()
}

/// The findings of the Nuclei templates the operator turned on, for a record
/// in scope. They run on the blocking pool; when a burst already fills it,
/// the record skips them rather than wait inside a proxy task, which would
/// hold the session busy. Rescan covers what was skipped.
async fn passive_template_findings(
    templates: &crate::templates::library::TemplateLibrary,
    session: &SessionContext,
    record: Arc<TransactionRecord>,
) -> Vec<crate::scanner::ScannerFinding> {
    let Some(set) = templates.passive_set() else {
        return Vec::new();
    };
    let (include, exclude) = session.runtime.scope_lists().await;
    if !crate::templates::passive_applies(&record, &include, &exclude) {
        return Vec::new();
    }
    let Some(permit) = templates.try_passive_permit() else {
        return Vec::new();
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        crate::templates::passive_findings(&set, &record)
    })
    .await
    .unwrap_or_default()
}

async fn insert_transaction_quiet(
    session: &Arc<SessionContext>,
    record: TransactionRecord,
    _context: &'static str,
) -> crate::store::TransactionInsertOutcome {
    session.store.insert(with_client_address(record)).await
}

async fn update_transaction_record_quiet(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    record_id: Uuid,
    context: &'static str,
    update: impl Fn(&mut TransactionRecord),
) -> bool {
    match session
        .store
        .update_record_durable(record_id, |record| update(record))
        .await
    {
        Ok(Some(_)) => {
            // `update_record_durable` already appended and fsynced this change to
            // the journal, so the snapshot rewrite is not what makes it durable —
            // it only compacts the journal. Doing it unconditionally here meant
            // every streamed response rewrote the whole session document.
            if journal_compaction_due(session) {
                persist_session_quiet(state, session).await;
            }
            true
        }
        Ok(None) => false,
        Err(error) => {
            warn!(
                ?error,
                context,
                "failed to append durable transaction update journal entry; falling back to immediate snapshot persistence"
            );
            if session
                .store
                .update_record(record_id, |record| update(record))
                .await
                .is_some()
            {
                persist_session_immediate_quiet(state, session).await;
                true
            } else {
                false
            }
        }
    }
}

async fn persist_transaction_insert_outcome(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    outcome: crate::store::TransactionInsertOutcome,
) {
    if outcome.immediate_snapshot_required() {
        persist_session_immediate_quiet(state, session).await;
    } else if journal_compaction_due(session) {
        persist_session_quiet(state, session).await;
    }
}

/// Lists what the proxy made of a client's request, unless capture is paused.
async fn insert_and_persist_quiet(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    record: TransactionRecord,
    context: &'static str,
) {
    if !session.runtime.http_capture_enabled().await {
        return;
    }
    if_cut(|cut| cut.note = None);
    let (state, session) = (state.clone(), session.clone());
    in_a_task_of_its_own(session.id(), async move {
        let insert_outcome = insert_transaction_quiet(&session, record, context).await;
        persist_transaction_insert_outcome(&state, &session, insert_outcome).await;
    })
    .await;
}

struct ExchangeMeta {
    /// The record's, so that an event that comes before it can name it.
    id: Uuid,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    method: String,
    scheme: String,
    host: String,
    path: String,
    request_capture: MessageRecord,
    original_request_capture: Option<OriginalRequest>,
    request_http_version: Option<Version>,
}

impl ExchangeMeta {
    fn from_request(
        request: &EditableRequest,
        path: String,
        started_at: chrono::DateTime<Utc>,
        started: Instant,
        request_capture: MessageRecord,
        original_request_capture: Option<OriginalRequest>,
        request_http_version: Option<Version>,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            started_at,
            started,
            method: request.method.clone(),
            scheme: request.scheme.clone(),
            host: request.host.clone(),
            path,
            request_capture,
            original_request_capture,
            request_http_version,
        }
    }

    fn into_record(
        self,
        status: StatusCode,
        response_capture: Option<MessageRecord>,
        notes: Vec<String>,
        original_response_capture: Option<MessageRecord>,
        response_http_version: Version,
        observed_socket_peer: Option<ObservedSocketPeer>,
    ) -> TransactionRecord {
        let mut record = with_record_http_versions(
            TransactionRecord::http(
                self.started_at,
                self.method,
                self.scheme,
                self.host,
                self.path,
                Some(status.as_u16()),
                self.started.elapsed().as_millis() as u64,
                self.request_capture,
                response_capture,
                notes,
                self.original_request_capture,
                original_response_capture,
            ),
            self.request_http_version,
            Some(response_http_version),
        )
        .with_observed_socket_peer(observed_socket_peer);
        record.id = self.id;
        record
    }

    fn into_synthetic_error(
        self,
        state: &Arc<AppState>,
        status: StatusCode,
        message: String,
        notes: Vec<String>,
        original_response_capture: Option<MessageRecord>,
        observed_socket_peer: Option<ObservedSocketPeer>,
    ) -> (Response<Body>, TransactionRecord, StatusCode, String) {
        let (response, response_capture) =
            synthetic_error_response_for_method(status, &message, state, &self.method);
        let record = self.into_record(
            status,
            Some(response_capture),
            notes,
            original_response_capture,
            Version::HTTP_11,
            observed_socket_peer,
        );
        (response, record, status, message)
    }

    #[allow(clippy::too_many_arguments)]
    async fn persist_error_quiet(
        self,
        state: &Arc<AppState>,
        session: &Arc<SessionContext>,
        status: StatusCode,
        message: String,
        notes: Vec<String>,
        original_response_capture: Option<MessageRecord>,
        color: Option<String>,
        context: &'static str,
    ) -> Response<Body> {
        let (response, record, _, _) = self.into_synthetic_error(
            state,
            status,
            message,
            notes,
            original_response_capture,
            None,
        );
        insert_and_persist_quiet(state, session, with_auto_color(record, color), context).await;
        response
    }

    fn into_error_exchange(
        self,
        state: &Arc<AppState>,
        status: StatusCode,
        message: String,
        notes: Vec<String>,
        observed_socket_peer: Option<ObservedSocketPeer>,
    ) -> ExecutedExchange {
        let (_, record, status, message) =
            self.into_synthetic_error(state, status, message, notes, None, observed_socket_peer);
        ExecutedExchange {
            record,
            response: Err(UpstreamError { status, message }),
        }
    }
}

/// How much journal (transactions, their checkpoint and WebSocket frames) may
/// pile up before a full session snapshot is rewritten to compact it.
///
/// 64 MiB replays in roughly 80 ms at the measured 0.8 GB/s JSON parse rate, and
/// is about 5,000 records at the average record size of a real session. Raising it
/// makes the expensive snapshot rewrites rarer, at the cost of a slower load and a
/// longer window of non-journaled state (event log entries) to lose in a crash.
pub(crate) const JOURNAL_COMPACT_BYTES: u64 = 64 * 1024 * 1024;

/// Persists only the small components, to state.json. For changes that are not a
/// captured transaction — an intercept enqueue, a websocket open, a scanner
/// finding — rewriting the transactions along with them is wasted work.
fn persist_session_state_quiet(session: &Arc<SessionContext>) {
    session.schedule_state_persist();
}

/// The journals are only emptied by a full snapshot rewrite, so that rewrite has
/// to be driven by how much they have accumulated. Every other trigger made it
/// fire on essentially every request, or every WebSocket frame. A rewrite under
/// way has yet to empty them, and asking then got a second one right behind it.
fn journal_compaction_due(session: &SessionContext) -> bool {
    !session.full_save_under_way() && session.journal_replay_bytes() >= JOURNAL_COMPACT_BYTES
}

/// How long Intercept and a script wait for the end of a body that does not say
/// how long it is. One that goes on for longer may have no end.
#[cfg(not(test))]
const HOLD_READ_WAIT: Duration = Duration::from_secs(10);
#[cfg(test)]
const HOLD_READ_WAIT: Duration = Duration::from_millis(500);

/// Whether this response is kept back until its body is there, for Intercept
/// (`holds`) or for a rule that replaces in it (`for_rules`). An event stream has no end to
/// wait for, and a body over the limit cannot be kept: those pass as they
/// arrive, and the row says that they were left alone. So does a body that
/// only its bytes show to be one of these (`read_ahead`). A gRPC answer may
/// have no end either: a rule leaves it alone, and Intercept waits a while.
fn waits_for_the_whole_body(response: &reqwest::Response, holds: bool, for_rules: bool) -> bool {
    let headers = response.headers();
    (holds || for_rules && !is_grpc(headers))
        && !is_event_stream(headers)
        && response
            .content_length()
            .is_none_or(|length| length <= MAX_PROXY_BUFFERED_RESPONSE_BODY_BYTES as u64)
}

pub(crate) fn is_event_stream(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("text/event-stream"))
}

/// hyper tells of a stream that its server gave up with CANCEL or NO_ERROR as
/// of one that ended. A gRPC answer says itself whether it is whole.
fn lacks_its_status(response: &reqwest::Response) -> bool {
    response.version() == Version::HTTP_2
        && response.status() == StatusCode::OK
        && is_grpc(response.headers())
        && !response.headers().contains_key("grpc-status")
}

const NO_STATUS: &str = "the server ended the call without its status";

/// Whether a body that is over without its end was cancelled. A gRPC error of
/// headers alone is whole without one, and a server that has answered can stop
/// a request that has not all left in the same way.
///
/// shortcut: beside such a request only the length tells that bytes are missing;
/// have hyper keep the reason of a reset if one without a length is met.
fn can_be_cancelled(version: Version, headers: &HeaderMap, has_left: bool) -> bool {
    version == Version::HTTP_2 && !headers.contains_key("grpc-status") && has_left
}

/// Whether nothing of a request waits in h2, which forgets the end of an answer
/// when a reset comes behind it and something does. It sends 16 KB at a time.
fn has_left(size: usize, live: Option<&Heard>) -> bool {
    let left = |size| size <= 16 * 1024;
    live.map_or(left(size), |heard| {
        let heard = heard.lock().unwrap_or_else(|it| it.into_inner());
        heard.whole && left(heard.size)
    })
}

/// Why a body that ended is not whole. HTTP/2 alone comes to this, for the same
/// reason: HTTP/1.1 fails by itself.
fn ended_early(length: Option<u64>, came: usize, is_cancelled: bool) -> Option<String> {
    match length {
        Some(length) if (came as u64) < length && (came > 0 || is_cancelled) => Some(format!(
            "the server ended it after {came} of {length} bytes"
        )),
        None if is_cancelled => Some(format!("the server cancelled it after {came} bytes")),
        _ => None,
    }
}

fn is_grpc(headers: &HeaderMap) -> bool {
    let kind = headers.get(CONTENT_TYPE).map(HeaderValue::as_bytes);
    kind.is_some_and(match_replace::is_grpc)
}

async fn should_buffer_for_response_intercept(
    session: &SessionContext,
    request: &EditableRequest,
) -> bool {
    if !session.runtime.intercept_enabled().await {
        return false;
    }
    if session.runtime.intercept_scope_only().await
        && !session.runtime.is_in_scope(&request.host).await
    {
        return false;
    }
    session.intercept_rules.matches_any_response(request).await
}

async fn execute_streaming_http_exchange(
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    client: &ProxyClient,
    request: EditableRequest,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    mut notes: Vec<String>,
    _secure_special_host: bool,
    original_request_capture: Option<OriginalRequest>,
    request_http_version: Option<Version>,
    requested_http_version: Option<Version>,
    outbound_uri_authority: Option<&str>,
    peer_capture: SocketPeerCapture,
    request_color: Option<String>,
    response_rules: Vec<MatchReplaceRule>,
    raw_request_headers: Option<HeaderMap>,
    came_with: Option<http::Extensions>,
    live: Option<LiveBody>,
    as_written: Option<AsWritten>,
) -> Response<Body> {
    let changed = raw_request_headers.is_none();
    let request_headers =
        raw_request_headers.unwrap_or_else(|| header_map_from_records(&request.headers));
    let request_headers = with_the_clients_host(request_headers, &request, as_written.as_ref());
    let request_body = request.body_bytes();
    let mut request_capture = MessageRecord::from_headers_and_body(
        &request_headers,
        request_body.as_ref(),
        state.config.body_preview_bytes,
    );
    let mut path = normalize_request_path(&request.path);
    let over_h2 = request_http_version == Some(Version::HTTP_2);
    let mut over_http2 = Vec::new();
    if as_written.is_some() {
        over_http2 = std::mem::replace(&mut request_capture.headers, request.headers.clone());
        path.clone_from(&request.path);
    } else if changed && !over_h2 {
        let names = request.headers.iter().map(|header| &*header.name);
        name_headers(&mut request_capture.headers, names);
    } else if let Some(came_with) = came_with.as_ref().filter(|_| !over_h2) {
        name_headers_as_written(&mut request_capture.headers, &request_headers, came_with).await;
    }
    let method = match Method::from_bytes(request.method.as_bytes()) {
        Ok(method) => method,
        Err(error) => {
            let message = format!("Invalid HTTP method: {error}");
            notes.push(message.clone());
            let (response, response_capture) =
                synthetic_error_response(StatusCode::BAD_REQUEST, &message, &state);
            let record = with_record_http_versions(
                TransactionRecord::http(
                    started_at,
                    request.method,
                    request.scheme,
                    request.host,
                    path,
                    Some(StatusCode::BAD_REQUEST.as_u16()),
                    started.elapsed().as_millis() as u64,
                    request_capture,
                    Some(response_capture),
                    notes,
                    original_request_capture,
                    None,
                ),
                request_http_version,
                Some(Version::HTTP_11),
            );
            store_record_and_scan(
                &state,
                &session,
                with_auto_color(record, request_color.clone()),
            )
            .await;
            return response;
        }
    };

    let absolute_uri = match url_to_send_to(&request, outbound_uri_authority, as_written.is_some())
    {
        Ok(uri) => uri,
        Err(error) => {
            let message = error.to_string();
            notes.push(message.clone());
            let (response, response_capture) = synthetic_error_response_for_method(
                StatusCode::BAD_REQUEST,
                &message,
                &state,
                method.as_str(),
            );
            let record = with_record_http_versions(
                TransactionRecord::http(
                    started_at,
                    method.to_string(),
                    request.scheme,
                    request.host,
                    path,
                    Some(StatusCode::BAD_REQUEST.as_u16()),
                    started.elapsed().as_millis() as u64,
                    request_capture,
                    Some(response_capture),
                    notes,
                    original_request_capture,
                    None,
                ),
                request_http_version,
                Some(Version::HTTP_11),
            );
            store_record_and_scan(
                &state,
                &session,
                with_auto_color(record, request_color.clone()),
            )
            .await;
            return response;
        }
    };

    // The streamed path carries proxied requests only, and chunks that pass as
    // they come stay chunks.
    if live.is_none() && as_written.is_none() {
        note_transfer_encoding_as_sent(&mut notes, &request_headers, true, false, true);
    }
    let host = replay_host_override(&request_headers, outbound_uri_authority, &request.host);
    let authority = match host_as_authority(client, host.as_ref()) {
        None if over_h2 => {
            authority_with_its_port(&session, &request, &request_headers, &absolute_uri).await
        }
        named => named,
    };
    let host_override =
        replay_host_override(&request_headers, outbound_uri_authority, &request.host)
            .filter(|host| authority.is_none() && !(over_h2 && names_host_of(host, &absolute_uri)));
    let mut outbound_headers =
        outbound_request_headers(&request_headers, &request_body, host_override, false);
    // A Host of its own goes out as it is.
    let sent_as = request_headers
        .get(HOST)
        .filter(|_| over_h2 && authority.is_none() && !outbound_headers.contains_key(HOST))
        .and_then(|host| authority_note(host, &absolute_uri));
    let mut left_out = Vec::new();
    if as_written.is_some() {
        note_left_out_over_http2(&mut left_out, &request_headers, &outbound_headers);
    } else {
        note_kept_from_the_server(&mut notes, &request_headers, &outbound_headers);
    }
    // hyper sends a GET without a body whose size it does not know, unless told.
    // It needs no word for a POST, as each gRPC call is, and HTTP/2 has none.
    let sizeless = |live: &LiveBody| hyper::body::Body::size_hint(&live.body).exact().is_none();
    if live.as_ref().is_some_and(sizeless) && !(over_h2 && method == Method::POST) {
        outbound_headers.insert(TRANSFER_ENCODING, HeaderValue::from_static("chunked"));
    }

    let build_outbound = |client: &ProxyClient| {
        let mut request_builder = client
            .request(method.clone(), absolute_uri.to_string())
            .raw_path_and_query(
                absolute_uri
                    .path_and_query()
                    .cloned()
                    .unwrap_or_else(|| http::uri::PathAndQuery::from_static("/")),
            )
            .headers(outbound_headers.clone())
            .body(request_body.clone());
        if let Some(authority) = authority.clone() {
            request_builder = request_builder.raw_authority(authority);
        }
        if let Some(version) = requested_http_version {
            request_builder = request_builder.version(version);
        }
        if let Some(came_with) = came_with.clone() {
            request_builder = request_builder.header_case_of(came_with);
        }
        request_builder
    };

    // Same legacy-TLS retry as the buffered path: whether a response streams is
    // decided before the connection is made, so a host that only speaks legacy
    // TLS can arrive on either path.
    // Sample the pinned session once immediately before the first exchange.
    let mut peer_capture = peer_capture.freeze(&session).await;
    // The row's parts wait in the guard and come back with the answer: this
    // path carries every proxied request, and a copy for each would be waste.
    let heard = live.as_ref().map(|live| live.heard.clone());
    let unanswered = KeepsUnansweredRequest {
        state: state.clone(),
        session: session.clone(),
        request: Some(UnansweredRequest {
            started_at,
            started,
            method: method.to_string(),
            scheme: request.scheme.clone(),
            host: request.host.clone(),
            path: path.clone(),
            request: request_capture,
            live: heard.clone().map(|heard| (request_headers, heard)),
            notes,
            original_request: original_request_capture,
            request_version: request_http_version,
            color: request_color.clone(),
        }),
        is_proxied: true,
        note: CLIENT_LEFT_BEFORE_ANSWER_NOTE,
    };
    if_cut(|cut| cut.note = None);
    let mut first = build_outbound(client);
    if let Some(live) = live {
        first = first.body(live.body);
    }
    let mut send_result = first.send().await;
    // The client left in the middle of its upload: no failure of the site. The
    // guard makes the row.
    let broke_off = |heard: &Heard| {
        let heard = heard.lock().unwrap_or_else(|error| error.into_inner());
        heard.broke_off
    };
    if send_result.is_err() && heard.as_ref().is_some_and(broke_off) {
        return Response::new(Body::empty());
    }
    // A body that passed as it came cannot be sent again.
    let sent_again = heard.is_none()
        && as_written.is_none()
        && send_result
            .as_ref()
            .is_err_and(|error| met_a_closing_connection(error, &method, &request_body));
    if sent_again {
        send_result = build_outbound(client).send().await;
    }
    let mut over_legacy_tls = false;
    let mut first_hint = "";
    if let Err(error) = &send_result {
        if heard.is_none() && should_retry_over_legacy_tls(error, absolute_uri.scheme_str()) {
            let upstream_insecure = session.runtime.upstream_insecure().await;
            let upstream_proxy = session.runtime.upstream_proxy().await;
            // The server of the first try, which the URL can have another name for.
            let dialed = client.dials(&absolute_uri);
            if let Some(legacy_client) = build_legacy_tls_client(
                upstream_insecure,
                &upstream_proxy,
                None,
                as_written.as_ref(),
                client.connects_to_one().then_some(&absolute_uri),
                dialed.as_ref(),
            ) {
                peer_capture.use_attempt(match dialed.as_ref().and_then(Uri::host) {
                    Some(server) => upstream_proxy.route_snapshot_to(server),
                    None => upstream_proxy.route_snapshot(),
                });
                let retried = build_outbound(&legacy_client).send().await;
                over_legacy_tls = retried.is_ok();
                first_hint = tls_hint(error);
                send_result = retried;
            }
        }
    }
    keep_how_it_began(&mut send_result, as_written.as_ref());
    let holds = should_buffer_for_response_intercept(&session, &request).await;
    // A rule that replaces in a body has always waited for its end.
    let for_replacing = match_replace::replaces_in_response_body(&response_rules);
    let scripts = match_replace::scripts_for_responses(&response_rules).await;
    let for_rules = for_replacing || !scripts.is_empty();
    // Before the guard gives the row's parts back: a client can leave while
    // the body is read, too.
    let read = match &mut send_result {
        Ok(response) if waits_for_the_whole_body(response, holds, for_rules) => {
            let has_no_length = response.content_length().is_none();
            let wait = ((holds || !for_replacing) && has_no_length).then_some(HOLD_READ_WAIT);
            let limit = MAX_PROXY_BUFFERED_RESPONSE_BODY_BYTES;
            let has_left = || has_left(request_body.len(), heard.as_ref());
            Some(read_ahead(response, limit, wait, has_left).await)
        }
        _ => None,
    };
    let was_too_slow = (read.as_ref()).is_some_and(|(body, ended)| {
        matches!(ended, Ok(None)) && body.len() <= MAX_PROXY_BUFFERED_RESPONSE_BODY_BYTES
    });
    let (whole, ahead) = match read {
        Some((body, Ok(None))) => (None, body),
        Some((body, ended)) => {
            let ended = ended.map(|trailers| trailers.unwrap_or_default());
            (Some((body, ended)), Bytes::new())
        }
        None => (None, Bytes::new()),
    };
    let UnansweredRequest {
        request: mut request_capture,
        mut notes,
        original_request: original_request_capture,
        live: live_request,
        ..
    } = unanswered
        .answered()
        .with_heard(state.config.body_preview_bytes);
    notes.extend(led_note(client, &absolute_uri, &request.host, &send_result));
    let came = what_came(&send_result, as_written.as_ref());
    let answered_over_h2 = |response: &reqwest::Response| response.version() == Version::HTTP_2;
    if send_result.as_ref().is_ok_and(answered_over_h2) {
        if as_written.is_some() {
            // The server chose HTTP/2, which has names in lower case only.
            request_capture.headers = over_http2;
            notes.extend(left_out);
        }
        notes.extend(sent_as);
    }
    if sent_again {
        notes.push(SENT_AGAIN_NOTE.to_string());
    }
    if over_legacy_tls {
        notes.push(
            "Upstream negotiated only legacy TLS; connected through the platform TLS stack."
                .to_string(),
        );
    }

    if whole.is_some() {
        let mut exchange = finish_buffered_http_exchange(
            state.clone(),
            session.clone(),
            request,
            method.clone(),
            path,
            started_at,
            started,
            notes,
            request_capture,
            original_request_capture,
            request_http_version,
            absolute_uri,
            send_result,
            first_hint,
            None,
            whole,
            peer_capture,
            response_rules,
        )
        .await;
        exchange.record.color_tag = exchange.record.color_tag.or(request_color);
        return pass_on_whole_answer(&state, session, exchange, method.as_str()).await;
    }

    // Known ahead for the event of a failure, which comes before its row.
    let record_id = Uuid::new_v4();
    match send_result {
        Ok(response) => {
            let observed_socket_peer = peer_capture.observe_response(&response);
            let status = response.status();
            let reason = response.extensions().get::<ReasonPhrase>().cloned();
            let response_version = response.version();
            let response_headers = response.headers().clone();
            notes.extend(interim_notes(&response, &request_capture));
            remember_connection_sign_in(session.id(), &request.host, &response_headers);
            let method_text = method.to_string();
            if let Err(error) = validate_supported_transfer_encoding(&response_headers) {
                let message = format!("Unsupported upstream response transfer encoding: {error}");
                notes.push(message.clone());
                session
                    .event_log
                    .push_about(
                        EventLevel::Warn,
                        "proxy",
                        "Unsupported upstream response transfer encoding",
                        message.clone(),
                        ("history", record_id),
                    )
                    .await;
                let came = what_was_refused(response, ahead).await;
                let (response, response_capture) = synthetic_error_response_for_method(
                    StatusCode::BAD_GATEWAY,
                    &message,
                    &state,
                    method.as_str(),
                );
                let mut record = with_record_http_versions(
                    TransactionRecord::http(
                        started_at,
                        method.to_string(),
                        request.scheme,
                        request.host,
                        path,
                        Some(StatusCode::BAD_GATEWAY.as_u16()),
                        started.elapsed().as_millis() as u64,
                        request_capture,
                        Some(response_capture),
                        notes,
                        original_request_capture,
                        None,
                    ),
                    request_http_version,
                    Some(Version::HTTP_11),
                )
                .with_observed_socket_peer(observed_socket_peer);
                record.id = record_id;
                add_what_came(&mut record, came);
                store_record_and_scan(
                    &state,
                    &session,
                    with_auto_color(record, request_color.clone()),
                )
                .await;
                return response;
            }
            let applied = match_replace::apply_response_header_rules(
                response_headers.clone(),
                &response_rules,
            );
            if applied.traffic_changed {
                session
                    .event_log
                    .push_about(
                        EventLevel::Info,
                        "match_replace",
                        "Rules applied",
                        applied.notes.join(" | "),
                        "replace",
                    )
                    .await;
            }
            notes.extend(applied.notes);
            let waited = was_too_slow.then_some(HOLD_READ_WAIT);
            let left_out = |name| match_replace::script_left_out_note(name, waited);
            notes.extend(scripts.into_iter().map(left_out));
            if !response_must_not_include_body(status, &method_text) {
                if match_replace::replaces_in_response_body(&response_rules) {
                    notes.push(BODY_RULES_DID_NOT_RUN_NOTE.to_string());
                }
                if holds {
                    notes.push(INTERCEPT_DID_NOT_HOLD_NOTE.to_string());
                }
            }
            let original_response_headers = applied.traffic_changed.then_some(response_headers);
            let response_headers = applied.headers;
            let persist_generation = remember_persist_context(&session);
            let context = StreamedRecordContext {
                request_color,
                response_rules,
                original_response_headers,
                state: state.clone(),
                session: session.clone(),
                _session_owner: remember_active_proxy_session_owner(
                    session.id(),
                    PROXY_WORK_STREAMED_RESPONSE,
                ),
                persist_generation,
                record_id: None,
                _record_protection: None,
                started_at,
                started,
                method: method_text.clone(),
                scheme: request.scheme,
                host: request.host,
                path,
                status,
                request_capture,
                live_request,
                response_headers: response_headers.clone(),
                response_trailers: HeaderMap::new(),
                notes,
                original_request_capture,
                request_version: request_http_version,
                response_version,
                observed_socket_peer,
                client_address: current_client_address(),
                max_preview: state.config.body_preview_bytes,
            };

            if response_must_not_include_body(status, &method_text) {
                context.store(&[], 0).await;
                return with_reason(
                    rebuild_streaming_response(
                        response_headers,
                        status,
                        Body::empty(),
                        None,
                        &method_text,
                    ),
                    reason,
                );
            }

            let length = response.content_length();
            let body = stream_upstream_response_body(response, ahead, context).await;
            with_reason(
                rebuild_streaming_response(response_headers, status, body, length, &method_text),
                reason,
            )
        }
        Err(error) => {
            let reset = error.reset_by_server().filter(|_| over_h2);
            let message = log_unanswered(
                &session,
                error,
                first_hint,
                &request.host,
                &absolute_uri,
                &path,
                record_id,
            )
            .await;
            notes.push(message.clone());
            if reset.is_some() {
                notes.push("The client got the server's reset, not this 502.".to_string());
            }
            let (mut response, response_capture) = synthetic_error_response_for_method(
                StatusCode::BAD_GATEWAY,
                &message,
                &state,
                method.as_str(),
            );
            let mut record = with_record_http_versions(
                TransactionRecord::http(
                    started_at,
                    method.to_string(),
                    request.scheme,
                    request.host,
                    path,
                    Some(StatusCode::BAD_GATEWAY.as_u16()),
                    started.elapsed().as_millis() as u64,
                    request_capture,
                    Some(response_capture),
                    notes,
                    original_request_capture,
                    None,
                ),
                request_http_version,
                Some(Version::HTTP_11),
            );
            record.id = record_id;
            add_what_came(&mut record, came);
            store_record_and_scan(
                &state,
                &session,
                with_auto_color(record, request_color.clone()),
            )
            .await;
            if let Some(reset) = reset {
                response
                    .extensions_mut()
                    .insert(ResetByServer(reset.into()));
            }
            response
        }
    }
}

/// How many frames of a body are held for a client that has yet to take them.
const BODY_FRAMES_AHEAD: usize = 8;

/// A longer body is not looked for before its row is made.
const SHORT_ANSWER_BYTES: u64 = 64 * 1024;

/// How long the next frame of a short body may take. The head waits for it.
const SHORT_ANSWER_WAIT: Duration = Duration::from_millis(1);

/// Comes back once the response has its row. The row is made in the task that
/// reads the body, which goes on when the client leaves meanwhile. `ahead` is
/// what `read_ahead` took of the body.
async fn stream_upstream_response_body(
    response: reqwest::Response,
    ahead: Bytes,
    context: StreamedRecordContext,
) -> Body {
    let close_delimited = response_body_is_close_delimited(response.version(), response.headers());
    let length = response.content_length();
    let mut ahead = (!ahead.is_empty()).then(|| Ok(Frame::data(ahead)));
    // A gRPC error without a message is headers alone, and is none to its
    // client if they do not end the stream. A server that resets the stream
    // behind them hides their end, so the next frame is asked for too.
    let has_status = response.headers().contains_key("grpc-status");
    let lacks_its_status = lacks_its_status(&response);
    let version = response.version();
    let may_be_here = length.is_none_or(|length| length <= SHORT_ANSWER_BYTES)
        && !is_event_stream(response.headers());
    let mut rest = reqwest::Body::from(response);
    let mut ended = ahead.is_none() && rest.is_end_stream();
    if has_status && ahead.is_none() && !ended {
        match rest.frame().now_or_never() {
            Some(None) => ended = true,
            Some(frame) => ahead = frame,
            None => {}
        }
    }
    if ended {
        context.store(&[], 0).await;
        return Body::empty();
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel::<
        std::result::Result<Frame<Bytes>, std::io::Error>,
    >(BODY_FRAMES_AHEAD);
    let pump_id = Uuid::new_v4();
    let session_id = context.session.id();
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel();
    remember_streamed_response_pump(pump_id, session_id, shutdown_tx);
    let (listed, has_row) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let mut upstream = futures_util::stream::iter(ahead)
            .chain(BodyStream::new(&mut rest))
            .fuse();
        // A short answer is here with its head, and gets one row. One for the
        // head and an update for the body wrote and read each of them twice.
        let mut here = Vec::new();
        let mut whole = false;
        while may_be_here && here.len() < BODY_FRAMES_AHEAD {
            match tokio::time::timeout(SHORT_ANSWER_WAIT, upstream.next()).await {
                Ok(Some(frame)) => here.push(frame),
                Ok(None) => {
                    whole = true;
                    break;
                }
                Err(_) => break,
            }
        }
        let mut upstream = futures_util::stream::iter(here).chain(upstream);
        let told = length.map_or(0, |length| length.min(context.max_preview as u64)) as usize;
        let heard = Arc::new(Mutex::new(HeardBody {
            first: Arc::new(Vec::with_capacity(told.min(64 * 1024))),
            ..Default::default()
        }));
        let mut body_size = 0usize;
        let mut complete = false;
        let mut context = context;
        if !whole {
            context.insert_provisional_record().await;
            context.show_so_far(&heard);
            drop(listed);
        }
        let mut notes = std::mem::take(&mut context.notes);

        loop {
            tokio::select! {
                // The client's side lets go of the body once it has the length
                // it was told, which can be before the end is read here.
                _ = tx.closed() => {
                    if length == Some(body_size as u64) {
                        complete = true;
                        break;
                    }
                    notes.push(
                        "Client disconnected before streamed response completed.".to_string(),
                    );
                    break;
                }
                _ = &mut shutdown_rx => {
                    notes.push(
                        "Shutdown finalized streamed response capture before upstream EOF.".to_string(),
                    );
                    // Signal an error downstream so hyper aborts the response
                    // instead of writing a clean 0\r\n\r\n chunked terminator
                    // over truncated bytes.
                    let _ = tx
                        .send(Err(std::io::Error::new(
                            std::io::ErrorKind::ConnectionAborted,
                            "proxy shutdown aborted streamed response",
                        )))
                        .await;
                    break;
                }
                frame = upstream.next() => {
                    match frame {
                        Some(Ok(frame)) => {
                            if let Some(bytes) = frame.data_ref() {
                                // The one that ends an HTTP/2 answer would go on without
                                // its end, and Node drops a connection after 1,000 such.
                                if bytes.is_empty() {
                                    continue;
                                }
                                body_size = body_size.saturating_add(bytes.len());
                                let mut heard =
                                    heard.lock().unwrap_or_else(|error| error.into_inner());
                                heard.size = body_size;
                                let preview = Arc::make_mut(&mut heard.first);
                                // By doubling, a body asks for four times its bytes;
                                // at once, a server gets the memory for a length alone.
                                let needed = preview.len() + bytes.len();
                                if needed > preview.capacity() && needed <= told {
                                    let room = (8 * preview.capacity()).clamp(needed, told);
                                    preview.reserve_exact(room - preview.len());
                                }
                                append_body_preview(preview, bytes, context.max_preview);
                            } else if let Some(trailers) = frame.trailers_ref() {
                                context.response_trailers.extend(trailers.clone());
                            }
                            // A server that ends a call early resets the stream
                            // behind the trailers: no failure of the answer.
                            let whole = frame.is_trailers()
                                && (!lacks_its_status
                                    || context.response_trailers.contains_key("grpc-status"));
                            if tx.send(Ok(frame)).await.is_err() {
                                notes.push(
                                    "Client disconnected before streamed response completed.".to_string(),
                                );
                                break;
                            }
                            if whole {
                                complete = true;
                                break;
                            }
                        }
                        Some(Err(error)) if close_delimited && is_unexpected_eof(&error) => {
                            complete = true;
                            notes.push(
                                "Upstream closed the connection without a TLS close_notify; the close-delimited response body was accepted as complete.".to_string(),
                            );
                            break;
                        }
                        Some(Err(error)) => {
                            let message = format!("{CUT_OFF_NOTE} {}", error_chain(&error));
                            notes.push(message);
                            // hyper finds the server's reason in it.
                            let _ = tx.send(Err(std::io::Error::other(error))).await;
                            break;
                        }
                        None => {
                            let no_status = lacks_its_status
                                && !context.response_trailers.contains_key("grpc-status");
                            let why = no_status.then(|| NO_STATUS.to_string());
                            drop(upstream);
                            let live = context.live_request.as_ref().map(|(_, heard)| heard);
                            let size = context.request_capture.body_size;
                            let has_left = length.is_some() || has_left(size, live);
                            let is_cancelled = !rest.is_end_stream()
                                && can_be_cancelled(version, &context.response_headers, has_left);
                            let early = || ended_early(length, body_size, is_cancelled);
                            let Some(why) = why.or_else(early) else {
                                complete = true;
                                break;
                            };
                            let message = format!("{CUT_OFF_NOTE} {why}");
                            notes.push(message.clone());
                            let _ = tx.send(Err(std::io::Error::other(message))).await;
                            break;
                        }
                    }
                }
            }
        }

        // Left where it is: who opens the row before it is filled in needs it.
        let preview = (heard.lock().unwrap_or_else(|error| error.into_inner()))
            .first
            .clone();
        context
            .store_with_notes(&preview, body_size, notes, complete)
            .await;
        forget_streamed_response_pump(pump_id);
    });
    let _ = has_row.await;

    Body::new(StreamBody::new(async_stream::stream! {
        while let Some(frame) = rx.recv().await {
            if frame.is_err() {
                tokio::time::sleep(CUT_OFF_GRACE).await;
            }
            yield frame;
        }
    }))
}

/// How long a client has to take what came of a body before its connection
/// ends. hyper throws away what it has not written yet when a body fails, so
/// a short answer that broke off arrived as nothing at all.
///
/// shortcut: a client slower than this still loses up to the 400 KB that hyper
/// holds; have its socket say what it wrote if one is met.
const CUT_OFF_GRACE: Duration = Duration::from_millis(500);

/// What came of a body that was read before it is passed on.
fn cut_off_body(part: Bytes) -> Body {
    Body::from_stream(async_stream::stream! {
        yield Ok(part);
        tokio::time::sleep(CUT_OFF_GRACE).await;
        yield Err(std::io::Error::other("the upstream response was cut off"));
    })
}

/// An HTTP/1.x response with neither Content-Length nor Transfer-Encoding is
/// delimited by the connection closing (RFC 9112 §6.3), so EOF *is* the end of
/// the body. HTTP/2 and HTTP/3 always frame the end explicitly, so an early EOF
/// there is real truncation.
fn response_body_is_close_delimited(version: Version, headers: &HeaderMap) -> bool {
    matches!(
        version,
        Version::HTTP_09 | Version::HTTP_10 | Version::HTTP_11
    ) && !headers.contains_key(CONTENT_LENGTH)
        && !headers.contains_key(TRANSFER_ENCODING)
}

/// rustls surfaces a peer that drops TCP without a TLS close_notify as
/// `UnexpectedEof`. curl, browsers and other proxies tolerate that on a
/// close-delimited body; forwarding it as a stream error instead aborts the
/// client-facing chunked response and makes Chrome discard a body we received
/// in full (`ERR_INCOMPLETE_CHUNKED_ENCODING`).
fn is_unexpected_eof(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut source = Some(error);
    while let Some(current) = source {
        if current
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::UnexpectedEof)
        {
            return true;
        }
        source = current.source();
    }
    false
}

fn append_body_preview(preview: &mut Vec<u8>, chunk: &[u8], max_preview: usize) {
    let remaining = max_preview.saturating_sub(preview.len());
    if remaining == 0 {
        return;
    }
    preview.extend_from_slice(&chunk[..remaining.min(chunk.len())]);
}

/// What came of a body, up to `limit`, and the headers after it, or why the
/// rest did not come. A server that breaks off in the middle of an answer is
/// often what a tester looks for.
async fn read_response_body_limited(
    mut response: reqwest::Response,
    limit: usize,
    has_left: bool,
) -> (Bytes, Result<HeaderMap>) {
    let wait = SCAN_WAIT.try_with(Arc::clone).ok();
    let left = wait.as_ref().map(|wait| {
        wait.head_came.store(true, Ordering::Relaxed);
        wait.until
            .saturating_duration_since(tokio::time::Instant::now())
    });
    let (mut body, ended) = read_ahead(&mut response, limit, left, || has_left).await;
    let ended = match (ended, wait) {
        (Ok(Some(trailers)), _) => Ok(trailers),
        (Err(error), _) => Err(error),
        (Ok(None), Some(wait)) if body.len() <= limit => {
            Err(anyhow!("timed out after {:?}", wait.limit))
        }
        (Ok(None), _) => {
            body.truncate(limit);
            Err(anyhow!("upstream response body exceeds {limit} bytes"))
        }
    };
    (body, ended)
}

/// What a body holds, and the headers after it if that is all of it. It is not
/// when the body goes over the limit or has not ended after `wait`; `response`
/// then has the rest. A body that broke off has an error there, and what came
/// of it.
async fn read_ahead(
    response: &mut reqwest::Response,
    limit: usize,
    wait: Option<Duration>,
    has_left: impl Fn() -> bool,
) -> (Bytes, Result<Option<HeaderMap>>) {
    let close_delimited = response_body_is_close_delimited(response.version(), response.headers());
    let lacks_its_status = lacks_its_status(response);
    let length = response.content_length();
    let started = tokio::time::Instant::now();
    let mut body = BytesMut::new();
    let mut trailers = HeaderMap::new();
    let ended = loop {
        let frame = match wait {
            Some(wait) => match tokio::time::timeout_at(started + wait, response.frame()).await {
                Ok(frame) => frame,
                Err(_) => break Ok(None),
            },
            None => response.frame().await,
        };
        match frame.transpose() {
            Ok(Some(frame)) => match frame.into_data() {
                Ok(chunk) => body.extend_from_slice(chunk.as_ref()),
                Err(frame) => {
                    trailers.extend(frame.into_trailers().unwrap_or_default());
                    // What follows them is no part of the answer.
                    if !lacks_its_status || trailers.contains_key("grpc-status") {
                        break Ok(Some(trailers));
                    }
                }
            },
            Ok(None) if lacks_its_status && !trailers.contains_key("grpc-status") => {
                break Err(anyhow!(NO_STATUS))
            }
            Ok(None) => {
                let has_left = length.is_some() || has_left();
                let is_cancelled = !response.is_end_stream()
                    && can_be_cancelled(response.version(), response.headers(), has_left);
                match ended_early(length, body.len(), is_cancelled) {
                    Some(why) => break Err(anyhow!(why)),
                    None => break Ok(Some(trailers)),
                }
            }
            Err(error) if close_delimited && is_unexpected_eof(&error) => break Ok(Some(trailers)),
            Err(error) => break Err(anyhow!(error_chain(&error))),
        }
        if body.len() > limit {
            break Ok(None);
        }
    };
    (body.freeze(), ended)
}

fn with_auto_color(mut record: TransactionRecord, color: Option<String>) -> TransactionRecord {
    record.color_tag = color;
    record
}

fn apply_streamed_record_update(stored: &mut TransactionRecord, record: &TransactionRecord) {
    stored.status = record.status;
    stored.duration_ms = record.duration_ms;
    // The size can be that of its Content-Length from the start, before all of
    // the body has come.
    if stored.request.body_size != record.request.body_size || stored.request.preview_truncated {
        stored.request = record.request.clone();
        stored.original_request = record.original_request.clone();
    }
    stored.response = record.response.clone();
    stored.notes = record.notes.clone();
    stored.original_response = record.original_response.clone();
    stored.original_status = record.original_status;
    stored.http_version = record.http_version.clone();
    stored.response_http_version = record.response_http_version.clone();
    stored.response_trailers = record.response_trailers.clone();
    if stored.annotation_revision == 0 {
        stored.color_tag = record.color_tag.clone();
    }
}

/// A request whose body passed as it came: `preview` is how it began.
fn capture_streamed(
    headers: &HeaderMap,
    preview: &[u8],
    body_size: usize,
    max_preview: usize,
) -> MessageRecord {
    if body_size > preview.len() {
        // Do not attempt content decompression on a truncated wire prefix:
        // multi-member gzip/zstd prefixes could decode partially and leave
        // decoded text marked with `content_decoded = false`.
        MessageRecord::from_headers_and_body_truncated_wire(
            headers,
            preview,
            body_size,
            max_preview,
        )
    } else {
        let mut record = MessageRecord::from_headers_and_body(headers, preview, max_preview);
        record.body_size = body_size;
        record
    }
}

/// A body that passes as it comes is that of the original too: a rule changes
/// the headers of such a request alone.
fn has_body_of(original: &mut MessageRecord, sent: &MessageRecord) {
    *original = MessageRecord {
        headers: std::mem::take(&mut original.headers),
        content_type: original.content_type.take(),
        ..sent.clone()
    };
}

/// `was` is the request as it was before its body: its headers have the names
/// that the client wrote.
fn capture_heard(
    was: &MessageRecord,
    headers: &HeaderMap,
    heard: &Heard,
    max_preview: usize,
) -> MessageRecord {
    let heard = heard.lock().unwrap_or_else(|error| error.into_inner());
    // An answer can come before the last of the upload.
    let promised = heard.promised.filter(|_| !heard.broke_off);
    let size = promised.unwrap_or(heard.size);
    MessageRecord {
        headers: was.headers.clone(),
        ..capture_streamed(headers, &heard.first, size, max_preview)
    }
}

impl StreamedRecordContext {
    async fn insert_provisional_record(&mut self) {
        if self.record_id.is_some() {
            return;
        }
        // A streamed response is recorded up front and filled in when the body
        // finishes, so the pause has to be checked here too — the completion path
        // only updates the row this inserted.
        if !self.session.runtime.http_capture_enabled().await {
            return;
        }
        let mut notes = self.notes.clone();
        notes.push(crate::session::STREAMING_NOTE.to_string());
        // A search says that it did not read all of it.
        let record = self.build_record(&[], 0, notes, false);
        self.record_id = Some(record.id);
        let (insert_outcome, protection) = self
            .session
            .store
            .insert_in_progress(with_client_address(record))
            .await;
        self._record_protection = Some(protection);
        persist_transaction_insert_outcome(&self.state, &self.session, insert_outcome).await;
    }

    /// Lets who opens the row while the answer still comes see what has come of
    /// it. Nothing is saved for that: the row itself is filled in at the end.
    fn show_so_far(&self, heard: &Heard) {
        let Some(protection) = &self._record_protection else {
            return;
        };
        let (heard, started, max_preview) = (heard.clone(), self.started, self.max_preview);
        let headers = self.response_headers.clone();
        let original_headers = self.original_response_headers.clone();
        let live_request = self.live_request.clone();
        protection.show_so_far(move |row| {
            let (first, size) = {
                let heard = heard.lock().unwrap_or_else(|error| error.into_inner());
                (heard.first.clone(), heard.size)
            };
            let capture = |headers: &HeaderMap| {
                MessageRecord::from_answer(headers, &first, size, max_preview, false).0
            };
            row.duration_ms = started.elapsed().as_millis() as u64;
            row.response = Some(capture(&headers));
            row.original_response = original_headers.as_ref().map(capture);
            if let Some((headers, heard)) = &live_request {
                row.request = capture_heard(&row.request, headers, heard, max_preview);
                if let Some(original) = &mut row.original_request {
                    has_body_of(original, &row.request);
                }
            }
        });
    }

    async fn store(self, preview: &[u8], body_size: usize) {
        let notes = self.notes.clone();
        self.store_with_notes(preview, body_size, notes, true).await;
    }

    async fn store_with_notes(
        self,
        preview: &[u8],
        body_size: usize,
        mut notes: Vec<String>,
        complete: bool,
    ) {
        let annotations = match_replace::annotate_streamed_response(
            &self.response_rules,
            self.original_response_headers
                .as_ref()
                .unwrap_or(&self.response_headers),
            preview,
            complete,
            body_size,
            self.max_preview,
            response_must_not_include_body(self.status, &self.method),
        );
        notes.extend(annotations.notes);
        let mut record = self.build_record(preview, body_size, notes, complete);
        record.color_tag = annotations.color.or(record.color_tag);
        if let Some(record_id) = self.record_id {
            if update_transaction_record_quiet(
                &self.state,
                &self.session,
                record_id,
                "streaming response completion",
                |stored| apply_streamed_record_update(stored, &record),
            )
            .await
            {
                // A streamed response finishes a record stored when it began,
                // so it tells the auto scan here, as store_record_and_scan does.
                crate::templates::scan::observe(
                    &self.state,
                    &self.session,
                    &record.scheme,
                    &record.host,
                )
                .await;
                drop(record);
                if let Some(record) = self.session.store.shared(record_id).await {
                    scan_record_for_session(&self.state, &self.session, record);
                }
            }
            // No row to finish: it was cleared or deleted while the response
            // ran, and stays so.
            forget_persist_context_if_clean(self.session.id(), self.persist_generation);
            return;
        }
        store_record_and_scan(&self.state, &self.session, record).await;
        forget_persist_context_if_clean(self.session.id(), self.persist_generation);
    }

    fn build_record(
        &self,
        preview: &[u8],
        body_size: usize,
        mut notes: Vec<String>,
        complete: bool,
    ) -> TransactionRecord {
        let whole = complete && body_size <= preview.len();
        let capture = |headers: &HeaderMap| {
            MessageRecord::from_answer(headers, preview, body_size, self.max_preview, whole)
        };
        let (response, flaw) = capture(&self.response_headers);
        let original = self.original_response_headers.as_ref().map(capture);
        // A rule can have taken away the header that says how it is compressed.
        notes.extend(original.as_ref().map_or(flaw, |(_, flaw)| flaw.clone()));
        let request_capture = match &self.live_request {
            Some((headers, heard)) => {
                capture_heard(&self.request_capture, headers, heard, self.max_preview)
            }
            None => self.request_capture.clone(),
        };
        let mut original_request = self.original_request_capture.clone();
        if let Some(original) = original_request
            .as_mut()
            .filter(|_| self.live_request.is_some())
        {
            has_body_of(&mut original.message, &request_capture);
        }
        with_auto_color(
            with_record_http_versions(
                TransactionRecord::http(
                    self.started_at,
                    self.method.clone(),
                    self.scheme.clone(),
                    self.host.clone(),
                    self.path.clone(),
                    Some(self.status.as_u16()),
                    self.started.elapsed().as_millis() as u64,
                    request_capture,
                    Some(response),
                    notes,
                    original_request,
                    original.map(|(original, _)| original),
                ),
                self.request_version,
                Some(self.response_version),
            )
            .with_response_trailers(&self.response_trailers)
            .with_observed_socket_peer(self.observed_socket_peer.clone())
            .with_client_address(self.client_address),
            self.request_color.clone(),
        )
    }
}

async fn execute_http_exchange(
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    client: &ProxyClient,
    request: EditableRequest,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    notes: Vec<String>,
    secure_special_host: bool,
    original_request_capture: Option<OriginalRequest>,
    request_http_version: Option<Version>,
    requested_http_version: Option<Version>,
    outbound_uri_authority: Option<&str>,
    sent_to: Option<&str>,
    peer_capture: SocketPeerCapture,
    request_color: Option<String>,
    used_in: UsedIn,
    retry_timeouts: Option<RequestTimeouts>,
    raw_request_headers: Option<HeaderMap>,
    came_with: Option<http::Extensions>,
    as_written: Option<AsWritten>,
) -> ExecutedExchange {
    let came = original_request_capture.as_ref();
    let came = came.map_or(&request.path, |it| &it.path);
    let rules = (session.match_replace)
        .applying_to_answer(used_in, &request.host, &request.path, came)
        .await;
    let mut exchange = execute_http_exchange_with_rules(
        state,
        session,
        client,
        request,
        started_at,
        started,
        notes,
        secure_special_host,
        original_request_capture,
        request_http_version,
        requested_http_version,
        outbound_uri_authority,
        sent_to,
        peer_capture,
        rules,
        retry_timeouts,
        raw_request_headers,
        came_with,
        request_color.clone(),
        as_written,
    )
    .await;
    exchange.record.color_tag = exchange.record.color_tag.or(request_color);
    exchange
}

async fn execute_http_exchange_with_rules(
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    client: &ProxyClient,
    request: EditableRequest,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    mut notes: Vec<String>,
    secure_special_host: bool,
    original_request_capture: Option<OriginalRequest>,
    request_http_version: Option<Version>,
    requested_http_version: Option<Version>,
    outbound_uri_authority: Option<&str>,
    sent_to: Option<&str>,
    peer_capture: SocketPeerCapture,
    response_rules: Vec<MatchReplaceRule>,
    retry_timeouts: Option<RequestTimeouts>,
    raw_request_headers: Option<HeaderMap>,
    came_with: Option<http::Extensions>,
    request_color: Option<String>,
    as_written: Option<AsWritten>,
) -> ExecutedExchange {
    let is_proxied = matches!(peer_capture, SocketPeerCapture::ForwardedHttp(_));
    let request_headers = raw_request_headers.unwrap_or_else(|| {
        if is_proxied {
            header_map_from_records(&request.headers)
        } else {
            // Originated requests (Replay, Fuzzer, Sequence, Template Scan)
            // preserve intentionally repeated or empty `Cookie:` headers.
            verbatim_header_map_from_records(&request.headers)
        }
    });
    let request_headers = with_the_clients_host(request_headers, &request, as_written.as_ref());
    let request_body = request.body_bytes();
    let mut request_capture = MessageRecord::from_headers_and_body(
        &request_headers,
        request_body.as_ref(),
        state.config.body_preview_bytes,
    );
    let over_http2 = request_capture.headers.clone();
    let mut path = normalize_request_path(&request.path);
    if as_written.is_some() {
        request_capture.headers.clone_from(&request.headers);
        path.clone_from(&request.path);
    }
    let method = match Method::from_bytes(request.method.as_bytes()) {
        Ok(method) => method,
        Err(error) => {
            let message = format!("Invalid HTTP method: {error}");
            notes.push(message.clone());
            let (_response, response_capture) =
                synthetic_error_response(StatusCode::BAD_REQUEST, &message, &state);
            return ExecutedExchange {
                record: with_record_http_versions(
                    TransactionRecord::http(
                        started_at,
                        request.method,
                        request.scheme,
                        request.host,
                        path,
                        Some(StatusCode::BAD_REQUEST.as_u16()),
                        started.elapsed().as_millis() as u64,
                        request_capture,
                        Some(response_capture),
                        notes,
                        None,
                        None,
                    ),
                    request_http_version,
                    Some(Version::HTTP_11),
                ),
                response: Err(UpstreamError {
                    status: StatusCode::BAD_REQUEST,
                    message,
                }),
            };
        }
    };

    if special_host::is_special_host(&request.host) {
        let proxy_addr = state.proxy_addr_for_session(session.id()).await;
        let response = special_host::respond(
            &path,
            &method,
            state.as_ref(),
            secure_special_host || request.scheme.eq_ignore_ascii_case("https"),
            proxy_addr,
        );
        let response_body =
            local_response_wire_body(response.status, method.as_str(), response.body);
        let response_capture = MessageRecord::from_headers_and_body(
            &response.headers,
            response_body.as_ref(),
            state.config.body_preview_bytes,
        );
        notes.extend(response.notes.clone());
        return ExecutedExchange {
            record: with_record_http_versions(
                TransactionRecord::http(
                    started_at,
                    method.to_string(),
                    request.scheme,
                    request.host,
                    path,
                    Some(response.status.as_u16()),
                    started.elapsed().as_millis() as u64,
                    request_capture,
                    Some(response_capture),
                    notes,
                    original_request_capture,
                    None,
                ),
                request_http_version,
                Some(Version::HTTP_11),
            ),
            response: Ok(UpstreamResponse {
                status: response.status,
                reason: None,
                headers: response.headers,
                body: Bytes::from(response_body),
                cut_off: false,
                trailers: HeaderMap::new(),
            }),
        };
    }

    let absolute_uri = match url_to_send_to(&request, outbound_uri_authority, as_written.is_some())
    {
        Ok(uri) => uri,
        Err(error) => {
            let message = error.to_string();
            notes.push(message.clone());
            let (_response, response_capture) = synthetic_error_response_for_method(
                StatusCode::BAD_REQUEST,
                &message,
                &state,
                method.as_str(),
            );
            return ExecutedExchange {
                record: with_record_http_versions(
                    TransactionRecord::http(
                        started_at,
                        method.to_string(),
                        request.scheme,
                        request.host,
                        path,
                        Some(StatusCode::BAD_REQUEST.as_u16()),
                        started.elapsed().as_millis() as u64,
                        request_capture,
                        Some(response_capture),
                        notes,
                        original_request_capture,
                        None,
                    ),
                    request_http_version,
                    Some(Version::HTTP_11),
                ),
                response: Err(UpstreamError {
                    status: StatusCode::BAD_REQUEST,
                    message,
                }),
            };
        }
    };

    if as_written.is_none() {
        note_transfer_encoding_as_sent(
            &mut notes,
            &request_headers,
            is_proxied,
            requested_http_version == Some(Version::HTTP_2),
            !request_body.is_empty(),
        );
    }
    // For HTTP/2 (explicit or ALPN-negotiated over HTTPS), `:authority`
    // already carries the normalized authority; sending a redundant
    // `Host: example.com:443` disagrees with `:authority: example.com`
    // and triggers 400/PROTOCOL_ERROR on strict HTTP/2 servers. When
    // HTTP/1.1 is negotiated instead, hyper synthesizes `Host` from the
    // URI. Preserve `Host` whenever it is deliberately distinct.
    // A proxied request that came over HTTP/1.1 goes out over it, where
    // the client's own `Host` is what the server must receive: left out
    // here, it was written again from the URL, in lower case and
    // without a default port, whenever Intercept held the request.
    let came_over_h2 = is_proxied && request_http_version == Some(Version::HTTP_2);
    let may_use_h2 = came_over_h2
        || requested_http_version == Some(Version::HTTP_2)
        || (!is_proxied
            && requested_http_version.is_none()
            && absolute_uri.scheme_str() == Some("https"));
    let host = replay_host_override(&request_headers, outbound_uri_authority, &request.host);
    let authority = match host_as_authority(client, host.as_ref()) {
        None if came_over_h2 => {
            authority_with_its_port(&session, &request, &request_headers, &absolute_uri).await
        }
        named => named,
    };
    let host_override =
        replay_host_override(&request_headers, outbound_uri_authority, &request.host).filter(
            |host| {
                authority.is_none() && !(may_use_h2 && host_is_authority_of(host, &absolute_uri))
            },
        );
    // Strip hop-by-hop headers when forwarding proxied client traffic or when
    // HTTP/2 is explicitly requested (RFC 9113 §8.2.2 forbids connection-specific
    // headers). Originated HTTP/1.x requests (Replay/Fuzzer/Sequence/Templates)
    // keep user-crafted `Connection`, `Upgrade`, `TE`, `Trailer`, `Keep-Alive`,
    // `Connection`-nominated headers, and non-`chunked` `Transfer-Encoding`.
    let outbound_headers = outbound_request_headers(
        &request_headers,
        &request_body,
        host_override,
        !is_proxied && requested_http_version != Some(Version::HTTP_2),
    );
    if as_written.is_none() {
        note_kept_from_the_server(&mut notes, &request_headers, &outbound_headers);
    }
    let build_outbound = |client: &ProxyClient| {
        let mut request_builder = client
            .request(method.clone(), absolute_uri.to_string())
            .raw_path_and_query(
                absolute_uri
                    .path_and_query()
                    .cloned()
                    .unwrap_or_else(|| http::uri::PathAndQuery::from_static("/")),
            )
            .headers(outbound_headers.clone())
            .body(request_body.clone());
        if let Some(authority) = authority.clone() {
            request_builder = request_builder.raw_authority(authority);
        }
        if let Some(version) = requested_http_version {
            request_builder = request_builder.version(version);
        }
        if let Some(came_with) = came_with.clone() {
            request_builder = request_builder.header_case_of(came_with);
        }
        request_builder
    };

    // Sample the pinned session once immediately before the first exchange.
    let mut peer_capture = peer_capture.freeze(&session).await;
    // Not for a scan, which keeps only what a template matched: of what Sniper
    // sends, only Replay, the Fuzzer and a Sequence have limits. Copies here,
    // because the row's parts go on into the read of the answer, and this is
    // not the busy path.
    let unanswered = (is_proxied || retry_timeouts.is_some()).then(|| KeepsUnansweredRequest {
        state: state.clone(),
        session: session.clone(),
        request: Some(UnansweredRequest {
            started_at,
            started,
            method: method.to_string(),
            scheme: request.scheme.clone(),
            host: sent_to.unwrap_or(&request.host).to_string(),
            path: path.clone(),
            request: request_capture.clone(),
            live: None,
            notes: notes.clone(),
            original_request: original_request_capture.clone(),
            request_version: request_http_version,
            color: request_color,
        }),
        is_proxied,
        note: if is_proxied {
            CLIENT_LEFT_BEFORE_ANSWER_NOTE
        } else {
            SEND_STOPPED_BEFORE_ANSWER_NOTE
        },
    });
    if_cut(|cut| cut.note = None);
    let mut send_result = build_outbound(client).send().await;
    // For a proxied request only: Replay and the Fuzzer show what one send did.
    if is_proxied
        && send_result
            .as_ref()
            .is_err_and(|error| met_a_closing_connection(error, &method, &request_body))
    {
        notes.push(SENT_AGAIN_NOTE.to_string());
        send_result = build_outbound(client).send().await;
    }
    let mut first_hint = "";
    if let Err(error) = &send_result {
        // Not when HTTP/2 was explicitly requested (legacy client is http1_only).
        if requested_http_version != Some(Version::HTTP_2)
            && should_retry_over_legacy_tls(error, absolute_uri.scheme_str())
        {
            let upstream_insecure = session.runtime.upstream_insecure().await;
            let upstream_proxy = session.runtime.upstream_proxy().await;
            // The server of the first try, which the URL can have another name for.
            let dialed = client.dials(&absolute_uri);
            if let Some(legacy_client) = build_legacy_tls_client(
                upstream_insecure,
                &upstream_proxy,
                retry_timeouts,
                as_written.as_ref(),
                client.connects_to_one().then_some(&absolute_uri),
                dialed.as_ref(),
            ) {
                peer_capture.use_attempt(match dialed.as_ref().and_then(Uri::host) {
                    Some(server) => upstream_proxy.route_snapshot_to(server),
                    None => upstream_proxy.route_snapshot(),
                });
                let retried = build_outbound(&legacy_client).send().await;
                if retried.is_ok() {
                    notes.push(
                        "Upstream negotiated only legacy TLS; connected through the platform TLS stack."
                            .to_string(),
                    );
                }
                first_hint = tls_hint(error);
                send_result = retried;
            }
        }
    }

    if send_result
        .as_ref()
        .is_ok_and(|response| response.version() == Version::HTTP_2)
    {
        // The server chose HTTP/2, which has names in lower case only.
        request_capture.headers = over_http2;
        note_left_out_over_http2(&mut notes, &request_headers, &outbound_headers);
    }
    keep_how_it_began(&mut send_result, as_written.as_ref());
    let row_host = sent_to.unwrap_or(&request.host);
    notes.extend(led_note(client, &absolute_uri, row_host, &send_result));
    let came = what_came(&send_result, as_written.as_ref());
    let mut exchange = finish_buffered_http_exchange(
        state,
        session,
        request,
        method,
        path,
        started_at,
        started,
        notes,
        request_capture,
        original_request_capture,
        request_http_version,
        absolute_uri,
        send_result,
        first_hint,
        sent_to,
        None,
        peer_capture,
        response_rules,
    )
    .await;
    add_what_came(&mut exchange.record, came);
    // The answer is read, and the caller makes the row of it.
    if let Some(unanswered) = unanswered {
        unanswered.answered();
    }
    exchange
}

// Keep response processing separate from dialing so failures after headers can
// be verified using synthetic responses without opening an upstream connection.
async fn finish_buffered_http_exchange(
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    request: EditableRequest,
    method: Method,
    path: String,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    mut notes: Vec<String>,
    request_capture: MessageRecord,
    original_request_capture: Option<OriginalRequest>,
    request_http_version: Option<Version>,
    absolute_uri: Uri,
    send_result: std::result::Result<reqwest::Response, reqwest::Error>,
    first_hint: &'static str,
    // Where it went, if not to the request's host.
    sent_to: Option<&str>,
    // The body and what came after it, if it was read already.
    read: Option<(Bytes, Result<HeaderMap>)>,
    peer_capture: FrozenSocketPeerCapture,
    response_rules: Vec<MatchReplaceRule>,
) -> ExecutedExchange {
    let has_script = response_rules.iter().any(|rule| rule.script.is_some());
    let asked = has_script.then(|| match_replace::as_a_script_reads_it(&request).0);
    let meta = ExchangeMeta {
        id: Uuid::new_v4(),
        started_at,
        started,
        method: method.to_string(),
        scheme: request.scheme,
        host: request.host,
        path,
        request_capture,
        original_request_capture,
        request_http_version,
    };
    match send_result {
        Ok(response) => {
            let observed_socket_peer = peer_capture.observe_response(&response);
            let status = response.status();
            let reason = response.extensions().get::<ReasonPhrase>().cloned();
            let resp_version = response.version();
            let response_headers = response.headers().clone();
            notes.extend(interim_notes(&response, &meta.request_capture));
            remember_connection_sign_in(session.id(), &meta.host, &response_headers);
            if let Err(error) = validate_supported_transfer_encoding(&response_headers) {
                let message = format!("Unsupported upstream response transfer encoding: {error}");
                notes.push(message.clone());
                session
                    .event_log
                    .push_about(
                        EventLevel::Warn,
                        "proxy",
                        "Unsupported upstream response transfer encoding",
                        message.clone(),
                        ("history", meta.id),
                    )
                    .await;
                let read = read.map(|(body, _)| body).unwrap_or_default();
                let came = what_was_refused(response, read).await;
                let mut exchange = meta.into_error_exchange(
                    &state,
                    StatusCode::BAD_GATEWAY,
                    message,
                    notes,
                    observed_socket_peer,
                );
                add_what_came(&mut exchange.record, came);
                return exchange;
            }
            let (response_bytes, ended) = match read {
                Some(read) => read,
                None => {
                    let limit = MAX_PROXY_BUFFERED_RESPONSE_BODY_BYTES;
                    let has_left = has_left(meta.request_capture.body_size, None);
                    read_response_body_limited(response, limit, has_left).await
                }
            };
            let (trailers, cut) = match ended {
                Ok(trailers) => (trailers, None),
                Err(error) => (HeaderMap::new(), Some(error)),
            };
            if let Some(error) = &cut {
                let message = format!("{CUT_OFF_NOTE} {error}");
                notes.push(message.clone());
                session
                    .event_log
                    .push_about(
                        EventLevel::Warn,
                        "proxy",
                        "Response read failed",
                        message,
                        ("history", meta.id),
                    )
                    .await;
            }
            // A part is no whole body for what compares, searches or scans it.
            let capture = |headers: &HeaderMap, body: &[u8]| {
                let most = state.config.body_preview_bytes;
                MessageRecord::from_answer(headers, body, body.len(), most, cut.is_none())
            };
            let (original_response_capture, flaw) = capture(&response_headers, &response_bytes);
            notes.extend(flaw);
            let whole = match_replace::WholeResponse {
                status,
                headers: response_headers,
                body: response_bytes,
                is_whole: cut.is_none(),
                request: asked,
                is_bodyless: &|status| response_must_not_include_body(status, method.as_str()),
            };
            let applied_response = match_replace::apply_to_response(whole, response_rules).await;
            let original_response_capture = applied_response
                .traffic_changed
                .then_some(original_response_capture);
            log_rules(
                &session,
                &applied_response.notes,
                &applied_response.annotations.scripts,
            )
            .await;
            notes.extend(applied_response.notes.clone());
            notes.extend(applied_response.annotations.notes.clone());
            let (response_capture, _) = capture(&applied_response.headers, &applied_response.body);
            let shown = applied_response.status.unwrap_or(status);
            let mut record = with_auto_color(
                meta.into_record(
                    shown,
                    Some(response_capture),
                    notes,
                    original_response_capture,
                    resp_version,
                    observed_socket_peer,
                )
                .with_response_trailers(&trailers),
                applied_response.annotations.color,
            );
            record.original_status = (shown != status).then_some(status.as_u16());
            ExecutedExchange {
                record,
                response: Ok(UpstreamResponse {
                    status: shown,
                    // The server's words belong to its own status.
                    reason: reason.filter(|_| shown == status),
                    headers: applied_response.headers,
                    body: applied_response.body,
                    cut_off: cut.is_some(),
                    trailers,
                }),
            }
        }
        Err(error) => {
            let message = log_unanswered(
                &session,
                error,
                first_hint,
                sent_to.unwrap_or(&meta.host),
                &absolute_uri,
                &meta.path,
                meta.id,
            )
            .await;
            notes.push(message.clone());
            meta.into_error_exchange(&state, StatusCode::BAD_GATEWAY, message, notes, None)
        }
    }
}

/// The request as the client sent it, kept when the operator edited it in
/// intercept. Only match/replace used to record an original, and it sees the
/// request *after* intercept, so an operator edit had nothing to compare against.
fn intercept_request_original(before: &EditableRequest, preview_bytes: usize) -> OriginalRequest {
    OriginalRequest {
        message: MessageRecord::from_headers_and_body(
            &header_map_from_records(&before.headers),
            before.body_bytes().as_ref(),
            preview_bytes,
        ),
        method: before.method.clone(),
        path: before.path.clone(),
    }
}

/// Says in the event log which rules ran on a message, and which scripts
/// failed. Not why: that can have a part of the message in it, and is in its row.
async fn log_rules(
    session: &SessionContext,
    applied: &[String],
    scripts: &[match_replace::ScriptRun],
) {
    let failed: Vec<_> = (scripts.iter())
        .filter(|script| script.error.is_some())
        .map(|script| script.rule.clone())
        .collect();
    for (level, title, rules) in [
        (EventLevel::Info, "Rules applied", applied),
        (EventLevel::Warn, "Script failed", &failed),
    ] {
        if !rules.is_empty() {
            let rules = rules.join(" | ");
            session
                .event_log
                .push_about(level, "match_replace", title, rules, "replace")
                .await;
        }
    }
}

/// A request that a script answered or dropped. Nothing of it may be sent.
struct AnsweredByRule {
    answer: match_replace::Answer,
    /// As the rules before the script left it.
    request: EditableRequest,
    /// What it came with, before any rule: the answer is for that.
    method: String,
    notes: Vec<String>,
    original: Option<OriginalRequest>,
    color: Option<String>,
}

impl AnsweredByRule {
    /// What the client sent, where an edit in Intercept changed it before.
    fn or_original(mut self, edited: Option<OriginalRequest>) -> Self {
        self.original = edited.or(self.original);
        self
    }

    fn into_reply(
        self,
        state: &AppState,
        started_at: chrono::DateTime<Utc>,
        started: Instant,
        version: Option<Version>,
    ) -> (Response<Body>, TransactionRecord) {
        let preview = state.config.body_preview_bytes;
        let mut notes = vec![self.answer.note()];
        notes.extend(self.notes);
        // A drop is answered as the Drop of Intercept is.
        let reply = self.answer.reply.unwrap_or_else(|| match_replace::Reply {
            status: StatusCode::FORBIDDEN,
            headers: [(
                CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            )]
            .into_iter()
            .collect(),
            body: notes[0].clone().into(),
        });
        let request = self.request;
        let mut sent = MessageRecord::from_headers_and_body(
            &header_map_from_records(&request.headers),
            &request.body_bytes(),
            preview,
        );
        sent.headers.clone_from(&request.headers);
        let wire = local_response_wire_body(reply.status, &self.method, reply.body.to_vec());
        let response = rebuild_response(reply.headers, reply.status, reply.body, &self.method);
        let gave = MessageRecord::from_headers_and_body(response.headers(), &wire, preview);
        let path = normalize_request_path(&request.path);
        let original = self.original;
        let record = ExchangeMeta::from_request(
            &request, path, started_at, started, sent, original, version,
        )
        .into_record(
            reply.status,
            Some(gave),
            notes,
            None,
            Version::HTTP_11,
            None,
        );
        (response, with_auto_color(record, self.color))
    }

    /// Answers the client of the proxy, and makes the row. No scan reads what
    /// the person wrote.
    async fn to_client(
        self,
        state: &Arc<AppState>,
        session: &Arc<SessionContext>,
        started_at: chrono::DateTime<Utc>,
        started: Instant,
        version: Option<Version>,
    ) -> Response<Body> {
        let (response, record) = self.into_reply(state, started_at, started, version);
        insert_and_persist_quiet(state, session, record, "answer of a rule").await;
        response
    }
}

/// Runs the rules of a session on a request. `client` is what a request came
/// with that has every name in lower case still: a rule reads and writes them as
/// the row has them.
async fn apply_request_match_replace(
    session: &SessionContext,
    used_in: UsedIn,
    mut request: EditableRequest,
    client: Option<&Parts>,
    preview_bytes: usize,
) -> std::result::Result<
    (
        EditableRequest,
        Vec<String>,
        Option<OriginalRequest>,
        Option<String>,
    ),
    Box<AnsweredByRule>,
> {
    if let Some(client) = client {
        let rules = session
            .match_replace
            .applying_to(used_in, &request.host, &request.path);
        // Over HTTP/2 a browser sends its cookies one by one. A script reads one
        // header, as its row shows it; a rule that finds has always had each.
        let is_http2 = client.version == Version::HTTP_2;
        let reads_names =
            |rule: &MatchReplaceRule| rule.is_enabled() && (!is_http2 || rule.script.is_some());
        if rules.await.iter().any(reads_names) {
            name_headers_as_the_client(&mut request.headers, client).await;
        }
    }
    let original_headers = header_map_from_records(&request.headers);
    let original_body = request.body_bytes();
    let original_method = request.method.clone();
    let original_path = request.path.clone();
    let mut applied_request = session.match_replace.apply_request(used_in, request).await;
    // A rule can take the slash that a path begins with, and no request line
    // can do without it. A target that was written without one stays so.
    if original_path.starts_with('/') {
        applied_request.request.path = normalize_request_path(&applied_request.request.path);
    }
    log_rules(
        session,
        &applied_request.notes,
        &applied_request.annotations.scripts,
    )
    .await;
    let original_capture = if !applied_request.traffic_changed {
        None
    } else {
        Some(OriginalRequest {
            message: MessageRecord::from_headers_and_body(
                &original_headers,
                original_body.as_ref(),
                preview_bytes,
            ),
            method: original_method.clone(),
            path: original_path,
        })
    };
    let mut notes = applied_request.notes;
    notes.extend(applied_request.annotations.notes);
    if let Some(answer) = applied_request.answer {
        return Err(Box::new(AnsweredByRule {
            answer,
            request: applied_request.request,
            method: original_method,
            notes,
            original: original_capture,
            color: applied_request.annotations.color,
        }));
    }
    Ok((
        applied_request.request,
        notes,
        original_capture,
        applied_request.annotations.color,
    ))
}

/// Refuses a request whose captured body was cut. Gives the Content-Encoding
/// that the captured body had if it was kept as the text inside.
async fn validate_reusable_request_source(
    session: &SessionContext,
    request: &EditableRequest,
    source_transaction_id: Option<Uuid>,
) -> Result<Option<String>> {
    let Some(source_transaction_id) = source_transaction_id else {
        return Ok(None);
    };
    let truncated = || {
        anyhow!("The captured request body was truncated at the preview cap. Increase the preview cap and capture it again, or paste the full body manually before sending.")
    };
    let Some(source_record) = session.store.get(source_transaction_id).await else {
        // Clear history takes the record and leaves the drafts made from it.
        // What is left to tell that one's body was cut is its own mark.
        return if request.preview_truncated {
            Err(truncated())
        } else {
            Ok(None)
        };
    };
    if source_record.request.preview_truncated {
        let request_body = request.body_bytes();
        let Some(source_body_size) = reusable_source_full_body_size(&source_record.request) else {
            return Err(truncated());
        };
        if request.preview_truncated
            || request_body == source_record.request.body_bytes()
            || request_body.len() < source_body_size
        {
            return Err(truncated());
        }
    }
    let source = source_record.request;
    let encoding = source
        .headers
        .into_iter()
        .find(|header| header.name.eq_ignore_ascii_case("content-encoding"));
    Ok(encoding
        .filter(|_| source.content_decoded)
        .map(|header| header.value))
}

fn reusable_source_full_body_size(request: &MessageRecord) -> Option<usize> {
    if request.content_decoded {
        request.decoded_body_size
    } else {
        Some(request.body_size)
    }
}

fn merge_notes(mut left: Vec<String>, mut right: Vec<String>) -> Vec<String> {
    left.append(&mut right);
    left
}

fn editable_request_from_parts(
    parts: &Parts,
    request_bytes: &Bytes,
    absolute_uri: &Uri,
) -> EditableRequest {
    let scheme = absolute_uri.scheme_str().unwrap_or("http").to_string();
    let host = absolute_uri
        .authority()
        .map(|authority| authority.to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let path = absolute_uri
        .path_and_query()
        .map(|value| value.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());

    let plain_chunked_transfer = transfer_encoding_tokens(&parts.headers)
        .map(|codings| codings.len() == 1 && codings[0].eq_ignore_ascii_case("chunked"))
        .unwrap_or(false);
    let mut headers: Vec<HeaderRecord> = parts
        .headers
        .iter()
        .filter(|(name, _)| !is_for_the_proxy_itself(name.as_str()))
        .filter(|(name, _)| {
            !plain_chunked_transfer
                || (!name
                    .as_str()
                    .eq_ignore_ascii_case(TRANSFER_ENCODING.as_str())
                    && !name.as_str().eq_ignore_ascii_case(CONTENT_LENGTH.as_str()))
        })
        .map(|(name, value)| HeaderRecord {
            name: name.as_str().to_string(),
            value: String::from_utf8_lossy(value.as_bytes()).into_owned(),
        })
        .collect();
    if !headers
        .iter()
        .any(|header| header.name.eq_ignore_ascii_case("host"))
        && !host.is_empty()
    {
        headers.insert(
            0,
            HeaderRecord {
                name: "host".to_string(),
                value: host.clone(),
            },
        );
    }
    if plain_chunked_transfer {
        headers.push(HeaderRecord {
            name: CONTENT_LENGTH.as_str().to_string(),
            value: request_bytes.len().to_string(),
        });
    }

    let (body, body_encoding) = editable_request_body(&headers, request_bytes);

    EditableRequest {
        scheme,
        host,
        method: parts.method.to_string(),
        path,
        headers,
        body,
        body_encoding,
        preview_truncated: false,
    }
}

fn editable_request_body(headers: &[HeaderRecord], bytes: &[u8]) -> (String, BodyEncoding) {
    let binary_mime = headers.iter().any(|header| {
        header.name.eq_ignore_ascii_case("content-type")
            && crate::model::is_binary_body_content_type(Some(&header.value))
    });
    if !binary_mime && is_raw_request_body_utf8(bytes) {
        let text = String::from_utf8_lossy(bytes).into_owned();
        (text, BodyEncoding::Utf8)
    } else {
        (STANDARD.encode(bytes), BodyEncoding::Base64)
    }
}

/// A request with a compressed body as the editor shows it: decoded, as a held
/// response is. An edit of it goes out like that, as after a replace rule.
fn with_decoded_body(request: &EditableRequest) -> Option<EditableRequest> {
    let headers = header_map_from_records(&request.headers);
    let decoded = decode_content_encoding(&headers, &request.body_bytes())?;
    let mut shown = request.clone();
    shown
        .headers
        .retain(|header| !header.name.eq_ignore_ascii_case("content-encoding"));
    for header in &mut shown.headers {
        if header.name.eq_ignore_ascii_case("content-length") {
            header.value = decoded.len().to_string();
        }
    }
    (shown.body, shown.body_encoding) = editable_request_body(&shown.headers, &decoded);
    Some(shown)
}

/// Gives headers of a held request the names that its client wrote, because an
/// edit goes out as the editor shows it. The pieces of a `cookie` over HTTP/2,
/// which has names in lower case alone, are one header, as HTTP/1.1 wants it.
async fn name_headers_as_the_client(headers: &mut Vec<HeaderRecord>, client: &Parts) {
    if client.version == Version::HTTP_2 {
        let is_cookie = |header: &HeaderRecord| header.name.eq_ignore_ascii_case("cookie");
        let cookies = headers.iter().filter(|header| is_cookie(header));
        let cookies = cookies.map(|header| header.value.trim());
        let cookies = cookies.collect::<Vec<_>>().join("; ");
        let mut first = true;
        headers.retain(|header| !is_cookie(header) || std::mem::take(&mut first));
        if let Some(cookie) = headers.iter_mut().find(|header| is_cookie(header)) {
            cookie.value = cookies;
        }
        return;
    }
    name_headers_as_written(headers, &client.headers, &client.extensions).await;
}

/// Gives headers the names that they have in `came_with`, what came with the
/// client's request. This takes about 5 µs for 30 headers.
async fn name_headers_as_written(
    headers: &mut [HeaderRecord],
    sent: &HeaderMap,
    came_with: &http::Extensions,
) {
    // Boxed, or each future on the way of a request has a whole connection in
    // it, and the stack does not hold them.
    let head = Box::pin(head_as_written(sent, came_with)).await;
    let head = head.unwrap_or_default();
    let head = String::from_utf8_lossy(&head);
    let lines = head.lines().skip(1);
    let names = lines.filter_map(|line| Some(line.split_once(':')?.0));
    name_headers(headers, names);
}

/// Gives headers the names that they have among `names`, whatever their case.
fn name_headers<'a>(headers: &mut [HeaderRecord], names: impl Iterator<Item = &'a str>) {
    let mut names: Vec<&str> = names.collect();
    for header in headers {
        let same = |name: &&str| name.eq_ignore_ascii_case(&header.name);
        if let Some(at) = names.iter().position(same) {
            header.name = names.remove(at).to_string();
        }
    }
}

/// The head of a client's request in the case that it had. hyper keeps the case
/// to itself, for the place where it writes the request: so it writes it here,
/// to nobody.
async fn head_as_written(sent: &HeaderMap, came_with: &http::Extensions) -> Option<Vec<u8>> {
    let mut request = Request::new(http_body_util::Empty::<Bytes>::new());
    request.headers_mut().clone_from(sent);
    request.extensions_mut().clone_from(came_with);
    let (near, mut far) = tokio::io::duplex(64 * 1024);
    let (mut sender, connection) = hyper::client::conn::http1::Builder::new()
        .preserve_header_case(true)
        .handshake(TokioIo::new(near))
        .await
        .ok()?;
    let write = async { tokio::join!(connection, sender.send_request(request)) };
    let read = async {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            if !matches!(
                tokio::io::AsyncReadExt::read_buf(&mut far, &mut head).await,
                Ok(1..)
            ) {
                return None;
            }
        }
        Some(head)
    };
    tokio::select! {
        head = read => head,
        _ = write => None,
    }
}

/// What a client's request comes with where its headers have these names. hyper
/// makes that of what it reads alone: so it reads them here, from nobody.
async fn extensions_that_name(headers: &[HeaderRecord]) -> Option<http::Extensions> {
    let mut head = b"GET / HTTP/1.1\r\n".to_vec();
    for HeaderRecord { name, .. } in headers {
        // The relay sends neither of the two, and hyper acts on both.
        let of_connection = ["transfer-encoding", "upgrade"];
        let of_connection = of_connection.iter().any(|it| name.eq_ignore_ascii_case(it));
        if of_connection || HeaderName::from_bytes(name.as_bytes()).is_err() {
            continue;
        }
        head.extend_from_slice(name.as_bytes());
        // A number, which a length has to be.
        head.extend_from_slice(b": 0\r\n");
    }
    head.extend_from_slice(b"\r\n");
    let (near, mut far) = tokio::io::duplex(64 * 1024);
    let named = Mutex::new(None);
    let service = service_fn(|request: Request<Incoming>| {
        *named.lock().unwrap_or_else(|error| error.into_inner()) =
            Some(request.into_parts().0.extensions);
        std::future::ready(Err::<Response<Body>, _>(std::fmt::Error))
    });
    let read = hyper::server::conn::http1::Builder::new()
        .preserve_header_case(true)
        .max_headers(headers.len() + 1)
        .serve_connection(TokioIo::new(near), service);
    let write = tokio::io::AsyncWriteExt::write_all(&mut far, &head);
    let _ = tokio::join!(read, write);
    named
        .into_inner()
        .unwrap_or_else(|error| error.into_inner())
}

/// A held response, framed the way the editor shows it. As with held requests,
/// the body is already de-chunked, so a chunked response is described by its
/// length instead — the editor refuses to forward a message that says chunked.
/// An empty body gets no length: a HEAD answer's Content-Length describes the
/// representation, and the proxy frames whatever it sends anyway.
fn editable_response_from_parts(
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
) -> EditableResponse {
    let mut editable = EditableResponse::from_status_headers_body(status.as_u16(), headers, body);
    let plain_chunked_transfer = transfer_encoding_tokens(headers)
        .map(|codings| codings.len() == 1 && codings[0].eq_ignore_ascii_case("chunked"))
        .unwrap_or(false);
    if plain_chunked_transfer {
        editable.headers.retain(|header| {
            !header.name.eq_ignore_ascii_case(TRANSFER_ENCODING.as_str())
                && !header.name.eq_ignore_ascii_case(CONTENT_LENGTH.as_str())
        });
        let len = editable.body_bytes().len();
        if len > 0 {
            editable.headers.push(HeaderRecord {
                name: CONTENT_LENGTH.as_str().to_string(),
                value: len.to_string(),
            });
        }
    }
    editable
}

fn is_raw_request_body_utf8(body: &[u8]) -> bool {
    std::str::from_utf8(body).is_ok() && !body.contains(&0)
}

fn header_map_from_records(headers: &[HeaderRecord]) -> HeaderMap {
    // Used to reconstruct outbound REQUEST headers (Replay, intercept-forward,
    // upstream proxy, etc.). Per RFC 7230 §3.2.2 and RFC 6265 §5.4, browsers
    // MUST send a single `Cookie:` header with `; ` separated pairs. Some
    // upstream servers reject requests with multiple `Cookie:` headers (502
    // upstream connect failure observed on hyper/h1 frame parsing). Consolidate
    // all Cookie values into one header to match real browser behaviour.
    //
    // Note: this function is REQUEST-side only. `Set-Cookie` (response) must
    // never be merged — those use the dedicated response path.
    let mut map = HeaderMap::new();
    for header in headers {
        let Ok(name) = HeaderName::from_bytes(header.name.as_bytes()) else {
            continue;
        };
        if name == COOKIE {
            let value = header.value.trim();
            let joined = match map.get(COOKIE) {
                _ if value.is_empty() => continue,
                Some(first) => [first.as_bytes(), b"; ", value.as_bytes()].concat(),
                None => value.into(),
            };
            if let Ok(joined) = HeaderValue::from_bytes(&joined) {
                map.insert(COOKIE, joined);
            }
            continue;
        }
        if let Ok(value) = HeaderValue::from_str(&header.value) {
            map.append(name, value);
        }
    }
    map
}

/// Rebuilds a `HeaderMap` without merging or trimming `Cookie:` headers. The
/// spaces around a value, which an edit keeps, are no part of it in HTTP/2.
/// Used for originated requests (Replay/Fuzzer/Sequence/Templates) and edited
/// response intercepts so deliberately repeated or empty headers are preserved.
fn verbatim_header_map_from_records(headers: &[HeaderRecord]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for header in headers {
        let Ok(name) = HeaderName::from_bytes(header.name.as_bytes()) else {
            continue;
        };
        if let Ok(value) = HeaderValue::from_str(header.value.trim_matches([' ', '\t'])) {
            map.append(name, value);
        }
    }
    map
}

/// No `HeaderRecord` says a byte that is not UTF-8. A value that is still the
/// one that `came` goes on as that, as in an edited request (`as_written::head`).
fn keep_bytes_that_came(headers: &mut HeaderMap, came: &HeaderMap) {
    let mut came: Vec<_> = came.iter().collect();
    for (name, value) in headers.iter_mut() {
        let is_it = |(its, raw): &(&HeaderName, &HeaderValue)| {
            *its == name && String::from_utf8_lossy(raw.as_bytes()).as_bytes() == value.as_bytes()
        };
        if let Some(at) = came.iter().position(is_it) {
            value.clone_from(came.remove(at).1);
        }
    }
}

/// Consolidates split HTTP/2 `cookie` header fields per RFC 9113 §8.2.3 when
/// forwarding a raw proxied `HeaderMap` to an upstream without touching any
/// other header's raw bytes (preserving non-UTF-8 `obs-text` values).
/// A client's words to the proxy itself. The origin never receives them, so a
/// request that is kept with them is not the request the origin saw: sent
/// again from Replay, it gave the origin a `Proxy-Authorization`.
const FOR_THE_PROXY_ITSELF: [&str; 2] = ["proxy-connection", "proxy-authorization"];

fn is_for_the_proxy_itself(name: &str) -> bool {
    FOR_THE_PROXY_ITSELF
        .iter()
        .any(|header| name.eq_ignore_ascii_case(header))
}

/// The headers kept with a proxied request that nothing edited: what the
/// client wrote, as `editable_request_from_parts` keeps an edited one. The
/// body of a chunked request was read out of its chunks, so the row carries
/// its length, as the origin's copy does; kept as `Transfer-Encoding: chunked`
/// the row, sent again as it is written, would name chunks it does not have.
fn settle_raw_request_headers(
    mut headers: HeaderMap,
    body_len: Option<usize>,
    authority: &str,
) -> HeaderMap {
    for name in FOR_THE_PROXY_ITSELF {
        take_out_header(&mut headers, &HeaderName::from_static(name));
    }
    let plain_chunked = transfer_encoding_tokens(&headers)
        .map(|codings| codings.len() == 1 && codings[0].eq_ignore_ascii_case("chunked"))
        .unwrap_or(false);
    if let Some(body_len) = body_len.filter(|_| plain_chunked) {
        take_out_header(&mut headers, &TRANSFER_ENCODING);
        take_out_header(&mut headers, &CONTENT_LENGTH);
        headers.insert(CONTENT_LENGTH, HeaderValue::from(body_len));
    }
    with_host(headers, authority)
}

/// Adds the `Host` that a request left out.
fn with_host(headers: HeaderMap, authority: &str) -> HeaderMap {
    let host = HeaderValue::from_str(authority).ok();
    let Some(host) = host.filter(|host| !host.is_empty() && !headers.contains_key(HOST)) else {
        return headers;
    };
    // First, where the editable form puts it.
    let mut with_host = HeaderMap::with_capacity(headers.len() + 1);
    with_host.insert(HOST, host);
    with_host.extend(headers);
    with_host
}

/// The HTTP client puts in a `Host` that is missing, as where a rule took it
/// out. It is put in here, so that the row has it too.
fn with_the_clients_host(
    headers: HeaderMap,
    request: &EditableRequest,
    as_written: Option<&AsWritten>,
) -> HeaderMap {
    match as_written {
        Some(_) => headers,
        None => with_host(headers, &request.host),
    }
}

fn normalize_h2_cookie_headers_if_needed(
    mut headers: HeaderMap,
    version: Option<Version>,
) -> HeaderMap {
    if version != Some(Version::HTTP_2) || headers.get_all(COOKIE).iter().count() <= 1 {
        return headers;
    }
    let mut joined = Vec::new();
    for value in headers.get_all(COOKIE) {
        let trimmed = value.as_bytes().trim_ascii();
        if !trimmed.is_empty() {
            if !joined.is_empty() {
                joined.extend_from_slice(b"; ");
            }
            joined.extend_from_slice(trimmed);
        }
    }
    match HeaderValue::from_bytes(&joined) {
        Ok(value) if !joined.is_empty() => drop(headers.insert(COOKIE, value)),
        _ => take_out_header(&mut headers, &COOKIE),
    }
    headers
}

/// Answers and lists a request that Intercept or a rule changed into one that
/// must not be sent, or cannot be.
async fn refuse_mutated_request(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    peer_ip: std::net::IpAddr,
    request: &EditableRequest,
    as_written: bool,
    mut notes: Vec<String>,
    request_http_version: Version,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
) -> Option<Response<Body>> {
    let refused = check_post_mutation_guards(state, session, peer_ip, request, as_written);
    let (status, message) = refused.await?;
    let identity = RejectedRequestIdentity::of_editable(request);
    let headers = header_map_from_records(&request.headers);
    let version = Some(request_http_version);
    let context = "changed request";
    // One that is wrong in itself is the operator's own, and listed each time,
    // with the rules that made it.
    let refused = if status == StatusCode::BAD_REQUEST {
        notes.push(format!("Proxy rejected request: {message}"));
        record_noted_http_rejection(
            state,
            session,
            identity,
            &headers,
            &request.body_bytes(),
            version,
            started_at,
            started,
            status,
            message,
            notes,
            context,
        )
        .await
    } else {
        refuse_http_once(
            state, session, identity, &headers, version, started_at, started, status, message,
            context,
        )
        .await
    };
    Some(refused)
}

async fn check_post_mutation_guards(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    peer_ip: std::net::IpAddr,
    forwarded_request: &EditableRequest,
    as_written: bool,
) -> Option<(StatusCode, String)> {
    let dialed_uri = match url_to_send_to(forwarded_request, None, as_written) {
        Ok(uri) => uri,
        Err(error) => {
            // Fail-closed: if the mutated request cannot form a valid dial
            // URI, refuse before dialing rather than bypassing the guards.
            let why = match url_of_its_server(forwarded_request, None) {
                Ok(_) => "no address can have this path: a space in it is written as %20".into(),
                Err(_) => error.to_string(),
            };
            return Some((StatusCode::BAD_REQUEST, why));
        }
    };
    if remote_client_is_refused(state, session, peer_ip, &dialed_uri).await {
        return Some((StatusCode::FORBIDDEN, REMOTE_GUARDED_MESSAGE.to_string()));
    }
    if let Some(proxy_addr) = own_proxy_listener_for(state, session, &dialed_uri).await {
        return Some((
            StatusCode::LOOP_DETECTED,
            format!(
                "Request targets Sniper's own proxy listener ({proxy_addr}); refusing to forward to avoid a proxy loop."
            ),
        ));
    }
    // Also check each `Host` header that differs from the dialed authority, so a
    // virtual-host rewrite cannot target a guarded listener.
    for host_hdr in forwarded_request
        .headers
        .iter()
        .filter(|h| h.name.eq_ignore_ascii_case("host"))
        .map(|h| h.value.trim())
        .filter(|h| !h.is_empty() && !h.eq_ignore_ascii_case(&forwarded_request.host))
    {
        if let Ok(host_uri) = Uri::builder()
            .scheme(forwarded_request.scheme.as_str())
            .authority(host_hdr)
            .path_and_query("/")
            .build()
        {
            if remote_client_is_refused(state, session, peer_ip, &host_uri).await {
                return Some((StatusCode::FORBIDDEN, REMOTE_GUARDED_MESSAGE.to_string()));
            }
            if let Some(proxy_addr) = own_proxy_listener_for(state, session, &host_uri).await {
                return Some((
                    StatusCode::LOOP_DETECTED,
                    format!(
                        "Request targets Sniper's own proxy listener ({proxy_addr}); refusing to forward to avoid a proxy loop."
                    ),
                ));
            }
        }
    }
    None
}

fn build_uri_from_request(
    request: &EditableRequest,
    authority_override: Option<&str>,
) -> Result<Uri> {
    let path = normalize_request_path(&request.path);
    if path == "*" {
        bail!("star-form request targets are not supported by replay send");
    }
    build_uri_with_path(request, authority_override, &path)
}

fn url_of_its_server(request: &EditableRequest, authority_override: Option<&str>) -> Result<Uri> {
    build_uri_with_path(request, authority_override, "/")
}

fn build_uri_with_path(
    request: &EditableRequest,
    authority_override: Option<&str>,
    path: &str,
) -> Result<Uri> {
    Uri::builder()
        .scheme(request.scheme.as_str())
        .authority(authority_override.unwrap_or(request.host.as_str()))
        .path_and_query(path)
        .build()
        .map_err(|error| anyhow!("failed to build upstream URI: {error}"))
}

/// The URL that a client is given for a request. No URL says some targets, and
/// what goes out `as_written` is not made of the URL: its server is enough.
fn url_to_send_to(
    request: &EditableRequest,
    authority_override: Option<&str>,
    as_written: bool,
) -> Result<Uri> {
    if as_written && !request.path.starts_with('/') {
        return url_of_its_server(request, authority_override);
    }
    build_uri_from_request(request, authority_override).or_else(|error| match as_written {
        true => url_of_its_server(request, authority_override),
        false => Err(error),
    })
}

fn replay_host_override(
    request_headers: &HeaderMap,
    outbound_uri_authority: Option<&str>,
    request_host: &str,
) -> Option<HeaderValue> {
    request_headers.get(HOST).cloned().or_else(|| {
        outbound_uri_authority
            .is_some()
            .then(|| HeaderValue::from_str(request_host).ok())
            .flatten()
    })
}

/// The `:authority` of a request whose client connects to one server, whatever
/// is named: its `Host`, as it is written. One that is no authority goes beside
/// that of the URL.
fn host_as_authority(client: &ProxyClient, host: Option<&HeaderValue>) -> Option<Authority> {
    let host = host.filter(|_| client.connects_to_one())?;
    host.to_str().ok()?.parse().ok()
}

/// Whether `host` has the name in the URL, whatever its port. One that
/// `with_host` made of `:authority` lacks the port if that did.
fn names_host_of(host: &HeaderValue, uri: &Uri) -> bool {
    let host = host.to_str().ok().and_then(|host| host.parse().ok());
    let both = host.as_ref().zip(uri.authority());
    both.is_some_and(|(host, url): (&Authority, _)| {
        authority_hosts_equivalent(host.host(), url.host())
    })
}

/// The `:authority` that an HTTP/2 client wrote, where it is that of `uri` with
/// the scheme's own port: grpc-go writes that, and a URL leaves it out. Not for
/// a request that an HTTP proxy is asked for in HTTP/1.1.
async fn authority_with_its_port(
    session: &SessionContext,
    request: &EditableRequest,
    headers: &HeaderMap,
    uri: &Uri,
) -> Option<Authority> {
    let written = headers
        .get(HOST)?
        .to_str()
        .ok()?
        .parse::<Authority>()
        .ok()?;
    let url = reqwest::Url::parse(&uri.to_string()).ok()?;
    let with_port = format!("{}:{}", url.host_str()?, url.port_or_known_default()?);
    if url.port().is_some() || written.as_str() != with_port {
        return None;
    }
    let proxy = session.runtime.upstream_proxy().await;
    let over = RelayedOver::for_client(Version::HTTP_2, request, &proxy);
    (over != RelayedOver::Http1).then_some(written)
}

/// Says which `:authority` went out where it is not `host`, which the client
/// wrote: it has the port of the URL, or none where that is the scheme's own.
fn authority_note(host: &HeaderValue, uri: &Uri) -> Option<String> {
    let url = reqwest::Url::parse(&uri.to_string()).ok()?;
    let sent = match url.port() {
        Some(port) => format!("{}:{port}", url.host_str()?),
        None => url.host_str()?.to_string(),
    };
    (host.as_bytes() != sent.as_bytes()).then(|| format!("Sent as :authority {sent}."))
}

/// Whether `host` names the server that the URL does, its default port aside.
fn host_is_authority_of(host: &HeaderValue, uri: &Uri) -> bool {
    let (Ok(host), Some(authority)) = (host.to_str(), uri.authority()) else {
        return false;
    };
    let default_port = match uri.scheme_str() {
        Some("https") => Some(443),
        Some("http") => Some(80),
        _ => None,
    };
    let normalize = |value: &str| -> String {
        let trimmed = value.trim();
        if let Ok(parsed) = trimmed.parse::<Authority>() {
            let host_part = parsed.host().to_ascii_lowercase();
            match parsed.port_u16() {
                Some(port) if Some(port) != default_port => format!("{host_part}:{port}"),
                _ => host_part,
            }
        } else {
            trimmed.to_ascii_lowercase()
        }
    };
    normalize(host) == normalize(authority.as_str())
}

fn normalize_request_path(path: &str) -> String {
    if path.trim().is_empty() {
        "/".to_string()
    } else if path == "*" {
        "*".to_string()
    } else if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    }
}

fn synthetic_error_response(
    status: StatusCode,
    message: &str,
    state: &Arc<AppState>,
) -> (Response<Body>, MessageRecord) {
    synthetic_error_response_for_method(status, message, state, "GET")
}

fn synthetic_error_response_for_method(
    status: StatusCode,
    message: &str,
    state: &Arc<AppState>,
    request_method: &str,
) -> (Response<Body>, MessageRecord) {
    let response = text_response_for_method(status, message, request_method);
    let capture_body =
        local_response_wire_body(status, request_method, message.as_bytes().to_vec());
    let capture = MessageRecord::from_headers_and_body(
        response.headers(),
        capture_body.as_ref(),
        state.config.body_preview_bytes,
    );
    (response, capture)
}

/// Stands in the row of an answer that could not be read, before what the
/// server sent. What stands before it is Sniper's own.
pub(crate) const WHAT_CAME: &str = "\n\nThe server sent:\n\n";

/// What a server sent, and whether that is all of it.
type Came = (Vec<u8>, bool);

/// What a server sent, where no answer could be made of it.
fn what_came(
    sent: &std::result::Result<reqwest::Response, reqwest::Error>,
    as_written: Option<&AsWritten>,
) -> Option<Came> {
    let error = sent.as_ref().err()?;
    let came = match as_written {
        Some(as_written) => as_written.answer_began(),
        None => error.answer_began(),
    };
    Some((came?, false))
}

/// How an answer began, as it came: the 1xx before it, its head, and what came
/// with that.
#[derive(Clone)]
struct Began(Vec<u8>);

/// Kept with the answer before its body is read: its connection goes to another
/// request after that.
fn keep_how_it_began(
    sent: &mut std::result::Result<reqwest::Response, reqwest::Error>,
    as_written: Option<&AsWritten>,
) {
    let Ok(response) = sent else { return };
    let began = match as_written {
        Some(as_written) => as_written.answer_began(),
        None => response.answer_began(),
    };
    if let Some(began) = began {
        // Words with a letter beyond ASCII are read as none.
        let reason = response.extensions().get::<ReasonPhrase>();
        if reason.is_some_and(|it| it.as_bytes().is_empty()) {
            let (heads, _) = interim_heads(&began);
            let head = &began[heads.concat().len()..];
            let line = head.split(|it| *it == b'\n').next().unwrap_or_default();
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let words = line.splitn(3, |it| *it == b' ').nth(2).unwrap_or_default();
            if let Ok(reason) = ReasonPhrase::try_from(words) {
                response.extensions_mut().insert(reason);
            }
        }
        response.extensions_mut().insert(Began(began));
    }
}

/// The heads of the 1xx before an answer, and where the head of the answer ends.
fn interim_heads(began: &[u8]) -> (Vec<&[u8]>, usize) {
    let (mut heads, mut at) = (Vec::new(), 0);
    loop {
        let rest = &began[at..];
        // Line feeds alone end one too.
        let blank = |at: usize| {
            let ends = [&b"\n\n"[..], b"\n\r\n"];
            let end = ends.iter().find(|end| rest[at..].starts_with(end))?;
            Some(at + end.len())
        };
        let head = &rest[..(0..rest.len()).find_map(blank).unwrap_or(rest.len())];
        at += head.len();
        // A 101 is an answer.
        let code = head.get(9..12).unwrap_or_default();
        if !head.starts_with(b"HTTP/1.") || !code.starts_with(b"1") || code == b"101" {
            return (heads, at);
        }
        heads.push(head);
    }
}

/// Says that a 1xx came, which goes no further than Sniper. The links of a 103
/// are what a page loads next.
fn interim_notes(response: &reqwest::Response, request: &MessageRecord) -> Vec<String> {
    let Some(Began(began)) = response.extensions().get() else {
        return Vec::new();
    };
    let mut notes = Vec::new();
    for head in interim_heads(began).0 {
        let head = String::from_utf8_lossy(head);
        let mut lines = head.lines();
        let status = lines.next().and_then(|line| line.split_once(' '));
        let status = status.map_or("", |(_, status)| status.trim());
        // Who asks for it gets one from Sniper.
        if status.starts_with("100") && request.header_value("expect").is_some() {
            continue;
        }
        let links: Vec<&str> = lines
            .filter_map(|line| line.split_once(':'))
            .filter(|(name, _)| name.eq_ignore_ascii_case("link"))
            .map(|(_, link)| link.trim())
            .collect();
        let mut note = format!("{status} came before the answer, and Sniper did not pass it on.");
        if !links.is_empty() {
            note += &format!(" Link: {}", links.join(", "));
        }
        if !notes.contains(&note) {
            notes.push(note);
        }
    }
    notes
}

/// What the server sent of an answer that Sniper refuses: its head, and of its
/// body what comes within a moment. `read` was read before.
async fn what_was_refused(mut response: reqwest::Response, read: Bytes) -> Option<Came> {
    let Began(mut came) = response.extensions_mut().remove()?;
    let head = interim_heads(&came).1;
    came.truncate(head);
    came.extend(read);
    // hyper goes by the coding, and takes no notice of the length.
    let length = response.headers().get(CONTENT_LENGTH);
    let length = length.and_then(|length| length.to_str().ok()?.parse().ok());
    let end = head + length.unwrap_or(usize::MAX).min(16 * 1024);
    let mut ended = false;
    let rest = async {
        while came.len() < end {
            let part = response.chunk().await;
            ended = matches!(part, Ok(None));
            let Ok(Some(part)) = part else { break };
            came.extend(part);
        }
    };
    // The client waits for its 502, and the body may have no end.
    let _ = tokio::time::timeout(Duration::from_millis(500), rest).await;
    let whole = ended || length.is_some_and(|length| came.len() - head >= length);
    came.truncate(end);
    Some((came, whole))
}

/// Puts what the server sent under Sniper's own answer, in the row alone. The
/// client does not get it: a page could read a cookie there that is kept from
/// scripts.
fn add_what_came(record: &mut TransactionRecord, came: Option<Came>) {
    if let (Some(response), Some((came, whole))) = (&mut record.response, came) {
        response.body_preview += &[WHAT_CAME, &String::from_utf8_lossy(&came)].concat();
        response.body_size = response.body_preview.len();
        response.preview_truncated |= !whole;
    }
}

struct DroppedExchange {
    record: TransactionRecord,
    response: Response<Body>,
}

fn build_dropped_transaction(
    state: &AppState,
    request: EditableRequest,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    note: &str,
    request_http_version: Option<Version>,
) -> DroppedExchange {
    let request_headers = header_map_from_records(&request.headers);
    let request_capture = MessageRecord::from_headers_and_body(
        &request_headers,
        &request.body_bytes(),
        state.config.body_preview_bytes,
    );
    let request_method = request.method.clone();
    let response = text_response_for_method(StatusCode::FORBIDDEN, note, &request_method);
    let capture_body = local_response_wire_body(
        StatusCode::FORBIDDEN,
        &request_method,
        note.as_bytes().to_vec(),
    );
    let response_capture = MessageRecord::from_headers_and_body(
        response.headers(),
        capture_body.as_ref(),
        state.config.body_preview_bytes,
    );
    DroppedExchange {
        record: with_record_http_versions(
            TransactionRecord::http(
                started_at,
                request.method,
                request.scheme,
                request.host,
                normalize_request_path(&request.path),
                Some(StatusCode::FORBIDDEN.as_u16()),
                started.elapsed().as_millis() as u64,
                request_capture,
                Some(response_capture),
                vec![note.to_string()],
                None,
                None,
            ),
            request_http_version,
            Some(Version::HTTP_11),
        ),
        response,
    }
}

fn is_websocket_upgrade_headers(headers: &HeaderMap) -> bool {
    header_values_contain_token(headers, UPGRADE, "websocket")
        && header_values_contain_token(headers, CONNECTION, "upgrade")
}

fn websocket_upgrade_validation_error(
    method: &Method,
    headers: &HeaderMap,
) -> Option<&'static str> {
    if method != Method::GET {
        return Some("WebSocket upgrade requests must use GET");
    }
    if headers.contains_key(TRANSFER_ENCODING) {
        return Some("WebSocket upgrade requests must not include a request body");
    }
    if headers.get_all(CONTENT_LENGTH).iter().any(|value| {
        value
            .to_str()
            .map(|value| value.trim() != "0")
            .unwrap_or(true)
    }) {
        return Some("WebSocket upgrade requests must not include a request body");
    }

    let key = match single_header_value(headers, SEC_WEBSOCKET_KEY) {
        Some(key) => key,
        None => return Some("missing or invalid Sec-WebSocket-Key"),
    };
    let decoded_key = match STANDARD.decode(key.as_bytes()) {
        Ok(decoded_key) => decoded_key,
        Err(_) => return Some("invalid Sec-WebSocket-Key"),
    };
    if decoded_key.len() != 16 {
        return Some("invalid Sec-WebSocket-Key");
    }

    let version = single_header_value(headers, SEC_WEBSOCKET_VERSION).map(str::trim);
    if version != Some("13") {
        return Some("unsupported Sec-WebSocket-Version");
    }

    None
}

fn single_header_value(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    Some(first)
}

fn websocket_upgrade_validation_error_for_editable(
    request: &EditableRequest,
    headers: &HeaderMap,
) -> Option<&'static str> {
    if !request.method.eq_ignore_ascii_case("GET") {
        return Some("WebSocket upgrade requests must use GET");
    }
    if !request.body_bytes().is_empty() {
        return Some("WebSocket upgrade requests must not include a request body");
    }
    websocket_upgrade_validation_error(&Method::GET, headers)
}

fn header_values_contain_token(headers: &HeaderMap, name: HeaderName, token: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| {
            value
                .split(',')
                .any(|part| part.trim().eq_ignore_ascii_case(token))
        })
}

pub(crate) fn is_websocket_upgrade_editable(request: &EditableRequest) -> bool {
    let headers = header_map_from_records(&request.headers);
    is_websocket_upgrade_headers(&headers)
}

/// How long a server gets to speak behind its 101. Many look at the cookie and
/// at the origin only there, some after a first message, and hang up on who may not.
const LISTENS_FOR: Duration = Duration::from_secs(1);
/// The most that is kept of its messages. All handshakes keep as much, or the beginnings
/// of one message would be different texts.
const MOST_HEARD: usize = 1 << 20;
/// Stands between two of them. JSON has no such sign in a text.
pub(crate) const NEXT_MESSAGE: &str = "\n\u{1e}";
/// How the note of a row begins whose WebSocket the server hung up on. The code
/// and the reason of a close frame stand behind it.
pub(crate) const HUNG_UP: &str = "The server closed the WebSocket at once";

/// What a server says by itself behind its 101.
#[derive(Default)]
struct Spoken {
    /// Its messages, whether the first has ended, and whether some of that was not kept.
    kept: Vec<u8>,
    is_over: bool,
    is_cut: bool,
    /// Where the last whole one ends, and whether there was room for all so far.
    whole: usize,
    is_full: bool,
    hung_up: Option<String>,
    /// What is still to come of a frame of data, and whether it ends a message.
    left: usize,
    is_last: bool,
}

impl Spoken {
    fn keep(&mut self, came: &[u8]) {
        let room = MOST_HEARD - self.kept.len();
        self.kept.extend_from_slice(&came[..came.len().min(room)]);
        self.is_full |= came.len() > room;
    }

    /// The first message, as much of it as there is, and the whole ones behind it.
    fn messages(&self) -> &[u8] {
        match self.is_over && !self.is_cut {
            true => &self.kept[..self.whole],
            false => &self.kept,
        }
    }

    /// Takes the frames that have come out of `read`.
    fn hear(&mut self, read: &mut Vec<u8>) {
        use tokio_tungstenite::tungstenite::protocol::frame::{
            coding::{Control, OpCode},
            FrameHeader,
        };
        while self.hung_up.is_none() {
            let came = read.len().min(self.left);
            self.keep(&read[..came]);
            read.drain(..came);
            self.left -= came;
            if self.left > 0 {
                return;
            }
            if self.is_last {
                if !self.is_over {
                    (self.is_over, self.is_cut) = (true, self.is_full);
                }
                if !self.is_full {
                    self.whole = self.kept.len();
                }
            }
            let mut rest = std::io::Cursor::new(&*read);
            let Ok(Some((head, length))) = FrameHeader::parse(&mut rest) else {
                return;
            };
            let from = rest.position() as usize;
            let length = usize::try_from(length).unwrap_or(usize::MAX);
            if let OpCode::Data(_) = head.opcode {
                read.drain(..from);
                if self.is_last {
                    self.keep(NEXT_MESSAGE.as_bytes());
                }
                (self.left, self.is_last) = (length, head.is_final);
                continue;
            }
            let end = from.saturating_add(length);
            let Some(payload) = read.get(from..end) else {
                return;
            };
            if head.opcode == OpCode::Control(Control::Close) {
                let code = payload.first_chunk().map(|code| u16::from_be_bytes(*code));
                let why = String::from_utf8_lossy(payload.get(2..).unwrap_or_default());
                let said = code.map_or(String::new(), |code| format!(": {code} {why}"));
                self.hung_up = Some(said.trim_end().to_string());
            }
            read.drain(..end);
        }
    }
}

/// Listens to a WebSocket that has just opened. Nothing is written, no answer to
/// a ping either.
async fn listen(mut opened: ConnectedWebSocket) -> Spoken {
    use tokio::{io::AsyncReadExt as _, time::Instant};
    let until = Instant::now() + LISTENS_FOR;
    let mut heard = Spoken::default();
    loop {
        heard.hear(&mut opened.read);
        if heard.hung_up.is_some() || Instant::now() >= until {
            return heard;
        }
        let more = opened.stream.read_buf(&mut opened.read);
        match tokio::time::timeout_at(until, more).await {
            Err(_) => return heard,
            Ok(Ok(0) | Err(_)) => {
                heard.hung_up = Some(String::new());
                return heard;
            }
            Ok(Ok(_)) => {}
        }
    }
}

/// Sends the handshake of a WebSocket as Replay sends a request, with the same
/// guards, and no frame. Its row has what the server answered, and what it said
/// by itself then.
pub(crate) async fn send_handshake(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    request: EditableRequest,
    sent_from: SentFrom,
    note: &str,
) -> std::result::Result<TransactionRecord, ReplaySendError> {
    let refused = ReplaySendError::without_record;
    let (started_at, started) = (Utc::now(), Instant::now());
    let preview = state.config.body_preview_bytes;
    let asked = destination(&request);
    let applied = apply_request_match_replace(session, sent_from.used_in(), request, None, preview);
    let (request, mut notes, original, color) = applied
        .await
        .map_err(|it| refused(anyhow!(it.answer.is_no_answer())))?;
    if destination(&request) != asked {
        return Err(refused(anyhow!(NAMED_BY_A_RULE)));
    }
    let mut by = WrittenBy::Person;
    if sent_from.is_bound() {
        by = WrittenBy::Agent;
        let going = (&request, None);
        let checked = check_agent_target(state, session, true, going, &request).await;
        checked.map_err(refused)?;
    }
    let proxy = session.runtime.upstream_proxy().await;
    let host = crate::scope::host_without_port(&request.host);
    check_scope(&proxy, host, None, &request).map_err(|refusal| refused(refusal.into()))?;
    let read = check_read_one_way(&proxy, &request, None, by, true).await;
    read.map_err(refused)?;
    let url = websocket_url(&request).map_err(refused)?;
    let (url, target) = websocket_server_and_path(&url).map_err(refused)?;

    notes.push(note.to_string());
    let mut handshake = request.headers.clone();
    // A key is for one connection.
    handshake.retain(|it| !(it.name.trim()).eq_ignore_ascii_case("sec-websocket-key"));
    notes.extend(as_written::settle_upgrade(&mut handshake, &request.host));
    let sent = header_map_from_records(&handshake);
    let mut sent = MessageRecord::from_headers_and_body(&sent, &[], preview);
    sent.headers.clone_from(&handshake);
    let path = normalize_request_path(&request.path);
    let version = Some(Version::HTTP_11);
    let mut meta =
        ExchangeMeta::from_request(&request, path, started_at, started, sent, original, version);
    let opened = open_upstream_websocket(
        &url,
        target,
        (&handshake, &[]),
        &HeaderMap::new(),
        session.runtime.upstream_insecure().await,
        &proxy,
        websocket_name_at_address(&url, &handshake).as_deref(),
    )
    .await;
    if !matches!(opened, Err(UpstreamWebSocketConnectError::Other(_))) {
        notes.extend(led_tunnel_note(session, &request.scheme, &request.host).await);
    }
    let (status, headers, body, is_whole) = match opened {
        Ok(it) => {
            let headers = it.upstream_headers.clone();
            let from = Instant::now();
            let heard = listen(it).await;
            // The row has the time of the answer.
            meta.started += from.elapsed();
            let said = Bytes::copy_from_slice(heard.messages());
            if !said.is_empty() {
                let next = NEXT_MESSAGE.as_bytes();
                let more = said.windows(next.len()).filter(|it| *it == next).count();
                notes.push(match more {
                    0 => "The body is the first message of the server.".to_string(),
                    _ => format!("The body is the first {} messages of the server.", more + 1),
                });
            }
            notes.extend(heard.hung_up.map(|why| format!("{HUNG_UP}{why}.")));
            let is_whole = heard.is_over && !heard.is_cut || said.is_empty();
            let status = StatusCode::SWITCHING_PROTOCOLS;
            (status, headers, said, is_whole)
        }
        Err(UpstreamWebSocketConnectError::Http {
            status,
            headers,
            body,
            cut,
            ..
        }) => (status, headers, body, cut.is_none()),
        Err(error) => {
            let why = format!("WebSocket connect failed: {}", error.why(true));
            notes.push(why.clone());
            let status = StatusCode::BAD_GATEWAY;
            let (_, mut record, _, _) =
                meta.into_synthetic_error(state, status, why.clone(), notes, None, None);
            store_sent_record(state, session, &mut record).await;
            return Err(ReplaySendError::with_record(why, record));
        }
    };
    let (answer, flaw) = MessageRecord::from_answer(&headers, &body, body.len(), preview, is_whole);
    notes.extend(flaw);
    let record = meta.into_record(status, Some(answer), notes, None, Version::HTTP_11, None);
    let mut record = with_auto_color(record, color);
    store_sent_record(state, session, &mut record).await;
    Ok(record)
}

fn websocket_upgrade_transaction_note(capture_enabled: bool) -> &'static str {
    if capture_enabled {
        "WebSocket upgrade proxied and mirrored into WebSockets history."
    } else {
        "WebSocket upgrade proxied; WebSocket capture is disabled."
    }
}

pub(crate) struct ConnectedWebSocket {
    stream: MaybeTlsStream<tokio::net::TcpStream>,
    /// What came with the head of the answer.
    read: Vec<u8>,
    upstream_headers: HeaderMap,
}

impl ConnectedWebSocket {
    /// Its frames, where nobody else answers a ping.
    pub(crate) async fn websocket(self) -> WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>> {
        let config = Some(crate::ws_pings::frames_config());
        WebSocketStream::from_partially_read(self.stream, self.read, Role::Client, config).await
    }
}

pub(crate) enum UpstreamWebSocketConnectError {
    Http {
        status: StatusCode,
        /// The status with the server's own words for it.
        line: String,
        headers: HeaderMap,
        body: Bytes,
        /// Why the body did not come in full.
        cut: Option<anyhow::Error>,
    },
    /// The connection was there. The server wrote something else, which begins
    /// with this line, or nothing.
    Unreadable(anyhow::Error, String),
    /// There was no connection.
    Other(anyhow::Error),
}

impl UpstreamWebSocketConnectError {
    /// Why it did not open. `quoted` is with what the server wrote, which the
    /// event log must not have.
    pub(crate) fn why(&self, quoted: bool) -> String {
        match self {
            Self::Http { line, .. } if quoted => format!("the server answered {line}"),
            Self::Http { status, .. } => format!("the server answered {status}"),
            Self::Unreadable(error, line) if quoted && !line.is_empty() => {
                format!("{error:#}. The server answered {line:?}")
            }
            Self::Unreadable(error, _) | Self::Other(error) => {
                format!("{error:#}{}", tls_hint(error.as_ref()))
            }
        }
    }

    /// `row` is the one in HTTP, which a WebSocket of Replay has not.
    pub(crate) async fn log(
        &self,
        session: &SessionContext,
        source: &str,
        url: &str,
        row: Option<Uuid>,
    ) {
        let title = "WebSocket connect failed";
        let message = format!("{}, for {}", self.why(false), target_for_the_log(url));
        let (log, level) = (&session.event_log, EventLevel::Warn);
        match row {
            Some(id) => {
                let about = ("history", id);
                log.push_about(level, source, title, message, about).await
            }
            None => log.push(level, source, title, message).await,
        };
    }
}

/// The first line of what a server wrote, as far as a note shows it.
fn first_line(read: &[u8]) -> String {
    let line = read.split(|byte| b"\r\n".contains(byte)).next();
    let line = String::from_utf8_lossy(line.unwrap_or_default());
    line.chars().take(200).collect()
}

async fn connect_upstream_websocket(
    request: &EditableRequest,
    handshake: (&[HeaderRecord], &[usize]),
    came: &HeaderMap,
    upstream_insecure: bool,
    proxy: &crate::upstream_proxy::UpstreamProxy,
    tls_name: Option<&str>,
) -> std::result::Result<ConnectedWebSocket, UpstreamWebSocketConnectError> {
    let failed = UpstreamWebSocketConnectError::Other;
    let url = websocket_url(request).map_err(failed)?;
    let (url, path) = websocket_server_and_path(&url).map_err(failed)?;
    open_upstream_websocket(
        &url,
        path,
        handshake,
        came,
        upstream_insecure,
        proxy,
        tls_name,
    )
    .await
}

/// The server of a WebSocket, and the path that its request line takes as it is
/// written: no `Uri` holds one with a blank.
pub(crate) fn websocket_server_and_path(url: &str) -> Result<(Uri, &str)> {
    let host = url.find("://").map_or(0, |at| at + 3);
    let end = url[host..].find('/').map_or(url.len(), |at| host + at);
    let (server, path) = url.split_at(end);
    if path.contains(char::is_control) {
        bail!("the path has a control character");
    }
    Ok((server.parse()?, if path.is_empty() { "/" } else { path }))
}

/// Connects and upgrades, for the relay and for a WebSocket Replay. Not by
/// tungstenite's own handshake: that drops the connection of a refused upgrade
/// with what is left of the body, takes `Connection: Upgrade` alone, and writes
/// headers of its own. The `handshake` goes out as it is, with the places that
/// `as_written::head` takes, and `came` is what a client sent of it. `tls_name`
/// is the name to ask for in TLS, when that is not the host to connect to.
pub(crate) async fn open_upstream_websocket(
    url: &Uri,
    path: &str,
    (handshake, unspaced): (&[HeaderRecord], &[usize]),
    came: &HeaderMap,
    upstream_insecure: bool,
    proxy: &crate::upstream_proxy::UpstreamProxy,
    tls_name: Option<&str>,
) -> std::result::Result<ConnectedWebSocket, UpstreamWebSocketConnectError> {
    let host = url
        .host()
        .ok_or_else(|| UpstreamWebSocketConnectError::Other(anyhow!("Missing WebSocket host")))?
        .to_string();
    let secure = url.scheme_str() == Some("wss");
    let port = url.port_u16().unwrap_or(if secure { 443 } else { 80 });
    let of = |name: &'static str| {
        let headers = handshake.iter();
        let named = headers.filter(move |it| it.name.trim().eq_ignore_ascii_case(name));
        named.map(|header| header.value.trim())
    };
    let key = of("sec-websocket-key").next().unwrap_or_default();
    let offered_protocols = of("sec-websocket-protocol").collect::<Vec<_>>().join(",");
    for named in of("host") {
        proxy
            .check_asked_name(crate::scope::host_without_port(named))
            .map_err(|refusal| UpstreamWebSocketConnectError::Other(refusal.into()))?;
    }
    let stream = proxy
        .connect(&host, port)
        .await
        .map_err(UpstreamWebSocketConnectError::Other)?;
    let mut read = BytesMut::new();
    let handshake = async {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let line = format!("GET {path} HTTP/1.1");
        let mut head = as_written::head(&line, handshake, unspaced, came);
        head.extend_from_slice(b"\r\n");
        let mut stream = if secure {
            let name = tls_name.unwrap_or(host.trim_matches(['[', ']'])).to_owned();
            let name = rustls::pki_types::ServerName::try_from(name)?;
            let config = crate::ws_tls::client_config(upstream_insecure);
            let connector = tokio_rustls::TlsConnector::from(config);
            let stream = connector.connect(name, stream).await;
            MaybeTlsStream::Rustls(stream.context("TLS handshake failed")?)
        } else {
            MaybeTlsStream::Plain(stream)
        };
        stream.write_all(&head).await?;
        stream.flush().await?;
        loop {
            if stream.read_buf(&mut read).await? == 0 {
                bail!("the server closed the connection");
            }
            // Its chain says the same thing three times.
            let parsed = HandshakeResponse::try_parse(&read).map_err(|error| anyhow!("{error}"))?;
            if let Some((head, response)) = parsed {
                return Ok((stream, response, head));
            }
            if read.len() > MAX_WEBSOCKET_HANDSHAKE_HEAD_BYTES {
                bail!("the response head exceeds {MAX_WEBSOCKET_HANDSHAKE_HEAD_BYTES} bytes");
            }
        }
    };
    let answered = tokio::time::timeout(WEBSOCKET_HANDSHAKE_TIMEOUT, handshake)
        .await
        .unwrap_or_else(|_| Err(anyhow!("upstream WebSocket handshake timed out")));
    let line = first_line(&read);
    let (stream, response, head) = match answered {
        Ok(answered) => answered,
        Err(error) => return Err(UpstreamWebSocketConnectError::Unreadable(error, line)),
    };
    let read = read.split_off(head);

    let status = response.status();
    let headers = response.headers().clone();
    if status != StatusCode::SWITCHING_PROTOCOLS {
        let (body, cut) = if response_must_not_include_body(status, "GET") {
            (Bytes::new(), None)
        } else {
            read_refused_upgrade_body(
                tokio::io::AsyncReadExt::chain(std::io::Cursor::new(read), stream),
                &headers,
                WEBSOCKET_HANDSHAKE_TIMEOUT,
            )
            .await
        };
        let said = line.split_once(' ').map_or("", |(_version, said)| said);
        return Err(UpstreamWebSocketConnectError::Http {
            status,
            // `403 ` has none.
            line: match said.trim_end().contains(' ') {
                true => said.to_string(),
                false => status.to_string(),
            },
            headers,
            body,
            cut,
        });
    }
    if let Some(error) = websocket_accept_error(&headers, key, &offered_protocols) {
        return Err(UpstreamWebSocketConnectError::Unreadable(
            anyhow!(error),
            line,
        ));
    }

    Ok(ConnectedWebSocket {
        stream,
        read: read.into(),
        upstream_headers: headers,
    })
}

/// What a client checks before it takes a 101 for its WebSocket (RFC 6455
/// section 4.1). A server may name no subprotocol, whatever was offered: a
/// browser refuses that, and other clients go on.
fn websocket_accept_error(
    headers: &HeaderMap,
    key: &str,
    offered_protocols: &str,
) -> Option<&'static str> {
    if !is_websocket_upgrade_headers(headers) {
        return Some("missing WebSocket upgrade response headers");
    }
    let accept = derive_accept_key(key.as_bytes());
    if !headers
        .get(SEC_WEBSOCKET_ACCEPT)
        .is_some_and(|value| *value == accept)
    {
        return Some("invalid Sec-WebSocket-Accept");
    }
    let agreed = headers.get(SEC_WEBSOCKET_PROTOCOL).is_none_or(|chosen| {
        let mut offered = offered_protocols.split(',').map(str::trim);
        offered.any(|one| !one.is_empty() && *chosen == *one)
    });
    (!agreed).then_some("Sec-WebSocket-Protocol does not match what was offered")
}

/// The body of a refused upgrade, by the framing its head gives. What came
/// before a failure is kept: the status and the start of a body tell why the
/// server refused.
async fn read_refused_upgrade_body(
    from: impl tokio::io::AsyncRead + Unpin,
    headers: &HeaderMap,
    timeout: Duration,
) -> (Bytes, Option<anyhow::Error>) {
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _};

    async fn read_part(
        from: impl tokio::io::AsyncRead + Unpin,
        length: usize,
        body: &mut Vec<u8>,
    ) -> Result<()> {
        if length > MAX_PROXY_BUFFERED_RESPONSE_BODY_BYTES - body.len() {
            bail!("it exceeds {MAX_PROXY_BUFFERED_RESPONSE_BODY_BYTES} bytes");
        }
        if from.take(length as u64).read_to_end(body).await? < length {
            bail!("the server closed the connection");
        }
        Ok(())
    }

    let mut from = tokio::io::BufReader::new(from);
    let mut body = Vec::new();
    let reading = async {
        if header_values_contain_token(headers, TRANSFER_ENCODING, "chunked") {
            loop {
                let mut line = String::new();
                (&mut from).take(1024).read_line(&mut line).await?;
                let size = line.split(';').next().unwrap_or_default().trim();
                let size = usize::from_str_radix(size, 16).context("invalid chunk size")?;
                if size == 0 {
                    return Ok(());
                }
                read_part(&mut from, size, &mut body).await?;
                from.read_exact(&mut [0; 2]).await?;
            }
        }
        if let Some(length) = headers.get(CONTENT_LENGTH) {
            let length = length.to_str()?.parse().context("invalid Content-Length")?;
            return read_part(&mut from, length, &mut body).await;
        }
        let limit = MAX_PROXY_BUFFERED_RESPONSE_BODY_BYTES;
        match from.take(limit as u64).read_to_end(&mut body).await {
            Ok(read) if read == limit => bail!("it exceeds {limit} bytes"),
            // TLS that ends without its close_notify, as `is_unexpected_eof` says.
            Err(error) if error.kind() != std::io::ErrorKind::UnexpectedEof => Err(error.into()),
            _ => Ok(()),
        }
    };
    let cut = match tokio::time::timeout(timeout, reading).await {
        Ok(read) => read.err(),
        Err(_) => Some(anyhow!("the server did not send the rest")),
    };
    (body.into(), cut)
}

fn websocket_url(request: &EditableRequest) -> Result<String> {
    let scheme = match request.scheme.as_str() {
        "http" => "ws",
        "https" => "wss",
        "ws" => "ws",
        "wss" => "wss",
        other => return Err(anyhow!("unsupported WebSocket scheme: {other}")),
    };

    Ok(format!(
        "{scheme}://{}{}",
        request.host,
        normalize_request_path(&request.path)
    ))
}

fn build_websocket_client_response_headers(
    request_headers: &HeaderMap,
    upstream_headers: HeaderMap,
) -> Result<HeaderMap> {
    let websocket_key = single_header_value(request_headers, SEC_WEBSOCKET_KEY)
        .context("missing or invalid Sec-WebSocket-Key")?;
    let mut headers = upstream_headers;
    strip_hop_by_hop_headers(&mut headers);
    if headers.contains_key(SEC_WEBSOCKET_PROTOCOL) {
        let protocol = single_header_value(&headers, SEC_WEBSOCKET_PROTOCOL)
            .context("invalid upstream Sec-WebSocket-Protocol")?
            .trim();
        if protocol.is_empty() {
            anyhow::bail!("invalid upstream Sec-WebSocket-Protocol");
        }
    }
    headers.remove(SEC_WEBSOCKET_ACCEPT);
    headers.remove(SEC_WEBSOCKET_EXTENSIONS);
    headers.insert(CONNECTION, HeaderValue::from_static("Upgrade"));
    headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
    headers.insert(
        SEC_WEBSOCKET_ACCEPT,
        HeaderValue::from_str(&derive_accept_key(websocket_key.as_bytes()))
            .context("failed to derive Sec-WebSocket-Accept")?,
    );

    if let Some(protocol) = headers.get(SEC_WEBSOCKET_PROTOCOL).cloned() {
        headers.insert(SEC_WEBSOCKET_PROTOCOL, protocol);
    }
    Ok(headers)
}

fn websocket_response_validation_error(
    request_headers: &HeaderMap,
    upstream_headers: &HeaderMap,
    response_headers: &HeaderMap,
) -> Option<&'static str> {
    if !is_websocket_upgrade_headers(response_headers) {
        return Some("missing WebSocket upgrade response headers");
    }

    let request_key = match single_header_value(request_headers, SEC_WEBSOCKET_KEY) {
        Some(value) => value,
        None => return Some("missing request Sec-WebSocket-Key"),
    };
    let expected_accept = derive_accept_key(request_key.as_bytes());
    let response_accept =
        single_header_value(response_headers, SEC_WEBSOCKET_ACCEPT).map(str::trim);
    if response_accept != Some(expected_accept.as_str()) {
        return Some("invalid Sec-WebSocket-Accept");
    }
    if response_headers.contains_key(SEC_WEBSOCKET_EXTENSIONS) {
        return Some("WebSocket extensions must not be negotiated by match/replace");
    }
    let response_protocol = if response_headers.contains_key(SEC_WEBSOCKET_PROTOCOL) {
        match single_header_value(response_headers, SEC_WEBSOCKET_PROTOCOL).map(str::trim) {
            Some(protocol) if !protocol.is_empty() => Some(protocol),
            _ => return Some("invalid Sec-WebSocket-Protocol"),
        }
    } else {
        None
    };
    let upstream_protocol = if upstream_headers.contains_key(SEC_WEBSOCKET_PROTOCOL) {
        match single_header_value(upstream_headers, SEC_WEBSOCKET_PROTOCOL).map(str::trim) {
            Some(protocol) if !protocol.is_empty() => Some(protocol),
            _ => return Some("invalid upstream Sec-WebSocket-Protocol"),
        }
    } else {
        None
    };
    if let Some(protocol) = response_protocol {
        let offered = request_headers
            .get_all(SEC_WEBSOCKET_PROTOCOL)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .map(str::trim)
            .any(|offered| !offered.is_empty() && offered == protocol);
        if !offered {
            return Some("Sec-WebSocket-Protocol was not offered by the client");
        }
    }
    if response_protocol != upstream_protocol {
        return Some("Sec-WebSocket-Protocol changed after upstream negotiation");
    }

    None
}

static LAST_PERSIST: Mutex<Option<Instant>> = Mutex::new(None);
static PERSIST_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static PERSIST_DIRTY_SESSIONS: LazyLock<Mutex<HashMap<Uuid, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static PERSIST_TRAILING_SESSIONS: LazyLock<Mutex<HashMap<Uuid, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static PERSIST_PENDING_CONTEXTS: LazyLock<Mutex<HashMap<Uuid, Arc<SessionContext>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static PERSIST_CONTEXT_GENERATIONS: LazyLock<Mutex<HashMap<Uuid, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_PERSIST_CONTEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
static LIVE_WEBSOCKET_RELAYS: LazyLock<Mutex<HashMap<Uuid, LiveWebSocketRelay>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static ACTIVE_STREAMED_RESPONSE_PUMPS: LazyLock<Mutex<HashMap<Uuid, StreamedResponsePump>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// Held by the tests that leave proxy work running on purpose and by the tests
/// that abort every connection in the process (drain, rebind). The registries
/// below are process-wide, so side by side the second kind aborted the first
/// kind's tasks, and the first kind made the second wait out its whole drain.
#[cfg(test)]
pub(crate) static GLOBAL_PROXY_WORK_TEST_LOCK: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());

/// What a connection in the process-wide list belongs to, so one listener can
/// be drained or cut without touching another's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConnectionOwner {
    /// Accepted by the main listener.
    MainListener,
    /// Accepted by this session's own port.
    SessionPort(Uuid),
    /// A long-running task of this session: a tunnel or a relay.
    SessionTask(Uuid),
    /// Stores or scans an exchange that is over. A drain waits for it and does not
    /// cut it: the client has the answer, and its row would be in no session.
    Storing(Uuid),
    /// What Sniper itself sends. No listener carries it, so only a shutdown cuts it.
    OwnSend,
}

static ACTIVE_PROXY_CONNECTIONS: LazyLock<Mutex<HashMap<Uuid, (ConnectionOwner, AbortHandle)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// The runtime, and so the test, that each of those connections and each session
/// with work runs in. The lists are the process's: a drain in one test cut the
/// work of all others, and waited for it.
#[cfg(test)]
static WORK_RUNTIMES: LazyLock<Mutex<HashMap<Uuid, Option<tokio::runtime::Id>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(test)]
fn runtime_of_this_test() -> Option<tokio::runtime::Id> {
    tokio::runtime::Handle::try_current().map(|it| it.id()).ok()
}

#[cfg(test)]
fn is_of_this_test(work: &Uuid) -> bool {
    WORK_RUNTIMES.lock().unwrap().get(work) == Some(&runtime_of_this_test())
}
/// Per session, how much work is in flight broken down by what is holding it.
/// The breakdown exists so a refused session switch can say what to close, and so
/// a forced switch knows whether stopping streamed responses can help.
static ACTIVE_PROXY_SESSION_OWNERS: LazyLock<Mutex<HashMap<Uuid, BTreeMap<&'static str, usize>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// Abort handles for long-running per-session proxy tasks, so a forced session
/// switch can stop exactly that session's work, and when each began.
static ACTIVE_SESSION_TASKS: LazyLock<
    Mutex<HashMap<Uuid, HashMap<Uuid, (&'static str, Instant, AbortHandle)>>>,
> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// A response still being streamed to the client. Stoppable by a forced switch.
pub(crate) const PROXY_WORK_STREAMED_RESPONSE: &str = "streamed response";
/// Post-capture work such as scanning. Short-lived; waiting is enough.
pub(crate) const PROXY_WORK_CAPTURE_TASK: &str = "capture task";
/// A live request served by the HTTP proxy, including its intercept wait.
pub(crate) const PROXY_WORK_HTTP_REQUEST: &str = "HTTP request";
/// A replay or other API-driven exchange the user started.
pub(crate) const PROXY_WORK_REPLAY: &str = "replay";
/// An HTTPS CONNECT tunnel. A browser holds these open for minutes at a time, so
/// they never drain on their own — stoppable only by a forced switch.
pub(crate) const PROXY_WORK_TUNNEL: &str = "HTTPS tunnel";
/// A TLS passthrough or raw CONNECT TCP relay carrying live traffic.
pub(crate) const PROXY_WORK_PASSTHROUGH_TUNNEL: &str = "passthrough tunnel";
/// A live WebSocket relay. Open for as long as the page keeps the socket.
pub(crate) const PROXY_WORK_WEBSOCKET: &str = "WebSocket relay";
const PERSIST_DEBOUNCE: Duration = Duration::from_secs(2);
const PENDING_PERSIST_FLUSH_PROXY_WAIT: Duration = Duration::from_secs(1);
const PENDING_PERSIST_FLUSH_RETRY_LIMIT: usize = 3;
const PENDING_PERSIST_FLUSH_SWEEP_LIMIT: usize = 8;

#[derive(Clone)]
struct LiveWebSocketRelay {
    session: Arc<SessionContext>,
    recorder: Option<WebSocketRecorder>,
    abort: AbortHandle,
    close_persist_pending: Arc<AtomicBool>,
}

struct StreamedResponsePump {
    session_id: Uuid,
    shutdown: tokio::sync::oneshot::Sender<()>,
}

pub(crate) struct ActiveProxySessionGuard {
    session_id: Uuid,
    reason: &'static str,
}

impl Drop for ActiveProxySessionGuard {
    fn drop(&mut self) {
        forget_active_proxy_session_owner(self.session_id, self.reason);
    }
}

/// How long a relayed tunnel may carry nothing before a switch closes it
/// without asking, as it closes an HTTPS tunnel between requests.
const QUIET_TUNNEL_AFTER: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 5_000 });

/// A tunnel relayed as raw bytes, and whether it holds its session. Sniper
/// sees no requests in one, so bytes are all it can go by: the tunnel is work
/// that a switch asks about while they pass, and idle transport once it has
/// carried none for a while. A browser keeps such tunnels open for minutes.
struct TunnelActivity {
    session_id: Uuid,
    /// When bytes last passed, and the hold on the session while they do.
    state: std::sync::Mutex<(tokio::time::Instant, Option<ActiveProxySessionGuard>)>,
}

impl TunnelActivity {
    /// A new tunnel holds its session: its client is about to speak.
    fn new(session_id: Uuid) -> Arc<Self> {
        Arc::new(Self {
            session_id,
            state: std::sync::Mutex::new((
                tokio::time::Instant::now(),
                Some(remember_active_proxy_session_owner(
                    session_id,
                    PROXY_WORK_PASSTHROUGH_TUNNEL,
                )),
            )),
        })
    }

    /// Holds the session again at once: a switch that looked a moment later
    /// would close a tunnel that had just begun to carry bytes.
    fn bytes_passed(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.0 = tokio::time::Instant::now();
        if state.1.is_none() {
            state.1 = Some(remember_active_proxy_session_owner(
                self.session_id,
                PROXY_WORK_PASSTHROUGH_TUNNEL,
            ));
        }
    }

    /// Lets go of the session once the tunnel has been quiet. Never returns.
    async fn watch(&self) -> std::convert::Infallible {
        loop {
            tokio::time::sleep(QUIET_TUNNEL_AFTER / 5).await;
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if state.0.elapsed() >= QUIET_TUNNEL_AFTER {
                state.1 = None;
            }
        }
    }
}

/// Runs a tunnel's relay, and lets go of its session while it is quiet.
async fn relay_marking_activity<T>(
    activity: Arc<TunnelActivity>,
    relay: impl Future<Output = T>,
) -> T {
    tokio::select! {
        ended = relay => ended,
        never = activity.watch() => match never {},
    }
}

/// One side of a relayed tunnel, which tells its `TunnelActivity` of each
/// byte that passes either way.
struct MarksTunnelActivity<S> {
    stream: S,
    activity: Arc<TunnelActivity>,
}

impl<S: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for MarksTunnelActivity<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let read = std::pin::Pin::new(&mut self.stream).poll_read(cx, buf);
        if buf.filled().len() > before {
            self.activity.bytes_passed();
        }
        read
    }
}

impl<S: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for MarksTunnelActivity<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        data: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let written = std::pin::Pin::new(&mut self.stream).poll_write(cx, data);
        if matches!(written, std::task::Poll::Ready(Ok(count)) if count > 0) {
            self.activity.bytes_passed();
        }
        written
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

async fn persist_session_quiet(state: &Arc<AppState>, session: &Arc<SessionContext>) {
    let generation = remember_persist_context(session);

    if let Some(delay) = persist_debounce_remaining() {
        mark_persist_dirty_generation(session.id(), generation);
        schedule_delayed_persist(state, session, delay, generation);
        return;
    }

    if PERSIST_IN_FLIGHT.swap(true, Ordering::AcqRel) {
        mark_persist_dirty_generation(session.id(), generation);
        schedule_delayed_persist(state, session, PERSIST_DEBOUNCE, generation);
        return;
    }

    spawn_persist_task(Arc::clone(state), Arc::clone(session), generation);
}

async fn persist_session_immediate_quiet(state: &Arc<AppState>, session: &Arc<SessionContext>) {
    let generation = remember_persist_context(session);
    {
        let mut last = LAST_PERSIST.lock().unwrap_or_else(|e| e.into_inner());
        *last = Some(Instant::now());
    }
    // Where the journal fails, each row of a batch asks. A save has every row
    // that was there when it began, so what became of it holds for each of them.
    let asked = Instant::now();
    let mut last = session.last_immediate_save.lock().await;
    let saved = match *last {
        Some((began, saved)) if began > asked => saved,
        _ => {
            let began = Instant::now();
            let saved = state.persist_session_context(session).await;
            if let Err(error) = &saved {
                warn!(
                    ?error,
                    session_id = %session.id(),
                    "failed to immediately persist session snapshot"
                );
            }
            *last = Some((began, saved.is_ok()));
            saved.is_ok()
        }
    };
    drop(last);
    if !saved {
        mark_persist_dirty_generation(session.id(), generation);
        schedule_delayed_persist(state, session, PERSIST_DEBOUNCE, generation);
        return;
    }
    forget_persist_state_if_generation(session.id(), generation);
}

fn persist_debounce_remaining() -> Option<Duration> {
    let last = LAST_PERSIST.lock().unwrap_or_else(|e| e.into_inner());
    last.and_then(|ts| PERSIST_DEBOUNCE.checked_sub(ts.elapsed()))
}

fn schedule_delayed_persist(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    delay: Duration,
    generation: u64,
) {
    let session_id = session.id();
    {
        let mut scheduled = PERSIST_TRAILING_SESSIONS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if scheduled
            .get(&session_id)
            .is_some_and(|existing| *existing >= generation)
        {
            return;
        }
        scheduled.insert(session_id, generation);
    }
    let state = Arc::clone(state);
    let session = Arc::clone(session);
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        if !clear_trailing_persist_if_generation(session_id, generation) {
            return;
        }
        if !take_persist_dirty_if_generation(session_id, generation) {
            forget_persist_context_if_clean(session_id, generation);
            return;
        }
        start_persist_or_reschedule(state, session, generation);
    });
}

fn start_persist_or_reschedule(
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    generation: u64,
) {
    if let Some(delay) = persist_debounce_remaining() {
        mark_persist_dirty_generation(session.id(), generation);
        schedule_delayed_persist(&state, &session, delay, generation);
        return;
    }

    if PERSIST_IN_FLIGHT.swap(true, Ordering::AcqRel) {
        mark_persist_dirty_generation(session.id(), generation);
        schedule_delayed_persist(&state, &session, PERSIST_DEBOUNCE, generation);
        return;
    }

    spawn_persist_task(state, session, generation);
}

fn spawn_persist_task(state: Arc<AppState>, session: Arc<SessionContext>, generation: u64) {
    {
        let mut last = LAST_PERSIST.lock().unwrap_or_else(|e| e.into_inner());
        *last = Some(Instant::now());
    }

    tokio::spawn(async move {
        if let Err(error) = state.persist_session_context(&session).await {
            warn!(?error, session_id = %session.id(), "failed to persist session snapshot");
            mark_persist_dirty_generation(session.id(), generation);
        }
        PERSIST_IN_FLIGHT.store(false, Ordering::Release);
        if has_persist_dirty(session.id()) {
            let generation = current_persist_generation(session.id()).unwrap_or(generation);
            schedule_delayed_persist(&state, &session, PERSIST_DEBOUNCE, generation);
        } else {
            forget_persist_context_if_clean(session.id(), generation);
        }
    });
}

fn mark_session_persist_pending(state: &Arc<AppState>, session: &Arc<SessionContext>) {
    let generation = remember_persist_context_once_and_mark_dirty(session);
    schedule_delayed_persist(state, session, PERSIST_DEBOUNCE, generation);
}

fn remember_persist_context(session: &Arc<SessionContext>) -> u64 {
    let generation = NEXT_PERSIST_CONTEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
    let mut pending = PERSIST_PENDING_CONTEXTS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    pending.insert(session.id(), Arc::clone(session));
    let mut generations = PERSIST_CONTEXT_GENERATIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    generations.insert(session.id(), generation);
    generation
}

fn remember_persist_context_once_and_mark_dirty(session: &Arc<SessionContext>) -> u64 {
    let session_id = session.id();
    let mut pending = PERSIST_PENDING_CONTEXTS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut generations = PERSIST_CONTEXT_GENERATIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let generation = if pending.contains_key(&session_id) {
        generations
            .get(&session_id)
            .copied()
            .unwrap_or_else(|| NEXT_PERSIST_CONTEXT_GENERATION.fetch_add(1, Ordering::Relaxed))
    } else {
        NEXT_PERSIST_CONTEXT_GENERATION.fetch_add(1, Ordering::Relaxed)
    };
    pending.insert(session_id, Arc::clone(session));
    generations.insert(session_id, generation);
    mark_persist_dirty_generation(session_id, generation);
    generation
}

#[cfg(test)]
pub(crate) fn remember_pending_persist_context_for_test(session: &Arc<SessionContext>) -> u64 {
    remember_persist_context(session)
}

fn forget_persist_context_if_generation(session_id: Uuid, generation: u64) -> bool {
    let mut pending = PERSIST_PENDING_CONTEXTS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut generations = PERSIST_CONTEXT_GENERATIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if generations.get(&session_id).copied() != Some(generation) {
        return false;
    }
    pending.remove(&session_id);
    generations.remove(&session_id);
    true
}

fn forget_persist_state_if_generation(session_id: Uuid, generation: u64) -> bool {
    if !forget_persist_context_if_generation(session_id, generation) {
        return false;
    }
    take_persist_dirty_if_generation(session_id, generation);
    clear_trailing_persist_if_generation(session_id, generation);
    true
}

fn forget_persist_context_if_clean(session_id: Uuid, generation: u64) -> bool {
    let mut pending = PERSIST_PENDING_CONTEXTS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut generations = PERSIST_CONTEXT_GENERATIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if generations.get(&session_id).copied() != Some(generation) {
        return false;
    }
    let dirty = PERSIST_DIRTY_SESSIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if dirty.contains_key(&session_id) {
        return false;
    }
    let trailing = PERSIST_TRAILING_SESSIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if trailing.contains_key(&session_id) {
        return false;
    }
    drop(trailing);
    drop(dirty);
    pending.remove(&session_id);
    generations.remove(&session_id);
    true
}

#[cfg(test)]
pub(crate) fn forget_pending_persist_context_for_test(session_id: Uuid, generation: u64) -> bool {
    forget_persist_context_if_generation(session_id, generation)
}

fn current_persist_generation(session_id: Uuid) -> Option<u64> {
    let generations = PERSIST_CONTEXT_GENERATIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    generations.get(&session_id).copied()
}

fn remember_live_websocket_relay(
    relay_id: Uuid,
    recorder: Option<WebSocketRecorder>,
    session: &Arc<SessionContext>,
    abort: AbortHandle,
) {
    let mut relays = LIVE_WEBSOCKET_RELAYS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    relays.insert(
        relay_id,
        LiveWebSocketRelay {
            session: Arc::clone(session),
            recorder,
            abort,
            close_persist_pending: Arc::new(AtomicBool::new(false)),
        },
    );
}

fn forget_live_websocket_relay(relay_id: Uuid) {
    let mut relays = LIVE_WEBSOCKET_RELAYS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    relays.remove(&relay_id);
}

fn forget_live_websocket_relay_unless_close_pending(relay_id: Uuid) {
    let mut relays = LIVE_WEBSOCKET_RELAYS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if relays
        .get(&relay_id)
        .map(|relay| relay.close_persist_pending.load(Ordering::Acquire))
        .unwrap_or(false)
    {
        return;
    }
    relays.remove(&relay_id);
}

fn claim_live_websocket_relay_close_persist(relay_id: Uuid) -> bool {
    let relays = LIVE_WEBSOCKET_RELAYS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    relays
        .get(&relay_id)
        .map(|relay| {
            relay
                .close_persist_pending
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        })
        .unwrap_or(false)
}

async fn close_aborted_live_websocket_relay(
    relay_id: Uuid,
    recorder: Option<&WebSocketRecorder>,
    note: &'static str,
) {
    let Some(recorder) = recorder else {
        return;
    };
    if !claim_live_websocket_relay_close_persist(relay_id) {
        return;
    }
    recorder.close(note.to_string()).await;
    forget_live_websocket_relay(relay_id);
}

fn remember_streamed_response_pump(
    pump_id: Uuid,
    session_id: Uuid,
    shutdown: tokio::sync::oneshot::Sender<()>,
) {
    let mut pumps = ACTIVE_STREAMED_RESPONSE_PUMPS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    pumps.insert(
        pump_id,
        StreamedResponsePump {
            session_id,
            shutdown,
        },
    );
}

fn forget_streamed_response_pump(pump_id: Uuid) {
    let mut pumps = ACTIVE_STREAMED_RESPONSE_PUMPS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    pumps.remove(&pump_id);
}

pub(crate) fn signal_streamed_response_pumps(session_id: Uuid) -> usize {
    let pumps = {
        let mut active = ACTIVE_STREAMED_RESPONSE_PUMPS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let pump_ids = active
            .iter()
            .filter_map(|(pump_id, pump)| (pump.session_id == session_id).then_some(*pump_id))
            .collect::<Vec<_>>();
        pump_ids
            .into_iter()
            .filter_map(|pump_id| active.remove(&pump_id))
            .collect::<Vec<_>>()
    };
    let count = pumps.len();
    for pump in pumps {
        let _ = pump.shutdown.send(());
    }
    count
}

/// Puts a connection on the list, which it is on for as long as what this gives.
/// Its task has that before it begins, as one that never begins ends too.
#[must_use]
fn remember_proxy_connection(
    connection_id: Uuid,
    owner: ConnectionOwner,
    abort: AbortHandle,
) -> ForgetsConnection {
    #[cfg(test)]
    WORK_RUNTIMES
        .lock()
        .unwrap()
        .insert(connection_id, runtime_of_this_test());
    let mut connections = ACTIVE_PROXY_CONNECTIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    connections.insert(connection_id, (owner, abort));
    ForgetsConnection(connection_id)
}

fn connections_where(matches: impl Fn(ConnectionOwner) -> bool) -> Vec<AbortHandle> {
    let connections = ACTIVE_PROXY_CONNECTIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let wanted = connections.iter().filter(|(_, (owner, _))| matches(*owner));
    #[cfg(test)]
    let wanted = wanted.filter(|(id, _)| is_of_this_test(id));
    wanted.map(|(_, (_, abort))| abort.clone()).collect()
}

/// Cuts the connections a session's own port accepted and says how many.
pub(crate) fn abort_session_port_connections(session_id: Uuid) -> usize {
    let connections = connections_where(|owner| owner == ConnectionOwner::SessionPort(session_id));
    for connection in &connections {
        connection.abort();
    }
    connections.len()
}

fn forget_proxy_connection(connection_id: Uuid) {
    let mut connections = ACTIVE_PROXY_CONNECTIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    connections.remove(&connection_id);
}

pub(crate) fn remember_active_proxy_session_owner(
    session_id: Uuid,
    reason: &'static str,
) -> ActiveProxySessionGuard {
    #[cfg(test)]
    WORK_RUNTIMES
        .lock()
        .unwrap()
        .insert(session_id, runtime_of_this_test());
    let mut owners = ACTIVE_PROXY_SESSION_OWNERS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    *owners
        .entry(session_id)
        .or_default()
        .entry(reason)
        .or_insert(0) += 1;
    ActiveProxySessionGuard { session_id, reason }
}

/// Human-readable summary of what is keeping a session busy, e.g.
/// "2 streamed responses, 1 replay". Empty when nothing is.
pub fn describe_session_proxy_work(session_id: Uuid) -> String {
    let owners = ACTIVE_PROXY_SESSION_OWNERS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let Some(reasons) = owners.get(&session_id) else {
        return String::new();
    };
    reasons
        .iter()
        .filter(|(_, count)| **count > 0)
        .map(|(reason, count)| {
            if *count == 1 {
                format!("1 {reason}")
            } else {
                format!("{count} {reason}s")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn forget_active_proxy_session_owner(session_id: Uuid, reason: &'static str) {
    let mut owners = ACTIVE_PROXY_SESSION_OWNERS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let Some(reasons) = owners.get_mut(&session_id) else {
        return;
    };
    if let Some(count) = reasons.get_mut(reason) {
        *count = count.saturating_sub(1);
        if *count == 0 {
            reasons.remove(reason);
        }
    }
    if reasons.is_empty() {
        owners.remove(&session_id);
    }
}

pub fn session_has_active_proxy_work(session_id: Uuid) -> bool {
    let owners = ACTIVE_PROXY_SESSION_OWNERS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    owners
        .get(&session_id)
        .is_some_and(|reasons| reasons.values().any(|count| *count > 0))
}

fn active_proxy_work_is_empty() -> bool {
    if !connections_where(|_| true).is_empty() {
        return false;
    }
    let owners = ACTIVE_PROXY_SESSION_OWNERS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    #[cfg(test)]
    return !owners.keys().any(is_of_this_test);
    #[cfg(not(test))]
    owners.is_empty()
}

fn spawn_tracked_proxy_task<F>(session_id: Uuid, reason: &'static str, future: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    let connection_id = Uuid::new_v4();
    let (abort, registration) = AbortHandle::new_pair();
    let session_owner = remember_active_proxy_session_owner(session_id, reason);
    let owner = match reason {
        PROXY_WORK_CAPTURE_TASK => ConnectionOwner::Storing(session_id),
        _ => ConnectionOwner::SessionTask(session_id),
    };
    let connection = remember_proxy_connection(connection_id, owner, abort.clone());
    let task = remember_session_task(session_id, connection_id, reason, abort);
    let client = CLIENT_CONNECTION.try_with(Arc::clone).ok();
    tokio::spawn(async move {
        let _session_owner = session_owner;
        let (_connection, _task) = (connection, task);
        let work = Abortable::new(future, registration);
        let _ = match client {
            Some(client) => CLIENT_CONNECTION.scope(client, work).await,
            None => work.await,
        };
    });
}

/// Takes a connection off the list when its task ends, however it ends. A
/// task that panics unwinds past whatever follows its work: its entry stayed,
/// counted as a live connection, and a shutdown waited for it until its time
/// was up.
struct ForgetsConnection(Uuid);

impl Drop for ForgetsConnection {
    fn drop(&mut self) {
        forget_proxy_connection(self.0);
    }
}

#[must_use]
fn remember_session_task(
    session_id: Uuid,
    task_id: Uuid,
    reason: &'static str,
    abort: AbortHandle,
) -> SessionTaskRegistration {
    ACTIVE_SESSION_TASKS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .entry(session_id)
        .or_default()
        .insert(task_id, (reason, Instant::now(), abort));
    SessionTaskRegistration {
        session_id,
        task_id,
    }
}

fn forget_session_task(session_id: Uuid, task_id: Uuid) {
    let mut tasks = ACTIVE_SESSION_TASKS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(session_tasks) = tasks.get_mut(&session_id) {
        session_tasks.remove(&task_id);
        if session_tasks.is_empty() {
            tasks.remove(&session_id);
        }
    }
}

/// Aborts a session's long-running proxy tasks — HTTPS tunnels and WebSocket
/// relays. Only for a forced session switch: a browser keeps tunnels open for
/// minutes, so they never drain on their own. Whatever they were carrying is cut.
/// A request that waits for its answer keeps a row with no answer
/// (`KeepsUnansweredRequest`). Not what stores an exchange that is over: cut
/// between the journal and the list in memory, its row was in neither session.
pub fn abort_session_carriers(session_id: Uuid) -> usize {
    abort_session_tasks_where(session_id, |reason, _| reason != PROXY_WORK_CAPTURE_TASK)
}

/// Aborts the tasks that store or scan an exchange and are at it for `limit`.
pub(crate) fn abort_session_capture_tasks(session_id: Uuid, limit: Duration) -> usize {
    abort_session_tasks_where(session_id, |reason, began| {
        reason == PROXY_WORK_CAPTURE_TASK && began.elapsed() >= limit
    })
}

#[cfg(test)]
fn abort_session_tracked_tasks(session_id: Uuid) -> usize {
    abort_session_tasks_where(session_id, |_, _| true)
}

/// Whether all that a session is busy with ends only when it is cut: tunnels
/// and relays, and no request, answer or task beside them.
pub(crate) fn session_only_has_carriers(session_id: Uuid) -> bool {
    !session_has_work_where(session_id, |reason| {
        ![
            PROXY_WORK_TUNNEL,
            PROXY_WORK_PASSTHROUGH_TUNNEL,
            PROXY_WORK_WEBSOCKET,
        ]
        .contains(&reason)
    })
}

pub(crate) fn session_has_streamed_responses(session_id: Uuid) -> bool {
    session_has_work_where(session_id, |reason| reason == PROXY_WORK_STREAMED_RESPONSE)
}

/// Aborts only a session's idle transport: the HTTPS tunnels a browser holds open
/// between requests. Safe to do without asking, because a request travelling
/// inside a tunnel registers its own work (`PROXY_WORK_STREAMED_RESPONSE`) and so
/// still blocks a switch on its own account — an idle tunnel carries nothing, and
/// the client simply reconnects.
pub fn session_only_has_idle_tunnels(session_id: Uuid) -> bool {
    let owners = ACTIVE_PROXY_SESSION_OWNERS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let Some(reasons) = owners.get(&session_id) else {
        return false;
    };
    let mut has_tunnel = false;
    for (reason, count) in reasons {
        if *count == 0 {
            continue;
        }
        if *reason == PROXY_WORK_TUNNEL {
            has_tunnel = true;
        } else {
            return false;
        }
    }
    has_tunnel
}

pub fn abort_session_idle_tunnels(session_id: Uuid) -> usize {
    abort_session_tasks_where(session_id, |reason, _| reason == PROXY_WORK_TUNNEL)
}

fn abort_session_tasks_where(
    session_id: Uuid,
    matches: impl Fn(&'static str, Instant) -> bool,
) -> usize {
    let aborts = {
        let mut tasks = ACTIVE_SESSION_TASKS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(session_tasks) = tasks.get_mut(&session_id) else {
            return 0;
        };
        let ids = session_tasks
            .iter()
            .filter_map(|(task_id, (reason, began, _))| matches(reason, *began).then_some(*task_id))
            .collect::<Vec<_>>();
        let aborts = ids
            .into_iter()
            .filter_map(|task_id| session_tasks.remove(&task_id))
            .map(|(_, _, abort)| abort)
            .collect::<Vec<_>>();
        if session_tasks.is_empty() {
            tasks.remove(&session_id);
        }
        aborts
    };
    let aborted = aborts.len();
    for abort in aborts {
        abort.abort();
    }
    aborted
}

pub async fn drain_proxy_connections(timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if active_proxy_work_is_empty() {
            return;
        }
        if Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    for connection in connections_where(|owner| !matches!(owner, ConnectionOwner::Storing(_))) {
        connection.abort();
    }

    let deadline = Instant::now() + timeout;
    loop {
        if active_proxy_work_is_empty() || Instant::now() >= deadline {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub async fn close_live_websocket_relays(state: &AppState, note: &'static str) -> Result<()> {
    close_live_websocket_relays_where(state, note, |_| true).await
}

/// `close_live_websocket_relays` for one session. Each relay is closed
/// through its own handle, so the close is recorded and the relay forgotten.
/// One cut with its outer task stays registered, and that entry refuses every
/// later delete of the session.
pub(crate) async fn close_session_websocket_relays(
    state: &AppState,
    session_id: Uuid,
    note: &'static str,
) -> Result<()> {
    close_live_websocket_relays_where(state, note, |id| id == session_id).await
}

/// The same for a switch, which saves the session itself right after. A save
/// here can be that of all the traffic, and takes seconds on a busy disk.
pub(crate) async fn close_session_websocket_relays_unsaved(session_id: Uuid, note: &'static str) {
    let relays = {
        let relays = LIVE_WEBSOCKET_RELAYS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        relays
            .iter()
            .filter(|(_, relay)| relay.session.id() == session_id)
            .map(|(relay_id, relay)| (*relay_id, relay.clone()))
            .collect::<Vec<_>>()
    };
    for (relay_id, relay) in relays {
        relay.abort.abort();
        if let Some(recorder) = &relay.recorder {
            relay.close_persist_pending.store(true, Ordering::Release);
            recorder.close(note.to_string()).await;
        }
        forget_live_websocket_relay(relay_id);
    }
}

async fn close_live_websocket_relays_where(
    state: &AppState,
    note: &'static str,
    matches: impl Fn(Uuid) -> bool,
) -> Result<()> {
    let relays = {
        let relays = LIVE_WEBSOCKET_RELAYS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        relays
            .iter()
            .filter(|(_, relay)| matches(relay.session.id()))
            .map(|(websocket_id, relay)| (*websocket_id, relay.clone()))
            .collect::<Vec<_>>()
    };

    let mut sessions_to_persist = HashMap::new();
    let mut relay_ids_by_session: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for (relay_id, relay) in relays {
        if !state.sessions.contains_session(relay.session.id()) {
            if pending_session_belongs_to_state(state, relay.session.as_ref()) {
                relay.abort.abort();
                forget_live_websocket_relay(relay_id);
            }
            continue;
        }
        relay.abort.abort();
        if let Some(recorder) = &relay.recorder {
            relay.close_persist_pending.store(true, Ordering::Release);
            recorder.close(note.to_string()).await;
            let session_id = relay.session.id();
            sessions_to_persist.insert(session_id, Arc::clone(&relay.session));
            relay_ids_by_session
                .entry(session_id)
                .or_default()
                .push(relay_id);
        } else {
            forget_live_websocket_relay(relay_id);
        }
    }

    let mut failures = Vec::new();
    for (session_id, session) in sessions_to_persist {
        let pending_generation = current_persist_generation(session_id);
        if let Some(generation) = pending_generation {
            take_persist_dirty_if_generation(session_id, generation);
        }
        // The closes are in the journal. A save that was asked for before is
        // made here, as it is no longer pending.
        let saved = if pending_generation.is_some() {
            state.persist_session_context(&session).await.map(drop)
        } else {
            state.persist_what_journals_lack(&session).await
        };
        if let Err(error) = saved {
            if let Some(generation) = pending_generation {
                mark_persist_dirty_generation(session_id, generation);
            }
            warn!(
                ?error,
                session_id = %session_id,
                "failed to persist closed live websocket relays"
            );
            failures.push(format!("{session_id}: {error:#}"));
        } else if let Some(relay_ids) = relay_ids_by_session.remove(&session_id) {
            if let Some(generation) = pending_generation {
                if !has_persist_dirty(session_id) {
                    clear_trailing_persist_if_generation(session_id, generation);
                    forget_persist_context_if_clean(session_id, generation);
                }
            }
            for relay_id in relay_ids {
                forget_live_websocket_relay(relay_id);
            }
        }
    }

    if failures.is_empty() {
        Ok(())
    } else {
        bail!(
            "failed to persist closed live websocket relays for {} session(s): {}",
            failures.len(),
            failures.join("; ")
        )
    }
}

pub fn session_has_live_websocket_relays(session_id: Uuid) -> bool {
    let relays = LIVE_WEBSOCKET_RELAYS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    relays
        .values()
        .any(|relay| relay.session.id() == session_id)
}

pub fn live_websocket_session_context(session_id: Uuid) -> Option<Arc<SessionContext>> {
    let relays = LIVE_WEBSOCKET_RELAYS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    relays
        .values()
        .find(|relay| relay.session.id() == session_id)
        .map(|relay| Arc::clone(&relay.session))
}

pub fn pending_session_context(session_id: Uuid) -> Option<Arc<SessionContext>> {
    let pending = PERSIST_PENDING_CONTEXTS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    pending.get(&session_id).cloned()
}

pub fn session_has_pending_persist(session_id: Uuid) -> bool {
    let pending = PERSIST_PENDING_CONTEXTS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if pending.contains_key(&session_id) {
        return true;
    }
    drop(pending);
    if has_persist_dirty(session_id) {
        return true;
    }
    let trailing = PERSIST_TRAILING_SESSIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    trailing.contains_key(&session_id)
}

pub async fn flush_pending_session_persists(state: &AppState) -> Result<()> {
    flush_pending_persists_where(state, |_| true).await
}

async fn flush_pending_persists_where(
    state: &AppState,
    matches: impl Fn(Uuid) -> bool,
) -> Result<()> {
    let mut failures = Vec::new();

    for _ in 0..PENDING_PERSIST_FLUSH_SWEEP_LIMIT {
        let sessions = {
            let pending = PERSIST_PENDING_CONTEXTS
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let generations = PERSIST_CONTEXT_GENERATIONS
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            pending
                .iter()
                .filter_map(|(session_id, session)| {
                    if !matches(*session_id) {
                        return None;
                    }
                    if !state.sessions.contains_session(*session_id)
                        && !pending_session_belongs_to_state(state, session.as_ref())
                    {
                        return None;
                    }
                    generations
                        .get(session_id)
                        .copied()
                        .map(|generation| (Arc::clone(session), generation))
                })
                .collect::<Vec<_>>()
        };
        if sessions.is_empty() {
            break;
        }

        for (session, generation) in sessions {
            let session_id = session.id();
            if !state.sessions.contains_session(session_id) {
                if pending_session_belongs_to_state(state, session.as_ref()) {
                    forget_persist_state_if_generation(session_id, generation);
                }
                continue;
            }
            wait_for_session_proxy_work_to_finish(session_id, PENDING_PERSIST_FLUSH_PROXY_WAIT)
                .await;
            let mut attempts = 0;
            loop {
                if current_persist_generation(session_id) != Some(generation) {
                    break;
                }
                attempts += 1;
                take_persist_dirty_if_generation(session_id, generation);
                if let Err(error) = state.persist_session_context(&session).await {
                    warn!(
                        ?error,
                        session_id = %session_id,
                        "failed to flush pending session snapshot"
                    );
                    mark_persist_dirty_generation(session_id, generation);
                    failures.push(anyhow!(
                        "failed to persist pending session {session_id}: {error}"
                    ));
                    break;
                }
                if take_persist_dirty_if_generation(session_id, generation) {
                    if attempts >= PENDING_PERSIST_FLUSH_RETRY_LIMIT {
                        mark_persist_dirty_generation(session_id, generation);
                        failures.push(anyhow!(
                            "session {session_id} changed while flushing pending capture persistence"
                        ));
                        break;
                    }
                    continue;
                }
                clear_trailing_persist_if_generation(session_id, generation);
                if forget_persist_context_if_clean(session_id, generation) {
                    break;
                }
                if current_persist_generation(session_id) != Some(generation) {
                    break;
                }
                if attempts >= PENDING_PERSIST_FLUSH_RETRY_LIMIT {
                    failures.push(anyhow!(
                        "session {session_id} still has pending capture persistence after flush"
                    ));
                    break;
                }
            }
        }
        if !failures.is_empty() || pending_persist_session_count_where(state, &matches) == 0 {
            break;
        }
    }
    let remaining = pending_persist_session_count_where(state, &matches);
    if failures.is_empty() && remaining == 0 {
        Ok(())
    } else {
        if remaining > 0 {
            failures.push(anyhow!(
                "{remaining} pending session persist(s) remained after flush"
            ));
        }
        Err(anyhow!(
            "{} pending session persist(s) failed: {}",
            failures.len(),
            failures
                .into_iter()
                .map(|error| error.to_string())
                .collect::<Vec<_>>()
                .join("; ")
        ))
    }
}

fn pending_session_belongs_to_state(state: &AppState, session: &SessionContext) -> bool {
    session
        .storage_dir()
        .parent()
        .is_some_and(|parent| parent == state.config.data_dir.join(crate::session::SESSIONS_DIR))
}

fn pending_persist_session_count_where(state: &AppState, matches: &impl Fn(Uuid) -> bool) -> usize {
    let pending = PERSIST_PENDING_CONTEXTS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    pending
        .iter()
        .filter(|(session_id, session)| {
            matches(**session_id)
                && (state.sessions.contains_session(**session_id)
                    || pending_session_belongs_to_state(state, session.as_ref()))
        })
        .count()
}

/// How long a closing session port waits for a request that is about to
/// finish, and then for what it cut to unwind.
const SESSION_PORT_CLOSE_WAIT: Duration = Duration::from_secs(2);

pub(crate) fn session_has_work_where(
    session_id: Uuid,
    matches: impl Fn(&'static str) -> bool,
) -> bool {
    let owners = ACTIVE_PROXY_SESSION_OWNERS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    owners.get(&session_id).is_some_and(|reasons| {
        reasons
            .iter()
            .any(|(reason, count)| *count > 0 && matches(reason))
    })
}

async fn wait_while(timeout: Duration, busy: impl Fn() -> bool) {
    let deadline = Instant::now() + timeout;
    while busy() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Ends what a session's own port carried, once the port has stopped
/// accepting. Work the API started in the session is left alone.
pub(crate) async fn end_session_port_work(
    state: &AppState,
    session: &Arc<SessionContext>,
) -> Result<()> {
    let session_id = session.id();
    // A request about to finish gets a moment to do so. Idle tunnels and
    // relays are not waited for: they end only when they are cut.
    wait_while(SESSION_PORT_CLOSE_WAIT, || {
        session_has_work_where(session_id, |reason| {
            [
                PROXY_WORK_HTTP_REQUEST,
                PROXY_WORK_STREAMED_RESPONSE,
                PROXY_WORK_CAPTURE_TASK,
            ]
            .contains(&reason)
        })
    })
    .await;
    // With one feed for each session, every tunnel, held request and
    // streamed response of the session came through this port.
    abort_session_port_connections(session_id);
    abort_session_tasks_where(session_id, |reason, _| {
        reason == PROXY_WORK_TUNNEL || reason == PROXY_WORK_PASSTHROUGH_TUNNEL
    });
    // After the tunnels: the row of a held request that came through one says
    // that its connection ended.
    abort_session_tasks_where(session_id, |reason, _| reason == PROXY_WORK_HTTP_REQUEST);
    signal_streamed_response_pumps(session_id);
    let relays = close_session_websocket_relays(
        state,
        session_id,
        "Closing the session's port closed the live WebSocket relay.",
    )
    .await;
    wait_while(SESSION_PORT_CLOSE_WAIT, || {
        !connections_where(|owner| owner == ConnectionOwner::SessionPort(session_id)).is_empty()
            || session_has_work_where(session_id, |reason| reason != PROXY_WORK_REPLAY)
    })
    .await;
    // What the cut requests held for a decision went with them.
    session.intercepts.discard_cancelled().await;
    session.response_intercepts.discard_cancelled().await;
    // A delete can follow at once only if no save is still pending.
    let flushed = flush_pending_persists_where(state, |id| id == session_id).await;
    relays.and(flushed)
}

/// `drain_proxy_connections` for the main listener alone: the connections it
/// accepted and the work of the session it records into. A session port and
/// its session are left as they are.
async fn drain_main_listener(default_session: Uuid, timeout: Duration) {
    let mine = move |owner| {
        owner == ConnectionOwner::MainListener
            || owner == ConnectionOwner::SessionTask(default_session)
    };
    let busy =
        || !connections_where(mine).is_empty() || session_has_active_proxy_work(default_session);
    wait_while(timeout, busy).await;
    for connection in connections_where(mine) {
        connection.abort();
    }
    wait_while(timeout, busy).await;
}

/// Waits for a session's in-flight proxy work, and if it is still busy at the
/// deadline, tells its streamed-response pumps to stop and waits again. A stream
/// that never ends — a server-sent event stream, a long poll — otherwise keeps a
/// session busy forever.
pub async fn wait_for_session_proxy_work_to_finish(session_id: Uuid, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while session_has_active_proxy_work(session_id) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let signaled_stream_pumps = if session_has_active_proxy_work(session_id) {
        signal_streamed_response_pumps(session_id)
    } else {
        0
    };
    if signaled_stream_pumps > 0 {
        let deadline = Instant::now() + timeout;
        while session_has_active_proxy_work(session_id) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    if session_has_active_proxy_work(session_id) {
        warn!(
            session_id = %session_id,
            signaled_stream_pumps,
            "flushing pending session snapshot while proxy activity is still running"
        );
    }
}

fn mark_persist_dirty_generation(session_id: Uuid, generation: u64) {
    let mut dirty = PERSIST_DIRTY_SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    dirty
        .entry(session_id)
        .and_modify(|existing| *existing = (*existing).max(generation))
        .or_insert(generation);
}

fn take_persist_dirty_if_generation(session_id: Uuid, generation: u64) -> bool {
    let mut dirty = PERSIST_DIRTY_SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if dirty
        .get(&session_id)
        .is_none_or(|dirty_generation| *dirty_generation > generation)
    {
        return false;
    }
    dirty.remove(&session_id);
    true
}

fn has_persist_dirty(session_id: Uuid) -> bool {
    let dirty = PERSIST_DIRTY_SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    dirty.contains_key(&session_id)
}

#[cfg(test)]
fn clear_trailing_persist(session_id: Uuid) {
    let mut scheduled = PERSIST_TRAILING_SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    scheduled.remove(&session_id);
}

fn clear_trailing_persist_if_generation(session_id: Uuid, generation: u64) -> bool {
    let mut scheduled = PERSIST_TRAILING_SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if scheduled.get(&session_id).copied() != Some(generation) {
        return false;
    }
    scheduled.remove(&session_id);
    true
}

/// How much of one WebSocket may wait to be recorded, in bytes.
const WEBSOCKET_RECORDER_ROOM: usize = 8 * 1024 * 1024;

enum WebSocketEvent {
    Open(WebSocketSessionRecord),
    Frame(WebSocketFrameRecord),
    Close {
        closed_at: chrono::DateTime<Utc>,
        duration_ms: u64,
        note: String,
        recorded: tokio::sync::oneshot::Sender<()>,
    },
}

/// Records a WebSocket in a task of its own, in the order things happened. A
/// record waits for the disk, and for seconds while a large session is saved.
/// The relay does not: a frame goes on at once.
#[derive(Clone)]
struct WebSocketRecorder {
    events: tokio::sync::mpsc::UnboundedSender<WebSocketEvent>,
    /// What is left of `WEBSOCKET_RECORDER_ROOM`.
    room: Arc<tokio::sync::Semaphore>,
    max_preview: usize,
    started: Instant,
}

impl WebSocketRecorder {
    fn start(
        state: &Arc<AppState>,
        session: &Arc<SessionContext>,
        id: Uuid,
        started: Instant,
    ) -> Self {
        let (events, mut waiting) = tokio::sync::mpsc::unbounded_channel();
        let recorder = Self {
            events,
            room: Arc::new(tokio::sync::Semaphore::new(WEBSOCKET_RECORDER_ROOM)),
            max_preview: state.config.body_preview_bytes,
            started,
        };
        let state = Arc::clone(state);
        let session = Arc::clone(session);
        let room = Arc::clone(&recorder.room);
        // Not a tracked task: a forced switch cuts those, and the frames that
        // wait here would go with it. Who ends a relay waits for `close`.
        tokio::spawn(async move {
            let mut next = None;
            let mut frame_index = 0;
            let mut closed = false;
            while let Some(event) = match next.take() {
                Some(event) => Some(event),
                None => waiting.recv().await,
            } {
                match event {
                    WebSocketEvent::Open(record) => {
                        if let Err(error) = session.open_websocket_capture(record).await {
                            warn!(
                                ?error,
                                websocket_id = %id,
                                "failed to journal captured WebSocket open"
                            );
                            mark_session_persist_pending(&state, &session);
                        }
                    }
                    WebSocketEvent::Frame(frame) => {
                        // Those that wait are written together, so that a busy
                        // socket and a quit do not wait for a write a frame.
                        let mut frames = vec![frame];
                        while let Ok(event) = waiting.try_recv() {
                            match event {
                                WebSocketEvent::Frame(frame) => frames.push(frame),
                                event => {
                                    next = Some(event);
                                    break;
                                }
                            }
                        }
                        let mut size = 0;
                        for frame in &mut frames {
                            frame.index = frame_index;
                            frame_index += 1;
                            size += websocket_frame_size(frame);
                        }
                        append_captured_websocket_frames(&state, &session, id, frames).await;
                        room.add_permits(size);
                    }
                    WebSocketEvent::Close {
                        closed_at,
                        duration_ms,
                        note,
                        recorded,
                    } => {
                        // The first one stands: a relay can be cut just as it
                        // ends, and a close is asked for again when the save
                        // after it failed.
                        if !closed {
                            closed = true;
                            if let Err(error) = session
                                .close_websocket_capture(id, closed_at, duration_ms, Some(note))
                                .await
                            {
                                warn!(
                                    ?error,
                                    websocket_id = %id,
                                    "failed to journal captured WebSocket close"
                                );
                                mark_session_persist_pending(&state, &session);
                            }
                        }
                        let _ = recorded.send(());
                    }
                }
            }
        });
        recorder
    }

    fn open(&self, record: WebSocketSessionRecord) {
        let _ = self.events.send(WebSocketEvent::Open(record));
    }

    /// Waits only while there is no room: one frame each way can be over it.
    async fn frame(&self, direction: WebSocketFrameDirection, message: &WebSocketMessage) {
        // Numbered when it is recorded.
        let Some(frame) = capture_websocket_frame(0, direction, message, self.max_preview) else {
            return;
        };
        let size = websocket_frame_size(&frame);
        if self.events.send(WebSocketEvent::Frame(frame)).is_ok() {
            if let Ok(room) = self.room.acquire_many(size as u32).await {
                room.forget();
            }
        }
    }

    /// Returns when the end is recorded, after every frame.
    async fn close(&self, note: String) {
        let (recorded, done) = tokio::sync::oneshot::channel();
        let _ = self.events.send(WebSocketEvent::Close {
            closed_at: Utc::now(),
            duration_ms: self.started.elapsed().as_millis() as u64,
            note,
            recorded,
        });
        let _ = done.await;
    }
}

fn websocket_frame_size(frame: &WebSocketFrameRecord) -> usize {
    std::mem::size_of::<WebSocketFrameRecord>() + frame.body_preview.len()
}

async fn append_captured_websocket_frames(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    id: Uuid,
    frames: Vec<WebSocketFrameRecord>,
) {
    match session.append_websocket_capture_frames(id, frames).await {
        Ok(true) if journal_compaction_due(session) => {
            mark_session_persist_pending(state, session);
        }
        Ok(_) => {}
        Err(error) => {
            warn!(
                ?error,
                websocket_id = %id,
                "failed to journal captured WebSocket frames"
            );
            mark_session_persist_pending(state, session);
        }
    }
}

async fn relay_websocket_session(
    on_upgrade: hyper::upgrade::OnUpgrade,
    server: ConnectedWebSocket,
    recorder: Option<WebSocketRecorder>,
) -> Result<String> {
    let upgraded = on_upgrade
        .await
        .context("client websocket upgrade did not complete")?;
    let (client_ws, client_pings) =
        crate::ws_pings::side_of_a_relay(TokioIo::new(upgraded), Vec::new(), Role::Server).await;
    let (upstream_ws, server_pings) =
        crate::ws_pings::side_of_a_relay(server.stream, server.read, Role::Client).await;

    let (mut client_sink, client_stream) = client_ws.split();
    let (mut upstream_sink, upstream_stream) = upstream_ws.split();
    let mut client_stream = client_stream.map_ok(|message| client_pings.as_sent(message));
    let mut upstream_stream = upstream_stream.map_ok(|message| server_pings.as_sent(message));
    let not_passed_on = AtomicUsize::new(0);
    let mut server_closed = true;
    let (by_client, end) = {
        // Each way on its own: a send can wait for the other side to be read.
        let mut from_client = std::pin::pin!(relay_websocket_frames(
            &mut client_stream,
            &mut upstream_sink,
            WebSocketFrameDirection::ClientToServer,
            recorder.as_ref(),
            &not_passed_on,
        ));
        let mut from_server = std::pin::pin!(relay_websocket_frames(
            &mut upstream_stream,
            &mut client_sink,
            WebSocketFrameDirection::ServerToClient,
            recorder.as_ref(),
            &not_passed_on,
        ));
        tokio::select! {
            ended = &mut from_client => {
                let end = ended.context("failed to relay client websocket frame upstream")?;
                if end.is_none() {
                    // The server may send more before its own close, or send none.
                    let rest = tokio::time::timeout(Duration::from_secs(2), from_server);
                    server_closed = rest.await.is_ok();
                }
                (true, end)
            }
            ended = &mut from_server => {
                (false, ended.context("failed to relay upstream websocket frame to client")?)
            }
        }
    };
    let mut close_note = match (by_client, end) {
        (true, Some(end)) => {
            if end == NOT_UTF8 {
                refuse_bad_text(&mut client_sink, &mut upstream_sink).await;
            }
            format!("Client websocket stream {end}")
        }
        (true, None) => {
            if let Err(error) = client_sink.close().await {
                warn!(?error, "failed to flush client websocket close reply");
            }
            if let Err(error) = upstream_sink.close().await {
                warn!(?error, "failed to flush upstream websocket close");
            }
            "Client initiated websocket close.".to_string()
        }
        (false, Some(end)) => {
            if end == NOT_UTF8 {
                refuse_bad_text(&mut upstream_sink, &mut client_sink).await;
            }
            format!("Upstream websocket stream {end}")
        }
        (false, None) => {
            if let Err(error) = upstream_sink.close().await {
                warn!(?error, "failed to flush upstream websocket close reply");
            }
            if let Err(error) = client_sink.close().await {
                warn!(?error, "failed to flush client websocket close");
            }
            "Upstream websocket closed the connection.".to_string()
        }
    };
    let not_passed_on = not_passed_on.into_inner();
    if not_passed_on > 0 {
        close_note.push_str(&format!(
            " {not_passed_on} of the frames came after a close and were not passed on."
        ));
    }
    if !server_closed {
        close_note.push_str(" The server sent no close within 2 seconds.");
    }

    Ok(close_note)
}

/// shortcut: the library that reads the frames gives no bytes of such a text;
/// relay frames as they are if somebody has to send a server one.
const NOT_UTF8: &str =
    "had text that is not UTF-8. It was not passed on, and Sniper ended the connection.";

/// Ends both sides of a relay as WebSocket has it for such a text. Without a
/// close frame the client saw a connection that died.
async fn refuse_bad_text(
    sender: &mut (impl Sink<WebSocketMessage, Error = TungsteniteError> + Unpin),
    other: &mut (impl Sink<WebSocketMessage, Error = TungsteniteError> + Unpin),
) {
    let why = CloseFrame {
        code: CloseCode::Invalid,
        reason: "text is not UTF-8".into(),
    };
    // Both at once and not for ever: a side that does not read takes no close.
    let closes = async {
        tokio::join!(
            sender.send(WebSocketMessage::Close(Some(why))),
            other.close()
        )
    };
    let Ok((first, second)) = tokio::time::timeout(Duration::from_secs(2), closes).await else {
        return;
    };
    for ended in [first, second] {
        if let Err(error) = ended {
            warn!(?error, "failed to close a websocket after a bad text");
        }
    }
}

/// Carries one way of a relay to its end: `None` once a close frame is passed
/// on, otherwise how the stream ended.
async fn relay_websocket_frames(
    from: &mut (impl Stream<Item = std::result::Result<WebSocketMessage, TungsteniteError>> + Unpin),
    to: &mut (impl Sink<WebSocketMessage, Error = TungsteniteError> + Unpin),
    direction: WebSocketFrameDirection,
    recorder: Option<&WebSocketRecorder>,
    not_passed_on: &AtomicUsize,
) -> std::result::Result<Option<String>, TungsteniteError> {
    while let Some(message) = from.next().await {
        let message = match message {
            Ok(message) => message,
            Err(TungsteniteError::Utf8) => return Ok(Some(NOT_UTF8.to_string())),
            Err(error) => return Ok(Some(format!("error: {error}"))),
        };
        if let Some(recorder) = recorder {
            recorder.frame(direction.clone(), &message).await;
        }
        let should_close = message.is_close();
        match to.send(message).await {
            // That side is closing, and the library sends it nothing more. What
            // still comes is for the history, up to this side's own close.
            Err(
                TungsteniteError::ConnectionClosed
                | TungsteniteError::AlreadyClosed
                | TungsteniteError::Protocol(ProtocolError::SendAfterClosing),
            ) => {
                if !should_close {
                    not_passed_on.fetch_add(1, Ordering::Relaxed);
                }
            }
            sent => sent?,
        }
        if should_close {
            return Ok(None);
        }
    }
    Ok(Some("ended.".to_string()))
}

fn capture_websocket_frame(
    index: usize,
    direction: WebSocketFrameDirection,
    message: &WebSocketMessage,
    max_preview: usize,
) -> Option<WebSocketFrameRecord> {
    let captured_at = Utc::now();
    let max_preview = max_preview.min(WEBSOCKET_CAPTURE_PREVIEW_BYTES);

    match message {
        WebSocketMessage::Text(text) => {
            let (preview, truncated) = websocket_text_preview(text, max_preview);
            Some(WebSocketFrameRecord {
                index,
                captured_at,
                direction,
                kind: WebSocketFrameKind::Text,
                body_preview: preview.to_string(),
                body_encoding: BodyEncoding::Utf8,
                body_size: text.len(),
                preview_truncated: truncated,
            })
        }
        WebSocketMessage::Binary(bytes) => Some(binary_frame_record(
            index,
            captured_at,
            direction,
            WebSocketFrameKind::Binary,
            bytes,
            max_preview,
        )),
        WebSocketMessage::Ping(bytes) => Some(binary_frame_record(
            index,
            captured_at,
            direction,
            WebSocketFrameKind::Ping,
            bytes,
            max_preview,
        )),
        WebSocketMessage::Pong(bytes) => Some(binary_frame_record(
            index,
            captured_at,
            direction,
            WebSocketFrameKind::Pong,
            bytes,
            max_preview,
        )),
        WebSocketMessage::Close(frame) => {
            let preview = frame
                .as_ref()
                .map(|frame| format!("{} {}", frame.code, frame.reason))
                .unwrap_or_else(|| "close".to_string());
            Some(WebSocketFrameRecord {
                index,
                captured_at,
                direction,
                kind: WebSocketFrameKind::Close,
                body_preview: preview,
                body_encoding: BodyEncoding::Utf8,
                // What was on the wire, not the words above: the code and the
                // reason, or nothing.
                body_size: frame.as_ref().map_or(0, |frame| 2 + frame.reason.len()),
                preview_truncated: false,
            })
        }
        _ => None,
    }
}

fn websocket_text_preview(text: &str, max_preview: usize) -> (&str, bool) {
    if text.len() <= max_preview {
        return (text, false);
    }

    let end = text
        .char_indices()
        .map(|(idx, ch)| idx + ch.len_utf8())
        .take_while(|end| *end <= max_preview)
        .last()
        .unwrap_or(0);
    (&text[..end], true)
}

fn binary_frame_record(
    index: usize,
    captured_at: chrono::DateTime<Utc>,
    direction: WebSocketFrameDirection,
    kind: WebSocketFrameKind,
    bytes: &[u8],
    max_preview: usize,
) -> WebSocketFrameRecord {
    let preview_len = max_preview.min(bytes.len());
    WebSocketFrameRecord {
        index,
        captured_at,
        direction,
        kind,
        body_preview: STANDARD.encode(&bytes[..preview_len]),
        body_encoding: BodyEncoding::Base64,
        body_size: bytes.len(),
        preview_truncated: bytes.len() > max_preview,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{HeaderRecord, TransactionRecord};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn synthetic_peer_response(status: u16, body: reqwest::Body) -> reqwest::Response {
        use reqwest::ResponseBuilderExt;
        http::Response::builder()
            .status(status)
            .url(url::Url::parse("https://example.com/final").unwrap())
            .body(body)
            .unwrap()
            .into()
    }

    fn enabled_peer_capture() -> FrozenSocketPeerCapture {
        FrozenSocketPeerCapture {
            eligible: true,
            route: Some(crate::upstream_proxy::UpstreamProxy::default().route_snapshot()),
        }
    }

    #[tokio::test]
    async fn socket_peer_loopback_buffered_and_streamed_forwarding_records_listener_endpoint() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-loopback-peer-capture");
        let session = state.session().await;
        let mut scanner = session.scanner.get_config().await;
        scanner.enabled = false;
        session.scanner.update_config(scanner).await;
        session
            .runtime
            .set_upstream_peer_capture_config(true, Some(1))
            .await;

        // Both literal-IP requests stay inside this ephemeral fixture. The
        // ordinary forwarding client disables environment proxies in apply().
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = listener.local_addr().unwrap();
        let upstream = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request_head = Vec::new();
                while !request_head.ends_with(b"\r\n\r\n") {
                    request_head.push(stream.read_u8().await.unwrap());
                    assert!(request_head.len() < 16 * 1024);
                }
                stream.write_all(
                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/plain\r\nContent-Length: 9\r\nConnection: close\r\n\r\nsynthetic",
                ).await.unwrap();
            }
        });

        let mut captured = Vec::new();
        for (buffered, path) in [(true, "/buffered"), (false, "/streamed")] {
            let rules = if buffered {
                // A non-matching response rule selects the production buffered
                // path without changing the fixture's headers or bytes.
                vec![crate::match_replace::MatchReplaceRule {
                    annotation_only_enabled: None,
                    annotation_note: None,
                    annotation_color: None,
                    id: Uuid::new_v4(),
                    enabled: true,
                    description: "Synthetic buffering selector".into(),
                    scope: crate::match_replace::MatchReplaceScope::Response,
                    target: crate::match_replace::MatchReplaceTarget::Body,
                    search: "fixture-no-match".into(),
                    replace: "unused".into(),
                    regex: false,
                    case_sensitive: true,
                    host_pattern: String::new(),
                    path_pattern: String::new(),
                    script: None,
                    used_in: None,
                }]
            } else {
                Vec::new()
            };
            session.match_replace.replace_all(rules).await;
            let request = Request::builder()
                .method("GET")
                .uri(format!("http://{upstream_addr}{path}"))
                .header(HOST, upstream_addr.to_string())
                .body(())
                .unwrap();
            let (parts, _) = request.into_parts();
            let absolute_uri = parts.uri.clone();
            let before = Utc::now();
            let response = tokio::time::timeout(
                Duration::from_secs(30),
                forward_http_request(
                    parts,
                    Bytes::new(),
                    None,
                    absolute_uri,
                    state.clone(),
                    session.clone(),
                    "127.0.0.1:40123".parse().unwrap(),
                    before,
                    Instant::now(),
                    false,
                ),
            )
            .await
            .unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            let body =
                tokio::time::timeout(Duration::from_secs(30), response.into_body().collect())
                    .await
                    .unwrap()
                    .unwrap()
                    .to_bytes();
            assert_eq!(body.as_ref(), b"synthetic");

            let rows = session
                .store
                .list(&crate::store::ListFilters::default())
                .await;
            let summary = rows.iter().find(|row| row.path == path).unwrap();
            let record = session.store.get(summary.id).await.unwrap();
            let peer = record.observed_socket_peer.as_ref().unwrap();
            assert_eq!(
                peer.source,
                crate::model::ObservedSocketPeerSource::HttpResponseRemoteAddr
            );
            assert_eq!(peer.route, ObservedSocketPeerRoute::Direct);
            assert_eq!(
                peer.address,
                Some(crate::model::ObservedSocketPeerAddress {
                    ip: upstream_addr.ip(),
                    port: upstream_addr.port(),
                })
            );
            assert!(peer.reason.is_none());
            assert!(peer.observed_at >= before && peer.observed_at <= Utc::now());
            assert!(peer.is_valid());
            assert_eq!(record.status, Some(503));
            assert_eq!(record.response.as_ref().unwrap().body_preview, "synthetic");
            assert!(serde_json::to_value(summary)
                .unwrap()
                .get("observed_socket_peer")
                .is_none());
            let full_json = serde_json::to_value(&record).unwrap();
            assert_eq!(
                full_json["observed_socket_peer"]["address"]["port"],
                upstream_addr.port()
            );
            captured.push((record.id, peer.clone()));
        }
        tokio::time::timeout(Duration::from_secs(30), upstream)
            .await
            .unwrap()
            .unwrap();
        drain_proxy_connections(Duration::from_secs(1)).await;
        let reloaded = state.sessions.load_context(session.id()).unwrap();
        for (id, peer) in captured {
            assert_eq!(
                reloaded.store.get(id).await.unwrap().observed_socket_peer,
                Some(peer)
            );
        }
        let _ = std::fs::remove_dir_all(data_dir);
    }

    fn synthetic_stream_context(
        state: Arc<AppState>,
        session: Arc<SessionContext>,
        response: &reqwest::Response,
        peer_capture: &FrozenSocketPeerCapture,
    ) -> StreamedRecordContext {
        StreamedRecordContext {
            request_color: None,
            response_rules: Vec::new(),
            _session_owner: remember_active_proxy_session_owner(
                session.id(),
                PROXY_WORK_STREAMED_RESPONSE,
            ),
            persist_generation: remember_persist_context(&session),
            state,
            session,
            record_id: None,
            _record_protection: None,
            started_at: Utc::now(),
            started: Instant::now(),
            method: "GET".into(),
            scheme: "https".into(),
            host: "example.com".into(),
            path: "/".into(),
            status: response.status(),
            request_capture: MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 1024),
            live_request: None,
            response_headers: response.headers().clone(),
            response_trailers: HeaderMap::new(),
            original_response_headers: None,
            notes: Vec::new(),
            original_request_capture: None,
            request_version: Some(Version::HTTP_11),
            response_version: response.version(),
            observed_socket_peer: peer_capture.observe_response(response),
            client_address: None,
            max_preview: 1024,
        }
    }

    #[tokio::test]
    async fn socket_peer_survives_synthetic_stream_body_failure_and_pause() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-synthetic-peer-stream-error");
        let session = state.session().await;
        let mut scanner = session.scanner.get_config().await;
        scanner.enabled = false;
        session.scanner.update_config(scanner).await;
        let response = synthetic_peer_response(
            503,
            reqwest::Body::wrap_stream(futures_util::stream::iter([Err::<Bytes, _>(
                std::io::Error::other("synthetic stream body failure"),
            )])),
        );
        let mut context = synthetic_stream_context(
            state.clone(),
            session.clone(),
            &response,
            &enabled_peer_capture(),
        );
        let observed_socket_peer = context.observed_socket_peer.clone();
        context.insert_provisional_record().await;
        let record_id = context.record_id.unwrap();
        session
            .runtime
            .update(crate::runtime::RuntimeSettingsUpdate {
                http_capture_enabled: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            stream_upstream_response_body(response, Bytes::new(), context)
                .await
                .collect()
                .await
                .is_err()
        );
        let completed = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let record = session.store.get(record_id).await.unwrap();
                if record
                    .notes
                    .iter()
                    .any(|note| note.contains("Failed to read upstream response body:"))
                {
                    break record;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(completed.observed_socket_peer, observed_socket_peer);
        assert_eq!(completed.status, Some(503));
        drain_proxy_connections(Duration::from_secs(1)).await;
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // hyper drops the work of a request when its client goes.
    #[tokio::test]
    async fn a_client_that_leaves_while_its_row_is_written_still_has_one() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-left-while-written");
        let session = state.session().await;
        let rows = |count: usize| {
            let session = session.clone();
            async move {
                tokio::time::timeout(Duration::from_secs(30), async {
                    while session.store.snapshot(None).await.len() != count {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .unwrap_or_else(|_| panic!("row {count} is missing"));
            }
        };

        let record = captured_transaction("example.com");
        let left = store_record_and_scan(&state, &session, record).now_or_never();
        assert!(left.is_none(), "it was written before the client left");
        rows(1).await;

        let response = synthetic_peer_response(200, "body".into());
        let context = synthetic_stream_context(
            state.clone(),
            session.clone(),
            &response,
            &enabled_peer_capture(),
        );
        let left = stream_upstream_response_body(response, Bytes::new(), context).now_or_never();
        assert!(left.is_none(), "it was written before the client left");
        rows(2).await;
        drain_proxy_connections(Duration::from_secs(1)).await;
        let _ = std::fs::remove_dir_all(data_dir);
    }

    /// What hyper hands over, without the connection that it came by.
    fn read_request(
        state: &Arc<AppState>,
        session: &Arc<SessionContext>,
        request: axum::http::request::Builder,
        scheme: &'static str,
        tunnel: Option<&str>,
    ) -> ReadRequest {
        let cut = IfCut {
            note: Some(CLIENT_LEFT_AT_ONCE_NOTE),
            session: Some(session.clone()),
            body: Bytes::new(),
        };
        ReadRequest {
            state: state.clone(),
            client: request.body(()).unwrap().into_parts().0,
            scheme,
            tunnel: tunnel.map(str::to_string),
            started: (Utc::now(), Instant::now()),
            cut: Arc::new(Mutex::new(cut)),
        }
    }

    #[tokio::test]
    async fn a_client_that_leaves_while_its_row_is_written_has_no_second_one() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-left-one-row");
        let session = state.session().await;
        let request = Request::get("http://sniper/").header(HOST, "sniper");
        let read = read_request(&state, &session, request, "http", None);
        let stored = store_record_and_scan(&state, &session, captured_transaction("sniper"));
        let left = read.until_answered(stored).now_or_never();
        assert!(left.is_none(), "it was written before the client left");
        // The second one took some milliseconds.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let rows = session.store.snapshot(None).await;
        let notes: Vec<_> = rows.iter().map(|row| row.notes.clone()).collect();
        assert_eq!(notes, [Vec::<String>::new()]);
        drain_proxy_connections(Duration::from_secs(1)).await;
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A program that polls the proxy's own port and does not read the answer
    // got a row each time, past the list that gives each refusal one.
    #[tokio::test]
    async fn a_refused_request_whose_client_leaves_at_once_has_no_row() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-left-refused");
        let session = state.session().await;
        let blocks = crate::runtime::RuntimeSettingsUpdate {
            scope_patterns: Some(vec!["127.0.0.1".to_string(), "*.example.com".to_string()]),
            excluded_scope_patterns: Some(vec!["out.example.com".to_string()]),
            block_out_of_scope: Some(true),
            ..Default::default()
        };
        session.runtime.update(blocks).await.unwrap();
        let own = state.own_listeners();
        own.set_main("127.0.0.1:18943".parse().unwrap());
        own.set_ui("127.0.0.1:18944".parse().unwrap());
        let _relay = own.guard_capture_listener("127.0.0.1:18945".parse().unwrap());
        let (here, elsewhere) = ("127.0.0.1", "192.0.2.10");
        for (client, url, host) in [
            (here, "http://127.0.0.1:18943/poll", ""),
            (here, "http://out.example.com/poll", ""),
            (here, "http://shop.example.com/poll", "out.example.com"),
            (elsewhere, "http://127.0.0.1:18944/poll", ""),
            (elsewhere, "http://127.0.0.1:18945/poll", ""),
            // The last ones are no refusals.
            (here, "http://127.0.0.1:18945/relay", ""),
            (elsewhere, "http://shop.example.com/shop", ""),
        ] {
            let mut request = Request::get(url);
            if !host.is_empty() {
                request = request.header(HOST, host);
            }
            let client = Arc::new(ClientConnection {
                address: client.parse().unwrap(),
                clients: Mutex::default(),
            });
            let read = read_request(&state, &session, request, "http", None);
            CLIENT_CONNECTION.scope(client, async { drop(read) }).await;
        }
        tokio::time::timeout(Duration::from_secs(30), async {
            while session.store.snapshot(None).await.len() < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        // One of the others would come now.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let rows = session.store.snapshot(None).await;
        let mut paths: Vec<_> = rows.iter().map(|row| &*row.path).collect();
        paths.sort();
        assert_eq!(paths, ["/relay", "/shop"]);
        // The row that says why is still to come.
        assert!(lists_refusal(&session, "GET", "127.0.0.1:18943", "/poll").await);
        drain_proxy_connections(Duration::from_secs(1)).await;
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // In a tunnel `:authority` is the site that is asked for, and not where the
    // request goes.
    #[tokio::test]
    async fn an_http2_request_that_is_cut_has_the_server_of_its_tunnel_in_its_row() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-left-in-tunnel");
        let session = state.session().await;
        for tunnel in ["gw.example.com:8443", "192.0.2.10:443"] {
            let request = Request::get("https://shop.example.com/cart?id=1");
            let request = request.version(Version::HTTP_2);
            let mut read = read_request(&state, &session, request, "https", Some(tunnel));
            let gateway = tunnel.split(':').next().unwrap();
            let asked = AskedName::in_tunnel_to(gateway, "shop.example.com").unwrap();
            read.client.extensions.insert(asked);
            drop(read);
            let row = tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    let rows = session.store.snapshot(None).await;
                    if let Some(row) = rows.into_iter().find(|row| row.host == tunnel) {
                        break row;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            });
            let row = row.await;
            let row = row.unwrap_or_else(|_| panic!("no row says {tunnel}"));
            let host = &row.request.headers[0];
            assert_eq!((&*host.name, &*host.value), ("host", "shop.example.com"));
            assert_eq!((&*row.scheme, &*row.path), ("https", "/cart?id=1"));
        }
        assert_eq!(session.store.snapshot(None).await.len(), 2);
        drain_proxy_connections(Duration::from_secs(1)).await;
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn a_blocked_host_is_listed_however_much_else_was_refused() {
        let listed = ListedRefusals::default();
        for path in 0..2 * ListedRefusals::LIMIT {
            listed.first("GET", "example.com", &format!("/{path}"));
        }
        assert!(!listed.first("GET", "example.com", "/one-more"));
        for host in 0..2 * ListedRefusals::LIMIT {
            assert!(listed.first_host(&format!("{host}.example.com"), "request"));
        }
        assert!(!listed.first_host("1.example.com", "request"));
        assert!(listed.first_host("1.example.com", "tunnel"));
    }

    #[tokio::test]
    async fn socket_peer_does_not_appear_when_paused_stream_is_inserted_after_resume() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-synthetic-peer-stream-resume");
        let session = state.session().await;
        let mut scanner = session.scanner.get_config().await;
        scanner.enabled = false;
        session.scanner.update_config(scanner).await;
        session
            .runtime
            .set_upstream_peer_capture_config(true, Some(1))
            .await;
        session
            .runtime
            .update(crate::runtime::RuntimeSettingsUpdate {
                http_capture_enabled: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        let peer_capture = SocketPeerCapture::ForwardedHttp(
            crate::upstream_proxy::UpstreamProxy::default().route_snapshot(),
        )
        .freeze(&session)
        .await;
        let response = synthetic_peer_response(200, reqwest::Body::from("synthetic"));
        let mut context =
            synthetic_stream_context(state.clone(), session.clone(), &response, &peer_capture);
        context.insert_provisional_record().await;
        assert!(context.record_id.is_none());
        session
            .runtime
            .update(crate::runtime::RuntimeSettingsUpdate {
                http_capture_enabled: Some(true),
                ..Default::default()
            })
            .await
            .unwrap();
        context.store(b"synthetic", 9).await;
        let rows = session
            .store
            .list(&crate::store::ListFilters::default())
            .await;
        assert_eq!(rows.len(), 1);
        let record = session.store.get(rows[0].id).await.unwrap();
        assert!(record.observed_socket_peer.is_none());
        drain_proxy_connections(Duration::from_secs(1)).await;
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // Every answer had a row for its head and an update for its body, and each was
    // written to the journal, synced and encoded on its own.
    #[tokio::test]
    async fn an_answer_that_is_here_at_once_is_written_once() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-one-row");
        let session = state.session().await;
        let peer_capture = SocketPeerCapture::Disabled.freeze(&session).await;
        let written = || {
            let journal = session.storage_dir().join("transactions.journal");
            let journal = std::fs::read_to_string(journal).unwrap();
            let kind = |line| {
                serde_json::from_str::<serde_json::Value>(line).unwrap()["type"]
                    .as_str()
                    .unwrap()
                    .to_string()
            };
            journal.lines().map(kind).collect::<Vec<_>>()
        };
        let listed = || async {
            let rows = session.store.snapshot(None).await;
            let row = rows[0].clone();
            let body = row.response.unwrap().body_preview;
            let open = row
                .notes
                .iter()
                .any(|it| it == crate::session::STREAMING_NOTE);
            (rows.len(), body, open)
        };
        let answer = |response: reqwest::Response| {
            let context =
                synthetic_stream_context(state.clone(), session.clone(), &response, &peer_capture);
            stream_upstream_response_body(response, Bytes::new(), context)
        };

        let body = answer(synthetic_peer_response(200, reqwest::Body::from("short"))).await;
        assert_eq!(listed().await, (1, "short".to_string(), false));
        assert_eq!(body.collect().await.unwrap().to_bytes(), "short");
        assert_eq!(written(), ["insert"]);

        // One that takes its time has a row from its head on.
        let (send, frames) = tokio::sync::mpsc::unbounded_channel::<std::io::Result<Bytes>>();
        let frames = futures_util::stream::unfold(frames, |mut frames| async {
            Some((frames.recv().await?, frames))
        });
        let slow = synthetic_peer_response(200, reqwest::Body::wrap_stream(frames));
        send.send(Ok("first ".into())).unwrap();
        let body = answer(slow).await;
        assert_eq!(listed().await, (2, String::new(), true));
        send.send(Ok("last".into())).unwrap();
        drop(send);
        assert_eq!(body.collect().await.unwrap().to_bytes(), "first last");
        drain_proxy_connections(Duration::from_secs(30)).await;
        assert_eq!(listed().await, (2, "first last".to_string(), false));
        assert_eq!(written(), ["insert", "insert", "update"]);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // Whoever tests a chat or a feed saw an empty body for as long as it was open.
    #[tokio::test]
    async fn the_row_of_an_open_answer_has_what_has_come_so_far() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-open-answer");
        let session = state.session().await;
        let peer_capture = SocketPeerCapture::Disabled.freeze(&session).await;
        let (send, frames) = tokio::sync::mpsc::unbounded_channel::<std::io::Result<Bytes>>();
        let frames = futures_util::stream::unfold(frames, |mut frames| async {
            Some((frames.recv().await?, frames))
        });
        let answer = synthetic_peer_response(200, reqwest::Body::wrap_stream(frames));
        let mut context =
            synthetic_stream_context(state.clone(), session.clone(), &answer, &peer_capture);
        context.request_capture =
            MessageRecord::from_headers_and_body(&HeaderMap::new(), b"question", 1024);
        let body = stream_upstream_response_body(answer, Bytes::new(), context).await;
        let mut body = body.into_data_stream();
        let id = session.store.snapshot(None).await[0].id;
        let shown = || async {
            let row = session.store.get(id).await.unwrap();
            let open = (row.notes.iter()).any(|note| note == crate::session::STREAMING_NOTE);
            let answer = row.response.unwrap();
            assert!(answer.body_size == 0 || answer.preview_truncated == open);
            assert_eq!(row.request.body_preview, "question");
            (answer.body_preview, answer.body_size, open)
        };
        let kept = || async {
            let row = session.store.snapshot(None).await[0].clone();
            (row.response.unwrap().body_preview, row.duration_ms)
        };
        let journal = session.storage_dir().join("transactions.journal");
        let written = || std::fs::read_to_string(&journal).unwrap();
        assert_eq!(shown().await, (String::new(), 0, true));
        let (at_first, saved_at_first) = (kept().await, written());

        // The second event ends in the middle of its last character.
        let events = ["data: one\n\n", "data: caf\u{e9}"].map(str::as_bytes);
        let (last, second) = events[1].split_last().unwrap();
        for (event, text) in [
            (events[0], "data: one\n\n"),
            (second, "data: one\n\ndata: caf"),
            (&[*last][..], "data: one\n\ndata: caf\u{e9}"),
        ] {
            send.send(Ok(Bytes::copy_from_slice(event))).unwrap();
            body.next().await.unwrap().unwrap();
            let size = shown().await.1;
            assert_eq!(shown().await, (text.to_string(), size, true));
        }
        assert_eq!(shown().await.1, 22);
        // The text is on screen, and a search of the bodies does not read it.
        let search = crate::store::BodySearchRequest {
            value: "data: one".into(),
            sides: Default::default(),
            case_sensitive: false,
            max_matches: 50,
            byte_budget: 10_000_000,
            context_bytes: 48,
        };
        let filters = Default::default();
        let found = session.store.search_bodies(&filters, &search).await;
        assert_eq!((found.partly_searched, found.complete), (1, false));
        // Nothing is written or kept for an event: it is all said at the end.
        assert_eq!((kept().await, written()), (at_first, saved_at_first));

        // A save in the middle leaves the request on disk alone.
        state.persist_active_session().await.unwrap();
        assert_eq!(
            shown().await,
            ("data: one\n\ndata: caf\u{e9}".into(), 22, true)
        );

        drop(send);
        assert!(body.next().await.is_none());
        drain_proxy_connections(Duration::from_secs(30)).await;
        assert_eq!(
            shown().await,
            ("data: one\n\ndata: caf\u{e9}".into(), 22, false)
        );
        let found = session.store.search_bodies(&filters, &search).await;
        assert_eq!((found.match_count, found.complete), (1, true));
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn a_row_cleared_while_its_response_runs_does_not_come_back() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-cleared-stream");
        let session = state.session().await;
        let response = synthetic_peer_response(200, reqwest::Body::from("synthetic"));
        let peer_capture = SocketPeerCapture::Disabled.freeze(&session).await;
        let mut context =
            synthetic_stream_context(state.clone(), session.clone(), &response, &peer_capture);
        context.insert_provisional_record().await;
        assert!(session
            .store
            .get(context.record_id.unwrap())
            .await
            .is_some());
        session.store.delete_all().await.unwrap();
        context.store(b"synthetic", 9).await;
        let rows = session
            .store
            .list(&crate::store::ListFilters::default())
            .await;
        assert!(rows.is_empty(), "{rows:?}");
        drain_proxy_connections(Duration::from_secs(1)).await;
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // The list of running work is the process's. A drain in one test cut the
    // work of those beside it, and a row that they waited for was never stored.
    #[tokio::test]
    async fn a_drain_leaves_the_work_of_a_test_beside_it() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let (started, is_started) = std::sync::mpsc::channel();
        let beside = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().build();
            runtime.unwrap().block_on(async move {
                let (done, ended) = tokio::sync::oneshot::channel();
                spawn_tracked_proxy_task(Uuid::new_v4(), "test", async move {
                    let _ = released.await;
                    let _ = done.send(());
                });
                started.send(()).unwrap();
                ended.await.is_ok()
            })
        });
        is_started.recv().unwrap();
        drain_proxy_connections(Duration::from_millis(50)).await;
        let _ = release.send(());
        assert!(
            beside.join().unwrap(),
            "the drain cut the other test's work"
        );
    }

    // A server can sign in the connection and not the request, as NTLM does.
    #[tokio::test]
    async fn two_sessions_do_not_share_a_connection_to_a_server() {
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", upstream.local_addr().unwrap());
        let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = accepted.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = upstream.accept().await.unwrap();
                counted.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut request = [0; 4096];
                    while socket.read(&mut request).await.is_ok_and(|read| read > 0) {
                        let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
                        let _ = socket.write_all(answer).await;
                    }
                });
            }
        });
        let sessions = [Uuid::new_v4(), Uuid::new_v4()];
        for (session, connections) in [(sessions[0], 1), (sessions[0], 1), (sessions[1], 2)] {
            let client = super::build_client(session, true, &Default::default()).unwrap();
            client
                .get(&url)
                .send()
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap();
            assert_eq!(accepted.load(Ordering::SeqCst), connections);
        }
    }

    #[tokio::test]
    async fn socket_peer_eligibility_is_frozen_across_toggle_pause_and_retry() {
        let (state, data_dir) = test_proxy_state("sniper-synthetic-peer-policy");
        let session = state.session().await;
        let forward = || {
            SocketPeerCapture::ForwardedHttp(
                crate::upstream_proxy::UpstreamProxy::default().route_snapshot(),
            )
        };
        let off_at_start = forward().freeze(&session).await;
        session
            .runtime
            .set_upstream_peer_capture_config(true, Some(1))
            .await;
        let on_at_start = forward().freeze(&session).await;
        let mut excluded = SocketPeerCapture::Disabled.freeze(&session).await;
        session
            .runtime
            .set_upstream_peer_capture_config(false, Some(2))
            .await;

        let response = synthetic_peer_response(503, reqwest::Body::from("synthetic"));
        assert!(off_at_start.observe_response(&response).is_none());
        assert!(on_at_start.observe_response(&response).is_some());
        assert!(excluded.observe_response(&response).is_none());
        excluded.use_attempt(crate::upstream_proxy::UpstreamProxy::default().route_snapshot());
        assert!(excluded.observe_response(&response).is_none());

        session
            .runtime
            .set_upstream_peer_capture_config(true, Some(3))
            .await;
        session
            .runtime
            .update(crate::runtime::RuntimeSettingsUpdate {
                http_capture_enabled: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        let mut paused_at_start = forward().freeze(&session).await;
        session
            .runtime
            .update(crate::runtime::RuntimeSettingsUpdate {
                http_capture_enabled: Some(true),
                ..Default::default()
            })
            .await
            .unwrap();
        let retry_proxy = crate::upstream_proxy::UpstreamProxy {
            enabled: true,
            url: "socks5h://192.0.2.1:1080".into(),
            ..Default::default()
        };
        paused_at_start.use_attempt(retry_proxy.route_snapshot());
        assert!(paused_at_start.observe_response(&response).is_none());
        assert!(forward()
            .freeze(&session)
            .await
            .observe_response(&response)
            .is_some());

        let mut retried = on_at_start;
        retried.use_attempt(retry_proxy.route_snapshot());
        let observation = retried.observe_response(&response).unwrap();
        assert_eq!(observation.route, ObservedSocketPeerRoute::SocksProxy);
        assert_eq!(
            observation.reason,
            Some(crate::model::ObservedSocketPeerReason::RemoteAddrUnavailable)
        );
        assert!(observation.address.is_none());
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn socket_peer_uses_response_url_and_original_attempt_snapshot() {
        let mut proxy = crate::upstream_proxy::UpstreamProxy {
            enabled: true,
            url: "http://192.0.2.1:8080".into(),
            bypass_hosts: vec!["example.com".into()],
            ..Default::default()
        };
        let frozen = FrozenSocketPeerCapture {
            eligible: true,
            route: Some(proxy.route_snapshot()),
        };
        proxy.bypass_hosts.clear();
        let response = synthetic_peer_response(200, reqwest::Body::from("synthetic"));
        assert_eq!(
            frozen.observe_response(&response).unwrap().route,
            ObservedSocketPeerRoute::Direct
        );
    }

    #[tokio::test]
    async fn socket_peer_survives_buffered_body_and_encoding_failure() {
        let (state, data_dir) = test_proxy_state("sniper-synthetic-peer-buffered");
        let session = state.session().await;
        let normal = synthetic_peer_response(503, reqwest::Body::from("synthetic"));
        let failing_body =
            reqwest::Body::wrap_stream(futures_util::stream::iter([Err::<Bytes, _>(
                std::io::Error::other("synthetic body failure"),
            )]));
        let body_failure = synthetic_peer_response(200, failing_body);
        use reqwest::ResponseBuilderExt;
        let encoding_failure = http::Response::builder()
            .status(200)
            .url(url::Url::parse("https://example.com/final").unwrap())
            .header(TRANSFER_ENCODING, "gzip")
            .body(reqwest::Body::from("synthetic"))
            .unwrap()
            .into();
        for (response, expected_status) in
            [(normal, 503), (body_failure, 200), (encoding_failure, 502)]
        {
            let before = Utc::now();
            let record = captured_transaction("example.com");
            let request = record.editable_request();
            let exchange = finish_buffered_http_exchange(
                state.clone(),
                session.clone(),
                request,
                Method::GET,
                "/".into(),
                before,
                Instant::now(),
                Vec::new(),
                record.request,
                None,
                Some(Version::HTTP_11),
                Uri::from_static("https://example.com/"),
                Ok(response),
                "",
                None,
                None,
                enabled_peer_capture(),
                Vec::new(),
            )
            .await;
            assert_eq!(exchange.record.status, Some(expected_status));
            let peer = exchange.record.observed_socket_peer.as_ref().unwrap();
            assert_eq!(peer.route, ObservedSocketPeerRoute::Direct);
            assert!(peer.observed_at >= before && peer.observed_at <= Utc::now());
            assert!(peer.is_valid());
        }
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn socket_peer_is_absent_before_upstream_headers() {
        let (state, data_dir) = test_proxy_state("sniper-synthetic-peer-presend");
        let session = state.session().await;
        let record = captured_transaction("example.com");
        let request = record.editable_request();
        let error = reqwest::Client::new()
            .get("invalid URL")
            .build()
            .unwrap_err();
        let exchange = finish_buffered_http_exchange(
            state,
            session,
            request,
            Method::GET,
            "/".into(),
            Utc::now(),
            Instant::now(),
            Vec::new(),
            record.request,
            None,
            Some(Version::HTTP_11),
            Uri::from_static("https://example.com/"),
            Err(error),
            "",
            None,
            None,
            enabled_peer_capture(),
            Vec::new(),
        )
        .await;
        assert!(exchange.record.observed_socket_peer.is_none());
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn streamed_completion_preserves_inserted_observation_and_summary_privacy() {
        let peer = ObservedSocketPeer::from_remote_addr(
            Utc::now(),
            ObservedSocketPeerRoute::Direct,
            Some("192.0.2.1:443".parse().unwrap()),
        );
        let mut stored =
            captured_transaction("example.com").with_observed_socket_peer(Some(peer.clone()));
        let mut completion = stored.clone();
        completion.status = Some(502);
        completion.notes.push("synthetic body failure".into());
        completion.observed_socket_peer = None;
        apply_streamed_record_update(&mut stored, &completion);
        assert_eq!(stored.observed_socket_peer, Some(peer.clone()));
        assert_eq!(stored.status, Some(502));
        assert!(serde_json::to_value(stored.summary())
            .unwrap()
            .get("observed_socket_peer")
            .is_none());
        let another = captured_transaction("example.com").with_observed_socket_peer(Some(peer));
        assert_ne!(another.id, stored.id);
        assert_eq!(another.observed_socket_peer, stored.observed_socket_peer);
    }

    fn record(name: &str, value: &str) -> HeaderRecord {
        HeaderRecord {
            name: name.to_string(),
            value: value.to_string(),
        }
    }

    #[test]
    fn close_delimited_detection_follows_response_framing() {
        let mut headers = HeaderMap::new();
        assert!(response_body_is_close_delimited(Version::HTTP_11, &headers));

        // HTTP/2 always frames the end of the body explicitly.
        assert!(!response_body_is_close_delimited(Version::HTTP_2, &headers));

        headers.insert(CONTENT_LENGTH, HeaderValue::from_static("10"));
        assert!(!response_body_is_close_delimited(
            Version::HTTP_11,
            &headers
        ));

        headers.remove(CONTENT_LENGTH);
        headers.insert(TRANSFER_ENCODING, HeaderValue::from_static("chunked"));
        assert!(!response_body_is_close_delimited(
            Version::HTTP_11,
            &headers
        ));
    }

    #[test]
    fn unexpected_eof_is_found_through_the_error_source_chain() {
        #[derive(Debug)]
        struct Wrapper(std::io::Error);

        impl std::fmt::Display for Wrapper {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(formatter, "error reading a body from connection")
            }
        }

        impl std::error::Error for Wrapper {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }

        // Matches the chain rustls/hyper/reqwest produce for a peer that drops
        // TCP without a close_notify.
        let nested = Wrapper(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "peer closed connection without sending TLS close_notify",
        ));
        assert!(is_unexpected_eof(&nested));

        let reset = Wrapper(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "connection reset by peer",
        ));
        assert!(!is_unexpected_eof(&reset));
    }

    // rustls implements neither static-RSA key exchange nor CBC suites, so a server
    // offering only those fails the handshake and the proxy returned a bare 502 for
    // a host every browser on the machine could reach. The retry is gated on a
    // connect-class failure over https; anything else must not pay for a second
    // attempt. Uses a refused loopback port so the test stays off the network.
    #[tokio::test]
    async fn a_refused_https_connection_is_retried_over_the_platform_tls_stack() {
        let client = super::build_client(Uuid::new_v4(), true, &Default::default()).unwrap();
        let error = client
            .get("https://127.0.0.1:1/")
            .send()
            .await
            .expect_err("port 1 on loopback must refuse");

        assert!(error.is_connect(), "expected a connect-class failure");
        assert!(super::should_retry_over_legacy_tls(&error, Some("https")));
        // Plain HTTP has no handshake to fall back for.
        assert!(!super::should_retry_over_legacy_tls(&error, Some("http")));
        assert!(!super::should_retry_over_legacy_tls(&error, None));

        // The chain has to add something the top-level message does not, or the
        // operator is back to guessing why the upstream refused them.
        let described = super::describe_upstream_error(error, "https://127.0.0.1:1/");
        assert!(
            described.contains("(os error"),
            "error chain added nothing: {described}"
        );
    }

    #[test]
    fn a_legacy_tls_client_can_be_built() {
        assert!(
            super::build_legacy_tls_client(true, &Default::default(), None, None, None, None)
                .is_some()
        );
        assert!(
            super::build_legacy_tls_client(false, &Default::default(), None, None, None, None)
                .is_some()
        );
    }

    /// A server that reads the request and then says nothing.
    async fn silent_upstream() -> SocketAddr {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buffer = [0u8; 4096];
                    let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut buffer).await;
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    drop(socket);
                });
            }
        });
        address
    }

    const SHORT_LIMITS: super::RequestTimeouts = super::RequestTimeouts {
        connect: Duration::from_secs(30),
        idle: Duration::from_millis(300),
        total: Duration::from_secs(60),
    };

    #[test]
    fn replay_waits_two_minutes_for_a_silent_server_and_five_for_any_answer() {
        assert_eq!(super::REPLAY_TIMEOUTS.connect, Duration::from_secs(10));
        assert_eq!(super::REPLAY_TIMEOUTS.idle, Duration::from_secs(120));
        assert_eq!(super::REPLAY_TIMEOUTS.total, Duration::from_secs(300));
    }

    #[tokio::test]
    async fn a_replay_to_a_server_that_stays_silent_ends_at_the_idle_limit() {
        let address = silent_upstream().await;
        let request = editable_request(&address.to_string());
        let client = super::build_replay_client(
            false,
            &Default::default(),
            &request,
            None,
            None,
            SHORT_LIMITS,
            None,
            None,
        )
        .unwrap();
        let started = Instant::now();
        let error = client
            .get(format!("http://{address}/"))
            .send()
            .await
            .unwrap_err();
        assert!(error.is_timeout(), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the idle limit ended it, not the total"
        );
    }

    // The retry over the platform TLS stack is a second client: it once had
    // only a connect limit, so a server that took the retry and went silent
    // kept a Replay tab sending for good.
    #[tokio::test]
    async fn the_legacy_tls_retry_keeps_the_limits_of_the_first_attempt() {
        let address = silent_upstream().await;
        let client = super::build_legacy_tls_client(
            false,
            &Default::default(),
            Some(SHORT_LIMITS),
            None,
            None,
            None,
        )
        .unwrap();
        let started = Instant::now();
        let error = client
            .get(format!("http://{address}/"))
            .send()
            .await
            .unwrap_err();
        assert!(error.is_timeout(), "{error}");
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    #[tokio::test]
    async fn a_response_that_never_stops_trickling_ends_at_the_total_limit() {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 4096];
            let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut buffer).await;
            let head = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
            let _ = tokio::io::AsyncWriteExt::write_all(&mut socket, head).await;
            // A byte every 100 ms: never idle, never finished.
            loop {
                if tokio::io::AsyncWriteExt::write_all(&mut socket, b"1\r\na\r\n")
                    .await
                    .is_err()
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
        let limits = super::RequestTimeouts {
            connect: Duration::from_secs(2),
            idle: Duration::from_secs(1),
            total: Duration::from_millis(1500),
        };
        let request = editable_request(&address.to_string());
        let client = super::build_replay_client(
            false,
            &Default::default(),
            &request,
            None,
            None,
            limits,
            None,
            None,
        )
        .unwrap();
        let started = Instant::now();
        let response = client
            .get(format!("http://{address}/"))
            .send()
            .await
            .unwrap();
        let (body, cut) = super::read_response_body_limited(response, 1 << 20, true).await;
        let error = cut.expect_err("the body has no end");
        assert!(body.starts_with(b"aa"), "what came is kept");
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(1400) && elapsed < Duration::from_secs(30),
            "{elapsed:?}"
        );
        assert!(format!("{error:#}").contains("timed out"), "{error:#}");
    }

    #[test]
    fn proxy_accept_retry_delay_backs_off_and_caps() {
        assert_eq!(
            next_proxy_accept_retry_delay(PROXY_ACCEPT_RETRY_INITIAL_DELAY),
            Duration::from_millis(100)
        );
        assert_eq!(
            next_proxy_accept_retry_delay(Duration::from_millis(800)),
            PROXY_ACCEPT_RETRY_MAX_DELAY
        );
        assert_eq!(
            next_proxy_accept_retry_delay(PROXY_ACCEPT_RETRY_MAX_DELAY),
            PROXY_ACCEPT_RETRY_MAX_DELAY
        );
    }

    #[test]
    fn transfer_encoding_validation_allows_identity_and_plain_chunked() {
        let mut headers = HeaderMap::new();
        assert!(validate_supported_transfer_encoding(&headers).is_ok());

        headers.insert(TRANSFER_ENCODING, HeaderValue::from_static("chunked"));
        assert!(validate_supported_transfer_encoding(&headers).is_ok());
    }

    #[test]
    fn transfer_encoding_validation_rejects_unsupported_coding_chains() {
        let mut headers = HeaderMap::new();
        headers.insert(TRANSFER_ENCODING, HeaderValue::from_static("gzip, chunked"));

        let error = validate_supported_transfer_encoding(&headers).unwrap_err();

        assert!(error.contains("gzip, chunked"));
    }

    fn editable_request(host: &str) -> EditableRequest {
        EditableRequest {
            scheme: "https".to_string(),
            host: host.to_string(),
            method: "GET".to_string(),
            path: "/".to_string(),
            headers: vec![record("Host", host)],
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        }
    }

    fn message_record_with_sizes(
        body_size: usize,
        decoded_body_size: Option<usize>,
        content_decoded: bool,
    ) -> MessageRecord {
        MessageRecord {
            headers: Vec::new(),
            body_preview: String::new(),
            body_encoding: BodyEncoding::Utf8,
            body_size,
            decoded_body_size,
            preview_truncated: true,
            content_type: None,
            content_decoded,
        }
    }

    fn test_proxy_state(name: &str) -> (Arc<AppState>, std::path::PathBuf) {
        let data_dir = std::env::temp_dir().join(format!("{name}-{}", Uuid::new_v4()));
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 1024,
            data_dir: data_dir.clone(),
        };
        (Arc::new(AppState::new(config).unwrap()), data_dir)
    }

    fn ws_text_frame(index: usize) -> WebSocketFrameRecord {
        WebSocketFrameRecord {
            index,
            captured_at: Utc::now(),
            direction: WebSocketFrameDirection::ClientToServer,
            kind: WebSocketFrameKind::Text,
            body_preview: format!("frame-{index}"),
            body_encoding: BodyEncoding::Utf8,
            body_size: 0,
            preview_truncated: false,
        }
    }

    fn websocket_record(id: Uuid) -> WebSocketSessionRecord {
        WebSocketSessionRecord {
            id,
            sequence: 0,
            started_at: Utc::now(),
            closed_at: None,
            duration_ms: None,
            scheme: "wss".to_string(),
            host: "example.test".to_string(),
            path: "/ws".to_string(),
            status: Some(StatusCode::SWITCHING_PROTOCOLS.as_u16()),
            request: MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 1024),
            response: None,
            frames: Vec::new(),
            notes: Vec::new(),
        }
    }

    fn captured_transaction(host: &str) -> TransactionRecord {
        TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            host.to_string(),
            "/".to_string(),
            Some(200),
            5,
            MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 1024),
            Some(MessageRecord::from_headers_and_body(
                &HeaderMap::new(),
                b"ok",
                1024,
            )),
            Vec::new(),
            None,
            None,
        )
    }

    async fn response_from_raw(raw_response: &'static [u8]) -> reqwest::Response {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 1024];
            let _ = stream.read(&mut buffer).await.unwrap();
            stream.write_all(raw_response).await.unwrap();
        });
        reqwest::Client::new()
            .get(format!("http://{addr}/"))
            .send()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn read_response_body_limited_keeps_what_is_within_the_limit() {
        for framing in ["Content-Length: 4", "Connection: close"] {
            let raw = format!("HTTP/1.1 200 OK\r\n{framing}\r\n\r\nabcd").leak();
            let response = response_from_raw(raw.as_bytes()).await;

            let (body, cut) = read_response_body_limited(response, 3, true).await;

            assert_eq!(body.as_ref(), b"abc", "{framing}");
            assert!(cut.unwrap_err().to_string().contains("exceeds 3 bytes"));
        }
    }

    #[tokio::test]
    async fn read_ahead_gives_up_on_a_body_without_an_end_and_leaves_the_rest() {
        let (sender, chunks) = tokio::sync::mpsc::unbounded_channel::<std::io::Result<Bytes>>();
        let chunks = futures_util::stream::unfold(chunks, |mut chunks| async {
            chunks.recv().await.map(|chunk| (chunk, chunks))
        });
        let mut response = synthetic_peer_response(200, reqwest::Body::wrap_stream(chunks));
        sender.send(Ok(Bytes::from("tick 1\n"))).unwrap();
        let wait = Some(Duration::from_millis(100));

        let read = read_ahead(&mut response, 1 << 20, wait, || true).await;

        assert_eq!((read.0, read.1.unwrap()), (Bytes::from("tick 1\n"), None));
        sender.send(Ok(Bytes::from("tick 2\n"))).unwrap();
        drop(sender);
        let read = read_ahead(&mut response, 1 << 20, wait, || true).await;
        let whole = Some(HeaderMap::new());
        assert_eq!((read.0, read.1.unwrap()), (Bytes::from("tick 2\n"), whole));
    }

    #[test]
    fn reusable_source_size_uses_decoded_size_for_compressed_capture() {
        let record = message_record_with_sizes(20, Some(200), true);

        assert_eq!(reusable_source_full_body_size(&record), Some(200));
    }

    #[test]
    fn reusable_source_size_fails_closed_for_legacy_decoded_capture() {
        let record = message_record_with_sizes(20, None, true);

        assert_eq!(reusable_source_full_body_size(&record), None);
    }

    #[test]
    fn in_flight_persist_completion_does_not_consume_dirty_marker() {
        let session_id = Uuid::new_v4();
        assert!(!has_persist_dirty(session_id));

        {
            let mut dirty = PERSIST_DIRTY_SESSIONS
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            dirty.insert(session_id, 1);
        }

        assert!(has_persist_dirty(session_id));
        assert!(has_persist_dirty(session_id));
        assert!(take_persist_dirty_if_generation(session_id, 1));
        assert!(!has_persist_dirty(session_id));
    }

    #[tokio::test]
    async fn stale_persist_generation_does_not_forget_new_context() {
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 1024,
            data_dir: std::env::temp_dir().join(format!(
                "sniper-proxy-persist-generation-{}",
                Uuid::new_v4()
            )),
        };
        let data_dir = config.data_dir.clone();
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let session_id = session.id();

        let old_generation = remember_persist_context(&session);
        let new_generation = remember_persist_context(&session);

        assert!(!forget_persist_context_if_generation(
            session_id,
            old_generation
        ));
        assert!(pending_session_context(session_id).is_some());
        assert!(forget_persist_context_if_generation(
            session_id,
            new_generation
        ));
        assert!(pending_session_context(session_id).is_none());

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn websocket_frame_pending_persist_reuses_existing_generation() {
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 1024,
            data_dir: std::env::temp_dir().join(format!(
                "sniper-proxy-ws-frame-persist-generation-{}",
                Uuid::new_v4()
            )),
        };
        let data_dir = config.data_dir.clone();
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let session_id = session.id();

        let generation = remember_persist_context(&session);
        mark_session_persist_pending(&state, &session);

        assert_eq!(current_persist_generation(session_id), Some(generation));
        assert!(pending_session_context(session_id).is_some());
        assert!(session_has_pending_persist(session_id));
        assert!(take_persist_dirty_if_generation(session_id, generation));
        clear_trailing_persist(session_id);
        assert!(forget_persist_context_if_generation(session_id, generation));
        assert!(pending_session_context(session_id).is_none());

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn websocket_frame_pending_persist_flushes_without_close() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-proxy-ws-frame-flush-without-close-{}",
            Uuid::new_v4()
        ));
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 1024,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let websocket_id = Uuid::new_v4();
        session
            .websockets
            .open(WebSocketSessionRecord {
                id: websocket_id,
                sequence: 0,
                started_at: Utc::now(),
                closed_at: None,
                duration_ms: None,
                scheme: "wss".to_string(),
                host: "flush.example".to_string(),
                path: "/socket".to_string(),
                status: Some(101),
                request: MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 1024),
                response: None,
                frames: Vec::new(),
                notes: Vec::new(),
            })
            .await;
        assert!(
            session
                .websockets
                .append_frame(websocket_id, ws_text_frame(1))
                .await
        );
        mark_session_persist_pending(&state, &session);

        flush_pending_session_persists(state.as_ref())
            .await
            .unwrap();

        assert!(pending_session_context(session.id()).is_none());
        assert!(!session_has_pending_persist(session.id()));
        let reloaded = state.sessions.load_context(session.id()).unwrap();
        let durable = reloaded.websockets.get(websocket_id).await.unwrap();
        assert_eq!(durable.frames.len(), 1);
        assert_eq!(durable.frames[0].index, 1);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    // Only a full save empties `websockets.journal`, so frames still ask for
    // one, but not before there is a journal worth emptying.
    #[tokio::test]
    async fn websocket_frames_ask_for_a_full_save_once_the_journal_is_large() {
        let (state, data_dir) = test_proxy_state("sniper-proxy-ws-journal-large");
        let session = state.session().await;
        let websocket_id = Uuid::new_v4();
        session
            .open_websocket_capture(websocket_record(websocket_id))
            .await
            .unwrap();

        append_captured_websocket_frames(&state, &session, websocket_id, vec![ws_text_frame(0)])
            .await;
        assert!(!session_has_pending_persist(session.id()));

        std::fs::File::options()
            .write(true)
            .open(session.storage_dir().join("websockets.journal"))
            .unwrap()
            .set_len(JOURNAL_COMPACT_BYTES)
            .unwrap();
        append_captured_websocket_frames(&state, &session, websocket_id, vec![ws_text_frame(1)])
            .await;
        assert!(session_has_pending_persist(session.id()));
        flush_pending_session_persists(state.as_ref())
            .await
            .unwrap();

        assert_eq!(session.journal_replay_bytes(), 0);
        let reloaded = state.sessions.load_context(session.id()).unwrap();
        let durable = reloaded.websockets.get(websocket_id).await.unwrap();
        assert_eq!(durable.frames.len(), 2);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A frame that the journal did not take is in memory alone.
    #[tokio::test]
    async fn a_websocket_frame_asks_for_a_full_save_when_the_disk_is_full() {
        let (state, data_dir) = test_proxy_state("sniper-proxy-ws-full-disk");
        let session = state.session().await;
        let id = Uuid::new_v4();
        session
            .open_websocket_capture(websocket_record(id))
            .await
            .unwrap();
        let journal = session.storage_dir().join("websockets.journal");
        let full_disks = || crate::store::FULL_DISKS.lock().unwrap();
        full_disks().push(journal.clone());
        append_captured_websocket_frames(&state, &session, id, vec![ws_text_frame(0)]).await;
        full_disks().retain(|full| *full != journal);

        assert!(session_has_pending_persist(session.id()));
        flush_pending_session_persists(state.as_ref())
            .await
            .unwrap();
        let reloaded = state.sessions.load_context(session.id()).unwrap();
        assert_eq!(reloaded.websockets.get(id).await.unwrap().frames.len(), 1);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    /// A WebSocket through the whole proxy to a server that echoes text.
    async fn relayed_websocket(
        state: &Arc<AppState>,
        headers: &[(&'static str, &'static str)],
    ) -> (
        WebSocketStream<tokio::net::TcpStream>,
        tokio::task::JoinHandle<()>,
    ) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = upstream.local_addr().unwrap();
        tokio::spawn(async move {
            let (socket, _) = upstream.accept().await.unwrap();
            let mut echo = tokio_tungstenite::accept_async(socket).await.unwrap();
            while let Some(Ok(message)) = echo.next().await {
                if message.is_text() && echo.send(message).await.is_err() {
                    break;
                }
            }
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut tunnel = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let state = state.clone();
        let proxy = tokio::spawn(async move { serve_proxy(listener, state).await.unwrap() });
        tunnel
            .write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(tunnel.read_u8().await.unwrap());
        }
        use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
        let mut asks = format!("ws://{target}/live").into_client_request().unwrap();
        for (name, value) in headers {
            asks.headers_mut()
                .insert(*name, HeaderValue::from_static(value));
        }
        let (socket, _) = tokio_tungstenite::client_async(asks, tunnel).await.unwrap();
        (socket, proxy)
    }

    // The row of the handshake was stored and never scanned, so only a Rescan
    // listed what it shows.
    #[tokio::test]
    async fn the_handshake_of_a_websocket_is_scanned_as_it_comes() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-proxy-ws-scan");
        let session = state.session().await;
        let headers = [
            ("origin", "https://widget.example.net"),
            ("cookie", "session=8f3b1c9d2e7a4f60"),
        ];
        let (mut socket, proxy) = relayed_websocket(&state, &headers).await;
        let mut found = Vec::new();
        for _ in 0..1200 {
            found = session.scanner.list(None).await;
            if !found.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let titles: Vec<_> = found.iter().map(|it| it.title.as_str()).collect();
        assert_eq!(titles, ["WebSocket opens for another site"]);
        let row = session.store.get(found[0].record_id).await.unwrap();
        assert_eq!(row.status, Some(101));
        socket.close(None).await.unwrap();
        proxy.abort();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // Whether a server took a token that nobody signed is told by the rows before.
    #[tokio::test]
    async fn a_row_is_compared_with_those_before_it_as_it_comes() {
        let (state, data_dir) = test_proxy_state("sniper-proxy-scan-history");
        let session = state.session().await;
        let claims = "eyJzdWIiOiIxMDQyIiwiZXhwIjo0MTAyNDQ0ODAwfQ";
        let signed = format!("Bearer eyJhbGciOiJIUzI1NiJ9.{claims}.Zm9vYmFyYmF6cXV4");
        let unsigned = format!("Bearer eyJhbGciOiJub25lIn0.{claims}.");
        for (token, status) in [("", 401), (&*signed, 200), (&*unsigned, 200)] {
            let mut record = captured_transaction("example.com");
            record.status = Some(status);
            record.request.headers = vec![HeaderRecord {
                name: "Authorization".to_string(),
                value: token.to_string(),
            }];
            store_record_and_scan(&state, &session, record).await;
        }
        let mut titles = Vec::new();
        for _ in 0..1200 {
            let found = session.scanner.list(None).await.into_iter();
            let found = found.filter(|it| it.category == "jwt");
            titles = found.map(|it| it.title).collect::<Vec<_>>();
            if !titles.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(titles, ["JWT accepted without a signature"]);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    async fn closed_websocket(session: &SessionContext) -> WebSocketSessionRecord {
        for _ in 0..400 {
            if let Some(item) = session.websockets.list(None).await.first() {
                if item.closed_at.is_some() {
                    return session.websockets.get(item.id).await.unwrap();
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the end of the WebSocket is not recorded");
    }

    // A full save holds this lock while it rewrites all captured traffic,
    // seconds on a large session. A frame was recorded before it went on, so
    // each WebSocket of the session stood still, and a new one did not open.
    #[tokio::test]
    async fn a_websocket_goes_on_while_the_session_is_saved() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-proxy-ws-during-save");
        let session = state.session().await;
        let saving = session.owned_persist_guard().await;

        let within = Duration::from_secs(30);
        let (mut socket, proxy) = tokio::time::timeout(within, relayed_websocket(&state, &[]))
            .await
            .expect("a WebSocket opens while the session is saved");
        for index in 0..20 {
            let text = WebSocketMessage::text(format!("frame-{index}"));
            socket.send(text.clone()).await.unwrap();
            let echo = tokio::time::timeout(within, socket.next())
                .await
                .expect("a frame passes while the session is saved");
            assert_eq!(echo.unwrap().unwrap(), text);
        }
        socket.close(None).await.unwrap();
        drop(saving);

        let record = closed_websocket(&session).await;
        let frames: Vec<_> = record
            .frames
            .iter()
            .map(|frame| (frame.index, frame.body_preview.as_str()))
            .collect();
        let sent: Vec<_> = (0..20).map(|index| format!("frame-{index}")).collect();
        let mut expected: Vec<_> = sent
            .iter()
            .flat_map(|text| [text.as_str(), text.as_str()])
            .collect();
        // The client's, and the server's answer to it.
        expected.extend(["close", "close"]);
        assert_eq!(frames, expected.into_iter().enumerate().collect::<Vec<_>>());
        // A replay of the journal drops what is out of order.
        let reloaded = state.sessions.load_context(session.id()).unwrap();
        let durable = reloaded.websockets.get(record.id).await.unwrap();
        assert_eq!(durable.frames.len(), record.frames.len());
        assert_eq!(durable.notes, record.notes);
        assert!(durable.closed_at.is_some());
        proxy.abort();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // What waits for the disk is bounded, and a relay that is cut loses none.
    #[tokio::test]
    async fn a_cut_websocket_keeps_the_frames_that_wait_to_be_recorded() {
        let (state, data_dir) = test_proxy_state("sniper-proxy-ws-cut-during-save");
        let session = state.session().await;
        let saving = session.owned_persist_guard().await;
        let id = Uuid::new_v4();
        let recorder = WebSocketRecorder::start(&state, &session, id, Instant::now());
        recorder.open(websocket_record(id));
        let (abort, _registration) = AbortHandle::new_pair();
        remember_live_websocket_relay(id, Some(recorder.clone()), &session, abort);

        let message = WebSocketMessage::text("x".repeat(1024));
        let mut passed = 0;
        while tokio::time::timeout(
            Duration::from_millis(200),
            recorder.frame(WebSocketFrameDirection::ClientToServer, &message),
        )
        .await
        .is_ok()
        {
            passed += 1;
        }
        let size = 1024 + std::mem::size_of::<WebSocketFrameRecord>();
        assert_eq!(passed, WEBSOCKET_RECORDER_ROOM / size);

        let closing = {
            let (state, session_id) = (Arc::clone(&state), session.id());
            tokio::spawn(async move {
                close_session_websocket_relays(&state, session_id, "test cut the relay.").await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!closing.is_finished(), "the close waits for the frames");
        drop(saving);
        closing.await.unwrap().unwrap();

        let reloaded = state.sessions.load_context(session.id()).unwrap();
        for websockets in [&session.websockets, &reloaded.websockets] {
            let record = websockets.get(id).await.unwrap();
            assert!(record.closed_at.is_some());
            // The one that found no room waits in the queue as well.
            assert_eq!(record.frames.last().unwrap().index, passed);
        }
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // The other way reads that close and passes it on. A message sent
    // meanwhile must not end the relay before it has, and two closes that
    // cross must not leave each way waiting for the other.
    #[tokio::test]
    async fn a_closing_websocket_ends_the_relay_with_its_close_alone() {
        let (near, far) = tokio::io::duplex(1024);
        let mut near = WebSocketStream::from_raw_socket(near, Role::Client, None).await;
        let mut far = WebSocketStream::from_raw_socket(far, Role::Server, None).await;
        far.close(None).await.unwrap();
        assert!(near.next().await.unwrap().unwrap().is_close());

        for (message, ends) in [
            (WebSocketMessage::text("late"), false),
            (WebSocketMessage::Close(None), true),
        ] {
            // Open after it, as a socket is.
            let mut from =
                futures_util::stream::iter([Ok(message)]).chain(futures_util::stream::pending());
            let not_passed_on = AtomicUsize::new(0);
            let relay = relay_websocket_frames(
                &mut from,
                &mut near,
                WebSocketFrameDirection::ClientToServer,
                None,
                &not_passed_on,
            );
            let ended = tokio::time::timeout(Duration::from_millis(100), relay).await;
            assert_eq!(matches!(ended, Ok(Ok(None))), ends, "{ended:?}");
            assert_eq!(ended.is_err(), !ends);
            assert_eq!(not_passed_on.into_inner(), usize::from(!ends));
        }
    }

    // Captures go on while a full save runs, and the journal it has yet to
    // empty still counts. Each one asked again, and every save of a large
    // session was followed by a second one two seconds later.
    #[tokio::test]
    async fn a_capture_during_a_full_save_does_not_ask_for_another() {
        let (state, data_dir) = test_proxy_state("sniper-proxy-save-under-way");
        let session = state.session().await;
        std::fs::File::options()
            .write(true)
            .open(session.storage_dir().join("transactions.journal"))
            .unwrap()
            .set_len(JOURNAL_COMPACT_BYTES)
            .unwrap();
        assert!(journal_compaction_due(&session));

        let (entered, resume) =
            session.pause_next_snapshot(crate::session::SnapshotTestPhase::Prepared);
        let saving = Arc::clone(&session);
        let saving = tokio::spawn(async move { saving.persist().await });
        entered.await.unwrap();
        assert!(session.journal_replay_bytes() >= JOURNAL_COMPACT_BYTES);
        assert!(!journal_compaction_due(&session));
        resume.send(()).unwrap();
        saving.await.unwrap().unwrap();

        assert_eq!(session.journal_replay_bytes(), 0);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn journaled_capture_does_not_schedule_full_session_persist() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-proxy-journaled-capture-no-full-persist-{}",
            Uuid::new_v4()
        ));
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 1024,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let session_id = session.id();
        let mut scanner_config = session.scanner.get_config().await;
        scanner_config.enabled = false;
        session.scanner.update_config(scanner_config).await;

        let record = captured_transaction("journaled.example");
        let record_id = record.id;
        store_record_and_scan(&state, &session, record).await;
        drain_proxy_connections(Duration::from_secs(1)).await;

        assert!(session.store.get(record_id).await.is_some());
        assert!(pending_session_context(session_id).is_none());
        assert!(!session_has_pending_persist(session_id));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn a_finding_whose_request_was_cleared_takes_the_next_one() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let data_dir =
            std::env::temp_dir().join(format!("sniper-proxy-finding-moves-{}", Uuid::new_v4()));
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 1024,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let page = || {
            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_TYPE, "text/html".parse().unwrap());
            let mut record = captured_transaction("example.com");
            record.response = Some(MessageRecord::from_headers_and_body(
                &headers,
                b"<html><body>page</body></html>",
                1024,
            ));
            record
        };
        let capture = |record: TransactionRecord| {
            let (state, session) = (Arc::clone(&state), Arc::clone(&session));
            async move {
                store_record_and_scan(&state, &session, record).await;
                drain_proxy_connections(Duration::from_secs(5)).await;
                let mut listed = session.scanner.snapshot(None).await;
                listed.sort_by(|left, right| left.title.cmp(&right.title));
                listed
            }
        };
        let ids = |listed: &[crate::scanner::ScannerFinding]| -> Vec<Uuid> {
            listed.iter().map(|finding| finding.id).collect()
        };

        let (first, second, third) = (page(), page(), page());
        let (first_id, third_id) = (first.id, third.id);
        let listed = capture(first).await;
        assert!(!listed.is_empty());
        // While its request is there, a finding stays with the first one.
        let again = capture(second).await;
        assert_eq!(ids(&again), ids(&listed));
        assert!(again.iter().all(|finding| finding.record_id == first_id));

        session.store.delete_all().await.unwrap();
        let (_, revision) = session.scanner.count_and_revision().await;
        let moved = capture(third).await;
        assert_eq!(ids(&moved), ids(&listed));
        assert!(moved.iter().all(|finding| finding.record_id == third_id));
        // A window reads the list again when this number changes.
        assert_ne!(session.scanner.count_and_revision().await.1, revision);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn journal_fallback_capture_is_persisted_before_returning() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-proxy-journal-fallback-immediate-persist-{}",
            Uuid::new_v4()
        ));
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 1024,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let inactive_metadata = state
            .sessions
            .create_session(Some("read-only inactive".to_string()))
            .unwrap();
        let session = state
            .read_session_context_for_id(inactive_metadata.id)
            .await
            .unwrap();
        let mut scanner_config = session.scanner.get_config().await;
        scanner_config.enabled = false;
        session.scanner.update_config(scanner_config).await;

        let record = captured_transaction("journal-fallback.example");
        let record_id = record.id;
        store_record_and_scan(&state, &session, record).await;

        assert!(pending_session_context(session.id()).is_none());
        assert!(!session_has_pending_persist(session.id()));
        let reloaded = state.sessions.load_context(session.id()).unwrap();
        assert!(reloaded.store.get(record_id).await.is_some());

        let _ = std::fs::remove_dir_all(data_dir);
    }

    // No row of a batch got into the journal, and each asked for a full save of
    // its own. One of a large session takes many seconds, and a client waits for
    // all that are before its own.
    #[tokio::test]
    async fn rows_that_wait_for_a_full_save_share_one() {
        use crate::session::SnapshotTestPhase::Prepared;
        let (state, data_dir) = test_proxy_state("sniper-proxy-shared-save");
        let inactive = state.sessions.create_session(None).unwrap();
        // A session that is only read has no journal.
        let session = state.read_session_context_for_id(inactive.id).await;
        let session = session.unwrap();
        let (entered, resume) = session.pause_next_snapshot(Prepared);
        let mut captures = Vec::new();
        for _ in 0..4 {
            let (state, session) = (Arc::clone(&state), Arc::clone(&session));
            captures.push(tokio::spawn(async move {
                let record = captured_transaction("example.com");
                let outcome = session.store.insert(record).await;
                assert!(outcome.immediate_snapshot_required());
                persist_transaction_insert_outcome(&state, &session, outcome).await;
            }));
        }
        entered.await.unwrap();
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        let (entered, resume_the_second) = session.pause_next_snapshot(Prepared);
        resume.send(()).unwrap();
        entered.await.unwrap();
        let (a_third, _resume) = session.pause_next_snapshot(Prepared);
        resume_the_second.send(()).unwrap();
        tokio::select! {
            Ok(()) = a_third => panic!("the rest wait for a save of their own"),
            _ = futures_util::future::join_all(captures) => {}
        }
        assert!(!session_has_pending_persist(session.id()));
        let reloaded = state.sessions.load_context(session.id()).unwrap();
        assert_eq!(reloaded.store.len().await, 4);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn capturing_past_the_old_cap_keeps_every_record_without_compacting() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-proxy-journaled-capture-retention-{}",
            Uuid::new_v4()
        ));
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 2,
            max_transaction_entries: 2,
            body_preview_bytes: 1024,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let session_id = session.id();
        let mut scanner_config = session.scanner.get_config().await;
        scanner_config.enabled = false;
        session.scanner.update_config(scanner_config).await;

        let first = captured_transaction("oldest.example");
        let first_id = first.id;
        let second = captured_transaction("middle.example");
        let second_id = second.id;
        let third = captured_transaction("newest.example");
        let third_id = third.id;

        store_record_and_scan(&state, &session, first).await;
        store_record_and_scan(&state, &session, second).await;
        drain_proxy_connections(Duration::from_secs(1)).await;
        assert!(!session_has_pending_persist(session_id));

        store_record_and_scan(&state, &session, third).await;
        drain_proxy_connections(Duration::from_secs(1)).await;

        // The third insert evicts the oldest record. That eviction must NOT
        // schedule a full snapshot rewrite: at the retention cap every insert
        // evicts, so treating it as a trigger rewrote the entire session document
        // (1.35 GB on a real session) every PERSIST_DEBOUNCE. The journal stays
        // uncompacted until it reaches JOURNAL_COMPACT_BYTES.
        assert!(!session_has_pending_persist(session_id));
        let storage_dir = state.session_storage_path(session_id).unwrap();
        let journal_len = std::fs::metadata(storage_dir.join("transactions.journal"))
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        assert!(
            journal_len > 0,
            "a retention eviction must not compact the journal"
        );

        // And nothing is dropped: captured traffic is kept, so all three records
        // are still there after a reload.
        let reloaded = state.sessions.load_context(session_id).unwrap();
        assert!(reloaded.store.get(first_id).await.is_some());
        assert!(reloaded.store.get(second_id).await.is_some());
        assert!(reloaded.store.get(third_id).await.is_some());

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn streamed_capture_store_clears_clean_pending_persist_context() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-proxy-streamed-capture-cleans-pending-{}",
            Uuid::new_v4()
        ));
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 1024,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let session_id = session.id();
        let mut scanner_config = session.scanner.get_config().await;
        scanner_config.enabled = false;
        session.scanner.update_config(scanner_config).await;

        let request_capture = MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 1024);
        let persist_generation = remember_persist_context(&session);
        let context = StreamedRecordContext {
            request_color: None,
            response_rules: Vec::new(),
            state: Arc::clone(&state),
            session: Arc::clone(&session),
            _session_owner: remember_active_proxy_session_owner(
                session_id,
                PROXY_WORK_STREAMED_RESPONSE,
            ),
            persist_generation,
            record_id: None,
            _record_protection: None,
            started_at: Utc::now(),
            started: Instant::now(),
            method: "GET".to_string(),
            scheme: "https".to_string(),
            host: "streamed.example".to_string(),
            path: "/stream".to_string(),
            status: StatusCode::OK,
            request_capture,
            live_request: None,
            response_headers: HeaderMap::new(),
            response_trailers: HeaderMap::new(),
            original_response_headers: None,
            notes: Vec::new(),
            original_request_capture: None,
            request_version: Some(Version::HTTP_11),
            response_version: Version::HTTP_11,
            observed_socket_peer: None,
            client_address: None,
            max_preview: 1024,
        };

        context.store(b"ok", 2).await;
        drain_proxy_connections(Duration::from_secs(1)).await;

        assert!(pending_session_context(session_id).is_none());
        assert!(!session_has_pending_persist(session_id));
        state
            .create_session(Some("replacement".to_string()))
            .await
            .unwrap();
        state.delete_session(session_id).await.unwrap();

        let _ = std::fs::remove_dir_all(data_dir);
    }

    fn auto_color_rule() -> MatchReplaceRule {
        MatchReplaceRule {
            id: Uuid::new_v4(),
            enabled: false,
            annotation_only_enabled: Some(true),
            annotation_note: Some("flag 탐지".into()),
            annotation_color: Some("yellow".into()),
            description: "private rule description".into(),
            scope: crate::match_replace::MatchReplaceScope::Response,
            target: crate::match_replace::MatchReplaceTarget::Body,
            search: "flag".into(),
            replace: "changed".into(),
            regex: false,
            case_sensitive: true,
            host_pattern: String::new(),
            path_pattern: String::new(),
            script: None,
            used_in: None,
        }
    }

    #[test]
    fn streamed_auto_color_update_is_idempotent_and_preserves_manual_revision() {
        let mut finished = captured_transaction("example.com");
        finished.color_tag = Some("yellow".into());
        finished.notes = vec!["Rule (response): flag 탐지".into()];
        for revision in [0, 1, 2] {
            for color in [None, Some("blue".to_string())] {
                let mut stored = captured_transaction("example.com");
                stored.annotation_revision = revision;
                stored.color_tag = color.clone();
                stored.user_note = Some("operator note".into());
                apply_streamed_record_update(&mut stored, &finished);
                apply_streamed_record_update(&mut stored, &finished);
                assert_eq!(
                    stored.color_tag,
                    if revision == 0 {
                        Some("yellow".into())
                    } else {
                        color
                    }
                );
                assert_eq!(stored.user_note.as_deref(), Some("operator note"));
                assert_eq!(stored.annotation_revision, revision);
                assert_eq!(stored.notes, finished.notes);
            }
        }
    }

    #[tokio::test]
    async fn streamed_rule_annotations_preserve_manual_edits_and_persisted_reload() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-rule-annotations-manual");
        let session = state.session().await;
        let mut scanner = session.scanner.get_config().await;
        scanner.enabled = false;
        session.scanner.update_config(scanner).await;
        let mut expected = Vec::new();
        for action in ["untouched", "color", "clear", "note", "aba"] {
            let response = synthetic_peer_response(200, reqwest::Body::from("flag"));
            let mut context = synthetic_stream_context(
                state.clone(),
                session.clone(),
                &response,
                &enabled_peer_capture(),
            );
            context.request_color = Some("green".into());
            context.response_rules = vec![auto_color_rule()];
            context.insert_provisional_record().await;
            let id = context.record_id.unwrap();
            assert_eq!(
                session.store.get(id).await.unwrap().color_tag.as_deref(),
                Some("green")
            );
            match action {
                "color" => {
                    session
                        .store
                        .update_annotations_durable(id, Some(Some("blue".into())), None)
                        .await
                        .unwrap()
                        .unwrap();
                }
                "clear" => {
                    session
                        .store
                        .update_annotations_durable(id, Some(None), None)
                        .await
                        .unwrap()
                        .unwrap();
                }
                "note" => {
                    session
                        .store
                        .update_annotations_durable(id, None, Some(Some("manual".into())))
                        .await
                        .unwrap()
                        .unwrap();
                }
                "aba" => {
                    session
                        .store
                        .update_annotations_durable(id, Some(Some("blue".into())), None)
                        .await
                        .unwrap()
                        .unwrap();
                    session
                        .store
                        .update_annotations_durable(id, Some(None), None)
                        .await
                        .unwrap()
                        .unwrap();
                }
                _ => {}
            }
            // A changed live configuration must not alter the frozen response snapshot.
            session.match_replace.replace_all(Vec::new()).await;
            context.store(b"flag", 4).await;
            let record = session.store.get(id).await.unwrap();
            let color = match action {
                "untouched" => Some("yellow"),
                "color" => Some("blue"),
                "note" => Some("green"),
                _ => None,
            };
            assert_eq!(record.color_tag.as_deref(), color);
            assert_eq!(
                record.user_note.as_deref(),
                (action == "note").then_some("manual")
            );
            assert_eq!(record.notes, ["Rule (response): flag 탐지"]);
            assert!(record.original_request.is_none() && record.original_response.is_none());
            assert!(!record.summary().has_match_replace);
            expected.push((
                id,
                record.color_tag.clone(),
                record.user_note.clone(),
                record.annotation_revision,
            ));
        }
        session.persist().await.unwrap();
        let reloaded = state.sessions.load_context_read_only(session.id()).unwrap();
        for (id, color, note, revision) in expected {
            let record = reloaded.store.get(id).await.unwrap();
            assert_eq!(
                (
                    record.color_tag,
                    record.user_note,
                    record.annotation_revision
                ),
                (color, note, revision)
            );
            assert_eq!(record.notes, ["Rule (response): flag 탐지"]);
        }
        drain_proxy_connections(Duration::from_secs(1)).await;
        flush_pending_session_persists(state.as_ref())
            .await
            .unwrap();
        drop(reloaded);
        drop(session);
        drop(state);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn annotation_completion_journal_fallback_reapplies_without_duplicate_effects() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-rule-annotation-journal-fallback");
        let metadata = state
            .sessions
            .create_session(Some("Synthetic annotation fallback".into()))
            .unwrap();
        let mut session = state.sessions.load_context(metadata.id).unwrap();
        Arc::get_mut(&mut Arc::get_mut(&mut session).unwrap().store)
            .unwrap()
            .disconnect_journal_writer_for_test()
            .unwrap();
        let mut stored = captured_transaction("example.com");
        stored.annotation_revision = 1;
        stored.color_tag = None; // explicit operator clear before late completion
        stored.user_note = Some("manual".into());
        let id = stored.id;
        session.store.insert(stored).await;
        let mut finished = captured_transaction("example.com");
        finished.color_tag = Some("yellow".into());
        finished.notes = vec!["Rule (response): flag 탐지".into()];
        let calls = std::sync::atomic::AtomicUsize::new(0);
        assert!(
            update_transaction_record_quiet(
                &state,
                &session,
                id,
                "synthetic annotation completion",
                |record| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    apply_streamed_record_update(record, &finished);
                }
            )
            .await
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let record = session.store.get(id).await.unwrap();
        assert_eq!(record.color_tag, None);
        assert_eq!(record.annotation_revision, 1);
        assert_eq!(record.user_note.as_deref(), Some("manual"));
        assert_eq!(record.notes, finished.notes);
        let reloaded = state.sessions.load_context_read_only(metadata.id).unwrap();
        let persisted = reloaded.store.get(id).await.unwrap();
        assert_eq!(persisted.notes, finished.notes);
        assert_eq!(persisted.color_tag, None);
        drop(reloaded);
        drop(session);
        drop(state);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn request_annotation_only_keeps_wire_originals_and_event_log_unmodified() {
        let (state, data_dir) = test_proxy_state("sniper-request-annotation-only");
        let session = state.session().await;
        let mut rule = auto_color_rule();
        rule.scope = crate::match_replace::MatchReplaceScope::Request;
        session.match_replace.replace_all(vec![rule]).await;
        let mut request = captured_transaction("example.com").editable_request();
        request.body = "flag".into();
        request.body_encoding = BodyEncoding::Utf8;
        request.headers = vec![HeaderRecord {
            name: "content-length".into(),
            value: "4".into(),
        }];
        let expected = serde_json::to_value(&request).unwrap();
        let (request, notes, original, color) =
            apply_request_match_replace(&session, UsedIn::Proxy, request, None, 1024)
                .await
                .unwrap_or_else(|_| panic!("no rule answers"));
        assert_eq!(serde_json::to_value(request).unwrap(), expected);
        assert_eq!(notes, ["Rule (request): flag 탐지"]);
        assert!(original.is_none());
        assert_eq!(color.as_deref(), Some("yellow"));
        assert!(session
            .event_log
            .snapshot(None)
            .await
            .iter()
            .all(|entry| entry.title != "Rules applied"));
        drop(session);
        drop(state);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn response_annotations_do_not_select_stream_buffering() {
        let (state, data_dir) = test_proxy_state("sniper-rule-annotation-buffer-policy");
        let session = state.session().await;
        let request = captured_transaction("example.com").editable_request();
        assert!(!should_buffer_for_response_intercept(&session, &request).await);
        let response = synthetic_peer_response(200, reqwest::Body::from("synthetic"));
        let rule = auto_color_rule();
        let waits = |rule: &MatchReplaceRule| {
            let for_rules = match_replace::replaces_in_response_body(std::slice::from_ref(rule));
            waits_for_the_whole_body(&response, false, for_rules)
        };
        assert!(!waits(&rule));
        let mut replacement = rule;
        replacement.annotation_only_enabled = None;
        replacement.enabled = true;
        assert!(waits(&replacement));
        replacement.target = crate::match_replace::MatchReplaceTarget::HeaderValue;
        assert!(!waits(&replacement));
        assert!(response_must_not_include_body(StatusCode::OK, "HEAD"));
        assert!(response_must_not_include_body(
            StatusCode::NO_CONTENT,
            "GET"
        ));
        assert!(!response_must_not_include_body(StatusCode::OK, "GET"));
        drop(session);
        drop(state);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn streamed_capture_provisional_record_is_updated_in_place() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-proxy-streamed-capture-updates-in-place-{}",
            Uuid::new_v4()
        ));
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 1024,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let session_id = session.id();
        let mut scanner_config = session.scanner.get_config().await;
        scanner_config.enabled = false;
        session.scanner.update_config(scanner_config).await;

        let observed_socket_peer = Some(ObservedSocketPeer::from_remote_addr(
            Utc::now(),
            ObservedSocketPeerRoute::HttpProxy,
            Some("[2001:db8::1]:8080".parse().unwrap()),
        ));
        let request_capture = MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 1024);
        let persist_generation = remember_persist_context(&session);
        let mut context = StreamedRecordContext {
            request_color: None,
            response_rules: Vec::new(),
            state: Arc::clone(&state),
            session: Arc::clone(&session),
            _session_owner: remember_active_proxy_session_owner(
                session_id,
                PROXY_WORK_STREAMED_RESPONSE,
            ),
            persist_generation,
            record_id: None,
            _record_protection: None,
            started_at: Utc::now(),
            started: Instant::now(),
            method: "GET".to_string(),
            scheme: "https".to_string(),
            host: "streamed.example".to_string(),
            path: "/stream".to_string(),
            status: StatusCode::OK,
            request_capture,
            live_request: None,
            response_headers: HeaderMap::new(),
            response_trailers: HeaderMap::new(),
            original_response_headers: None,
            notes: Vec::new(),
            original_request_capture: None,
            request_version: Some(Version::HTTP_11),
            response_version: Version::HTTP_11,
            observed_socket_peer: observed_socket_peer.clone(),
            client_address: None,
            max_preview: 1024,
        };

        context.insert_provisional_record().await;
        let record_id = context
            .record_id
            .expect("provisional id should be recorded");
        let provisional = session
            .store
            .get(record_id)
            .await
            .expect("provisional record should be visible");
        assert_eq!(provisional.response.as_ref().unwrap().body_size, 0);
        assert_eq!(provisional.observed_socket_peer, observed_socket_peer);
        assert!(provisional
            .notes
            .iter()
            .any(|note| note.contains("still in progress")));

        session
            .store
            .update_annotations(record_id, None, Some(Some("keep me".to_string())))
            .await
            .expect("annotation should update");

        context
            .store_with_notes(b"complete", 8, vec!["done".to_string()], true)
            .await;

        let listed = session
            .store
            .list(&crate::store::ListFilters::default())
            .await;
        assert_eq!(listed.len(), 1);
        let final_record = session
            .store
            .get(record_id)
            .await
            .expect("final record should keep provisional id");
        assert_eq!(final_record.response.as_ref().unwrap().body_size, 8);
        assert_eq!(final_record.observed_socket_peer, observed_socket_peer);
        assert_eq!(final_record.notes, vec!["done"]);
        assert_eq!(final_record.user_note.as_deref(), Some("keep me"));
        drain_proxy_connections(Duration::from_secs(1)).await;
        flush_pending_session_persists(state.as_ref())
            .await
            .expect("pending persist should flush");
        assert!(!session_has_pending_persist(session_id));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn flush_pending_persist_drains_new_generation() {
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 1024,
            data_dir: std::env::temp_dir().join(format!(
                "sniper-proxy-flush-persist-generation-{}",
                Uuid::new_v4()
            )),
        };
        let data_dir = config.data_dir.clone();
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let session_id = session.id();
        let mutation_guard = session.mutation_guard().await;

        let old_generation = remember_persist_context(&session);
        let flush_state = Arc::clone(&state);
        let flush_task =
            tokio::spawn(async move { flush_pending_session_persists(flush_state.as_ref()).await });
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert_eq!(current_persist_generation(session_id), Some(old_generation));

        let _new_generation = remember_persist_context(&session);
        mark_session_persist_pending(&state, &session);
        drop(mutation_guard);
        flush_task.await.unwrap().unwrap();

        assert_eq!(current_persist_generation(session_id), None);
        assert!(pending_session_context(session_id).is_none());
        assert!(!session_has_pending_persist(session_id));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn flush_pending_persist_retries_same_generation_dirty_marker() {
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 1024,
            data_dir: std::env::temp_dir().join(format!(
                "sniper-proxy-flush-same-generation-dirty-{}",
                Uuid::new_v4()
            )),
        };
        let data_dir = config.data_dir.clone();
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let session_id = session.id();
        let mutation_guard = session.mutation_guard().await;

        let generation = remember_persist_context(&session);
        let flush_state = Arc::clone(&state);
        let flush_task =
            tokio::spawn(async move { flush_pending_session_persists(flush_state.as_ref()).await });
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;

        mark_session_persist_pending(&state, &session);
        assert_eq!(current_persist_generation(session_id), Some(generation));
        drop(mutation_guard);

        flush_task.await.unwrap().unwrap();

        assert!(pending_session_context(session_id).is_none());
        assert!(!session_has_pending_persist(session_id));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn session_pending_persist_guard_includes_dirty_and_trailing_state() {
        let session_id = Uuid::new_v4();
        assert!(!session_has_pending_persist(session_id));

        {
            let mut dirty = PERSIST_DIRTY_SESSIONS
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            dirty.insert(session_id, 1);
        }
        assert!(session_has_pending_persist(session_id));
        assert!(take_persist_dirty_if_generation(session_id, 1));

        {
            let mut trailing = PERSIST_TRAILING_SESSIONS
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            trailing.insert(session_id, 1);
        }
        assert!(session_has_pending_persist(session_id));
        clear_trailing_persist(session_id);
        assert!(!session_has_pending_persist(session_id));
    }

    #[tokio::test]
    async fn clean_forget_preserves_dirty_pending_context() {
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 1024,
            data_dir: std::env::temp_dir().join(format!(
                "sniper-proxy-clean-forget-dirty-{}",
                Uuid::new_v4()
            )),
        };
        let data_dir = config.data_dir.clone();
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let session_id = session.id();
        let generation = remember_persist_context(&session);

        mark_persist_dirty_generation(session_id, generation);

        assert!(!forget_persist_context_if_clean(session_id, generation));
        assert!(pending_session_context(session_id).is_some());
        assert!(session_has_pending_persist(session_id));

        assert!(take_persist_dirty_if_generation(session_id, generation));
        assert!(forget_persist_context_if_clean(session_id, generation));
        assert!(pending_session_context(session_id).is_none());
        assert!(!session_has_pending_persist(session_id));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn shutdown_close_live_websocket_relays_persists_closed_session() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-test-live-ws-shutdown-{}", Uuid::new_v4()));
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let websocket_id = Uuid::new_v4();
        session
            .open_websocket_capture(websocket_record(websocket_id))
            .await
            .unwrap();
        let (abort, _registration) = AbortHandle::new_pair();
        remember_live_websocket_relay(
            websocket_id,
            Some(WebSocketRecorder::start(
                &state,
                &session,
                websocket_id,
                Instant::now(),
            )),
            &session,
            abort,
        );

        close_live_websocket_relays(
            state.as_ref(),
            "test shutdown closed the live WebSocket relay.",
        )
        .await
        .unwrap();

        let live = session.websockets.get(websocket_id).await.unwrap();
        assert!(live.closed_at.is_some());
        assert!(live.notes.iter().any(|note| note.contains("test shutdown")));

        let reloaded = state.sessions.load_context(session.id()).unwrap();
        let durable = reloaded.websockets.get(websocket_id).await.unwrap();
        assert!(durable.closed_at.is_some());

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn aborted_live_websocket_relay_closes_and_persists_capture() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-test-live-ws-abort-{}", Uuid::new_v4()));
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let websocket_id = Uuid::new_v4();
        session
            .open_websocket_capture(websocket_record(websocket_id))
            .await
            .unwrap();
        let relay_id = Uuid::new_v4();
        let (abort, _registration) = AbortHandle::new_pair();
        let recorder = WebSocketRecorder::start(&state, &session, websocket_id, Instant::now());
        remember_live_websocket_relay(relay_id, Some(recorder.clone()), &session, abort);

        close_aborted_live_websocket_relay(
            relay_id,
            Some(&recorder),
            "test abort closed the live WebSocket relay.",
        )
        .await;
        forget_live_websocket_relay_unless_close_pending(relay_id);

        let live = session.websockets.get(websocket_id).await.unwrap();
        assert!(live.closed_at.is_some());
        assert!(live.notes.iter().any(|note| note.contains("test abort")));
        assert!(!session_has_live_websocket_relays(session.id()));

        let reloaded = state.sessions.load_context(session.id()).unwrap();
        let durable = reloaded.websockets.get(websocket_id).await.unwrap();
        assert!(durable.closed_at.is_some());
        assert!(durable.notes.iter().any(|note| note.contains("test abort")));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn close_live_websocket_relays_clears_clean_pending_persist_after_direct_save() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-test-close-live-ws-clears-pending-{}",
            Uuid::new_v4()
        ));
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let websocket_id = Uuid::new_v4();
        session
            .websockets
            .open(WebSocketSessionRecord {
                id: websocket_id,
                sequence: 0,
                started_at: Utc::now(),
                closed_at: None,
                duration_ms: None,
                scheme: "wss".to_string(),
                host: "example.test".to_string(),
                path: "/ws".to_string(),
                status: Some(StatusCode::SWITCHING_PROTOCOLS.as_u16()),
                request: MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 1024),
                response: None,
                frames: Vec::new(),
                notes: Vec::new(),
            })
            .await;
        assert!(
            session
                .websockets
                .append_frame(websocket_id, ws_text_frame(1))
                .await
        );
        mark_session_persist_pending(&state, &session);
        assert!(session_has_pending_persist(session.id()));

        let relay_id = Uuid::new_v4();
        let (abort, _registration) = AbortHandle::new_pair();
        remember_live_websocket_relay(
            relay_id,
            Some(WebSocketRecorder::start(
                &state,
                &session,
                websocket_id,
                Instant::now(),
            )),
            &session,
            abort,
        );

        close_live_websocket_relays(
            state.as_ref(),
            "test shutdown closed the live WebSocket relay.",
        )
        .await
        .unwrap();

        assert!(!session_has_live_websocket_relays(session.id()));
        assert!(!session_has_pending_persist(session.id()));
        let reloaded = state.sessions.load_context(session.id()).unwrap();
        let durable = reloaded.websockets.get(websocket_id).await.unwrap();
        assert!(durable.closed_at.is_some());
        assert_eq!(durable.frames.len(), 1);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn close_live_websocket_relays_reports_persist_failure_and_keeps_retry_state() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-test-close-live-ws-persist-failure-{}",
            Uuid::new_v4()
        ));
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let websocket_id = Uuid::new_v4();
        session
            .open_websocket_capture(websocket_record(websocket_id))
            .await
            .unwrap();
        let (abort, _registration) = AbortHandle::new_pair();
        remember_live_websocket_relay(
            websocket_id,
            Some(WebSocketRecorder::start(
                &state,
                &session,
                websocket_id,
                Instant::now(),
            )),
            &session,
            abort,
        );
        let registry_path = data_dir
            .join(crate::session::SESSIONS_DIR)
            .join("registry.json");
        std::fs::remove_file(&registry_path).unwrap();
        std::fs::create_dir(&registry_path).unwrap();

        let error = close_live_websocket_relays(
            state.as_ref(),
            "test shutdown closed the live WebSocket relay.",
        )
        .await
        .unwrap_err();

        assert!(error
            .to_string()
            .contains("failed to persist closed live websocket relays"));
        assert!(session_has_live_websocket_relays(session.id()));
        forget_live_websocket_relay_unless_close_pending(websocket_id);
        assert!(session_has_live_websocket_relays(session.id()));

        std::fs::remove_dir_all(&registry_path).unwrap();
        close_live_websocket_relays(
            state.as_ref(),
            "test retry closed the live WebSocket relay.",
        )
        .await
        .unwrap();

        assert!(!session_has_live_websocket_relays(session.id()));
        let reloaded = state.sessions.load_context(session.id()).unwrap();
        let durable = reloaded.websockets.get(websocket_id).await.unwrap();
        assert!(durable.closed_at.is_some());

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn close_live_websocket_relays_forgets_same_state_stale_session_relay() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-test-close-live-ws-stale-session-{}",
            Uuid::new_v4()
        ));
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let session_id = session.id();
        let relay_id = Uuid::new_v4();
        let (abort, _registration) = AbortHandle::new_pair();
        remember_live_websocket_relay(
            relay_id,
            Some(WebSocketRecorder::start(
                &state,
                &session,
                Uuid::new_v4(),
                Instant::now(),
            )),
            &session,
            abort.clone(),
        );
        state
            .create_session(Some("replacement".to_string()))
            .await
            .unwrap();
        state.sessions.delete_session(session_id).unwrap();

        close_live_websocket_relays(
            state.as_ref(),
            "test shutdown closed the live WebSocket relay.",
        )
        .await
        .unwrap();

        assert!(abort.is_aborted());
        assert!(!session_has_live_websocket_relays(session_id));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn rebind_proxy_starts_listener_when_same_address_is_offline() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-test-rebind-offline-same-address-{}",
            Uuid::new_v4()
        ));
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let desired_addr = state.get_active_proxy_addr().await;

        rebind_proxy(state.clone(), desired_addr).await.unwrap();

        let active_addr = state.get_active_proxy_addr().await;
        assert!(state.is_proxy_online());
        assert_ne!(active_addr.port(), 0);

        state.abort_proxy_task().await;
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn stale_proxy_task_exit_does_not_mark_new_listener_offline() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-test-stale-proxy-exit-generation-{}",
            Uuid::new_v4()
        ));
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:18080".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let active_addr = "127.0.0.1:18080".parse().unwrap();
        state.set_active_proxy_addr(active_addr).await;
        let old_generation = state.mark_proxy_listener_online();
        let new_generation = state.mark_proxy_listener_online();

        mark_proxy_offline_after_task_exit(
            &state,
            active_addr,
            old_generation,
            "after stale proxy task stopped",
        )
        .await;

        assert!(state.is_proxy_online());

        mark_proxy_offline_after_task_exit(
            &state,
            active_addr,
            new_generation,
            "after current proxy task stopped",
        )
        .await;

        assert!(!state.is_proxy_online());
        let _ = std::fs::remove_dir_all(data_dir);
    }

    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    // A port that another program has costs nothing: what the listener carries
    // is closed only once the new port is had.
    #[tokio::test]
    async fn a_move_to_a_taken_port_closes_no_websocket() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-proxy-move-to-taken");
        let (mut socket, proxy) = relayed_websocket(&state, &[]).await;
        let main = socket.get_ref().peer_addr().unwrap();
        state.set_active_proxy_addr(main).await;
        state.mark_proxy_listener_online();
        state.set_proxy_task(proxy).await;
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();

        let error = rebind_proxy(state.clone(), taken.local_addr().unwrap())
            .await
            .unwrap_err();

        assert!(error.contains("Could not bind"), "{error}");
        let text = WebSocketMessage::text("still here");
        socket.send(text.clone()).await.unwrap();
        let within = Duration::from_secs(30);
        let echo = tokio::time::timeout(within, socket.next()).await.unwrap();
        assert_eq!(echo.unwrap().unwrap(), text);
        assert!(state.is_proxy_online());
        assert_eq!(state.get_active_proxy_addr().await, main);
        assert!(tokio::net::TcpStream::connect(main).await.is_ok());

        // A move that works closes it, as before.
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let moved_to = free.local_addr().unwrap();
        drop(free);
        rebind_proxy(state.clone(), moved_to).await.unwrap();
        assert!(closed_websocket(&*state.session().await)
            .await
            .notes
            .iter()
            .any(|note| note.contains("rebind")));
        assert_eq!(state.get_active_proxy_addr().await, moved_to);
        assert!(tokio::net::TcpStream::connect(main).await.is_err());
        assert!(tokio::net::TcpStream::connect(moved_to).await.is_ok());
        state.abort_proxy_task().await;
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn rebind_proxy_keeps_existing_proxy_online_when_relay_close_persist_fails() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-test-rebind-live-ws-persist-failure-{}",
            Uuid::new_v4()
        ));
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:18080".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let current_addr = "127.0.0.1:18080".parse().unwrap();
        state.set_active_proxy_addr(current_addr).await;
        state.set_proxy_online(true);
        let dropped = Arc::new(AtomicBool::new(false));
        let guard = DropFlag(Arc::clone(&dropped));
        let handle = tokio::spawn(async move {
            let _guard = guard;
            std::future::pending::<()>().await;
        });
        state.set_proxy_task(handle).await;

        let session = state.session().await;
        let websocket_id = Uuid::new_v4();
        session
            .websockets
            .open(WebSocketSessionRecord {
                id: websocket_id,
                sequence: 0,
                started_at: Utc::now(),
                closed_at: None,
                duration_ms: None,
                scheme: "wss".to_string(),
                host: "example.test".to_string(),
                path: "/ws".to_string(),
                status: Some(StatusCode::SWITCHING_PROTOCOLS.as_u16()),
                request: MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 1024),
                response: None,
                frames: Vec::new(),
                notes: Vec::new(),
            })
            .await;
        let (abort, _registration) = AbortHandle::new_pair();
        remember_live_websocket_relay(
            websocket_id,
            Some(WebSocketRecorder::start(
                &state,
                &session,
                websocket_id,
                Instant::now(),
            )),
            &session,
            abort,
        );
        let registry_path = data_dir
            .join(crate::session::SESSIONS_DIR)
            .join("registry.json");
        std::fs::remove_file(&registry_path).unwrap();
        std::fs::create_dir(&registry_path).unwrap();

        let error = rebind_proxy(state.clone(), "127.0.0.1:0".parse().unwrap())
            .await
            .unwrap_err();

        assert!(error.contains("failed to persist closed live websocket relays"));
        assert!(state.is_proxy_online());
        assert_eq!(state.get_active_proxy_addr().await, current_addr);
        assert!(!dropped.load(Ordering::Acquire));
        assert!(session_has_live_websocket_relays(session.id()));

        forget_live_websocket_relay(websocket_id);
        state.abort_proxy_task().await;
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn delete_session_rejects_live_websocket_relay_until_closed() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-test-live-ws-delete-{}", Uuid::new_v4()));
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let original = state.session().await;
        let original_id = original.id();
        state
            .create_session(Some("active".to_string()))
            .await
            .unwrap();

        let websocket_id = Uuid::new_v4();
        let (abort, _registration) = AbortHandle::new_pair();
        remember_live_websocket_relay(
            websocket_id,
            Some(WebSocketRecorder::start(
                &state,
                &original,
                websocket_id,
                Instant::now(),
            )),
            &original,
            abort,
        );

        let error = state.delete_session(original_id).await.unwrap_err();
        assert!(error.to_string().contains("live captures are active"));

        close_live_websocket_relays(
            state.as_ref(),
            "test shutdown closed the live WebSocket relay.",
        )
        .await
        .unwrap();
        state.delete_session(original_id).await.unwrap();

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn delete_session_rejects_uncaptured_live_websocket_relay_until_closed() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-test-uncaptured-ws-delete-{}",
            Uuid::new_v4()
        ));
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let original = state.session().await;
        let original_id = original.id();
        state
            .create_session(Some("active".to_string()))
            .await
            .unwrap();

        let relay_id = Uuid::new_v4();
        let (abort, _registration) = AbortHandle::new_pair();
        remember_live_websocket_relay(relay_id, None, &original, abort);

        let error = state.delete_session(original_id).await.unwrap_err();
        assert!(error.to_string().contains("live captures are active"));

        close_live_websocket_relays(
            state.as_ref(),
            "test shutdown closed the live WebSocket relay.",
        )
        .await
        .unwrap();
        state.delete_session(original_id).await.unwrap();

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn delete_session_rejects_active_proxy_work_until_owner_dropped() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-test-active-proxy-delete-{}",
            Uuid::new_v4()
        ));
        let config = crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let original = state.session().await;
        let original_id = original.id();
        state
            .create_session(Some("active".to_string()))
            .await
            .unwrap();

        let owner = remember_active_proxy_session_owner(original_id, PROXY_WORK_STREAMED_RESPONSE);
        let error = state.delete_session(original_id).await.unwrap_err();
        assert!(error
            .to_string()
            .contains("proxy activity is still running"));

        drop(owner);
        state.delete_session(original_id).await.unwrap();

        let _ = std::fs::remove_dir_all(data_dir);
    }

    // Since 0.4.2 a tunnel relayed as raw bytes held its session as an
    // exchange in flight does, so every switch asked about a tunnel that a
    // browser only kept open. It holds the session while bytes pass.
    #[tokio::test]
    async fn a_relayed_tunnel_holds_its_session_only_while_bytes_pass() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        async fn until(what: &str, mut holds: impl FnMut() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !holds() {
                assert!(Instant::now() < deadline, "never: {what}");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        let session_id = Uuid::new_v4();
        let (mut near, far) = tokio::io::duplex(64);
        let activity = TunnelActivity::new(session_id);
        assert_eq!(
            describe_session_proxy_work(session_id),
            "1 passthrough tunnel",
            "a new tunnel is about to carry bytes"
        );
        let mut far = MarksTunnelActivity {
            stream: far,
            activity: activity.clone(),
        };
        // The tunnel's task, with a relay that never ends.
        spawn_tracked_proxy_task(
            session_id,
            PROXY_WORK_TUNNEL,
            relay_marking_activity(activity, std::future::pending::<()>()),
        );

        until("quiet", || session_only_has_idle_tunnels(session_id)).await;
        assert_eq!(describe_session_proxy_work(session_id), "1 HTTPS tunnel");

        // Each way, and at once: nothing else runs between the byte and the
        // look at the session.
        let mut byte = [0u8; 1];
        near.write_all(b"x").await.unwrap();
        far.read_exact(&mut byte).await.unwrap();
        assert!(!session_only_has_idle_tunnels(session_id), "a byte read");
        until("quiet again", || session_only_has_idle_tunnels(session_id)).await;
        far.write_all(b"y").await.unwrap();
        assert!(!session_only_has_idle_tunnels(session_id), "a byte written");

        until("quiet at last", || {
            session_only_has_idle_tunnels(session_id)
        })
        .await;
        assert_eq!(abort_session_idle_tunnels(session_id), 1);
        until("closed", || !session_has_active_proxy_work(session_id)).await;
    }

    #[tokio::test]
    async fn closing_idle_tunnels_leaves_exchanges_and_relays_alone() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        // A switch closes idle tunnels without asking, so it must touch nothing
        // else: an exchange in flight or a live relay still has to hold the
        // session, or a switch would silently drop captured traffic.
        let session_id = Uuid::new_v4();
        spawn_tracked_proxy_task(session_id, PROXY_WORK_TUNNEL, async move {
            std::future::pending::<()>().await;
        });
        spawn_tracked_proxy_task(session_id, PROXY_WORK_WEBSOCKET, async move {
            std::future::pending::<()>().await;
        });
        let exchange =
            remember_active_proxy_session_owner(session_id, PROXY_WORK_STREAMED_RESPONSE);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            describe_session_proxy_work(session_id),
            "1 HTTPS tunnel, 1 WebSocket relay, 1 streamed response"
        );

        assert_eq!(abort_session_idle_tunnels(session_id), 1);
        let deadline = Instant::now() + Duration::from_secs(30);
        while describe_session_proxy_work(session_id).contains("tunnel")
            && Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            describe_session_proxy_work(session_id),
            "1 WebSocket relay, 1 streamed response",
            "closing tunnels must not touch relays or exchanges"
        );

        assert_eq!(abort_session_tracked_tasks(session_id), 1);
        drop(exchange);
        let deadline = Instant::now() + Duration::from_secs(30);
        while session_has_active_proxy_work(session_id) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!session_has_active_proxy_work(session_id));
    }

    #[tokio::test]
    async fn intercept_abort_registration_is_session_scoped_and_releases_on_cancel() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let first = Uuid::new_v4();
        let other = Uuid::new_v4();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(run_abortable_intercept_wait(first, async move {
            ready_tx.send(()).unwrap();
            std::future::pending::<()>().await;
        }));
        ready_rx.await.unwrap();
        assert_eq!(abort_session_tracked_tasks(other), 0);
        assert_eq!(abort_session_idle_tunnels(first), 0);
        assert!(!task.is_finished());
        assert_eq!(abort_session_tracked_tasks(first), 1);
        assert!(task.await.unwrap().is_err());
        assert_eq!(abort_session_tracked_tasks(first), 0);

        assert_eq!(
            run_abortable_intercept_wait(first, async { 42 })
                .await
                .unwrap(),
            42
        );
        assert_eq!(abort_session_tracked_tasks(first), 0);
    }

    #[tokio::test]
    async fn intercept_abort_registration_releases_when_service_disappears() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let session_id = Uuid::new_v4();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(run_abortable_intercept_wait(session_id, async move {
            ready_tx.send(()).unwrap();
            std::future::pending::<()>().await;
        }));
        ready_rx.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(abort_session_tracked_tasks(session_id), 0);
    }

    #[tokio::test]
    async fn cancelled_intercept_response_closes_connection_and_obeys_head() {
        for method in ["GET", "HEAD"] {
            let response = cancelled_intercept_response(method);
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(response.headers()[CONNECTION], "close");
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            if method == "HEAD" {
                assert!(bytes.is_empty());
            } else {
                assert_eq!(
                    bytes.as_ref(),
                    b"Proxy intercept cancelled for a forced session switch."
                );
            }
        }
    }

    #[tokio::test]
    async fn forced_intercept_cancel_is_safe_when_activation_commit_fails() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-force-intercept-failed-activation");
        let original = state.session().await;
        original
            .runtime
            .update(
                serde_json::from_value(serde_json::json!({
                    "intercept_enabled": true, "intercept_scope_only": false
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        let target = state
            .sessions
            .create_session(Some("Synthetic target".into()))
            .unwrap();
        let held = tokio::spawn({
            let state = state.clone();
            async move {
                let (session, _owner) = state.session_with_proxy_owner().await;
                maybe_intercept_request(
                    &state,
                    session,
                    "127.0.0.1:1".parse().unwrap(),
                    editable_request("example.com"),
                    false,
                    (Utc::now(), Instant::now()),
                    None,
                )
                .await
            }
        });
        tokio::time::timeout(Duration::from_secs(30), async {
            while original.intercepts.list().await.is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        state
            .sessions
            .fail_next_activation(crate::session::SessionActivationFault::BeforeReplacement);
        assert!(state
            .activate_session_with_options(target.id, true)
            .await
            .is_err());
        assert!(held.await.unwrap().is_err());
        assert_eq!(state.active_session_summary().await.id, original.id());
        assert!(original.intercepts.list().await.is_empty());
        // Its row is stored in a moment, and nothing else is left.
        wait_for_session_proxy_work_to_finish(original.id(), Duration::from_secs(30)).await;
        assert!(!session_has_active_proxy_work(original.id()));
        assert_eq!(abort_session_tracked_tasks(original.id()), 0);
        assert_eq!(
            state.activate_session(target.id).await.unwrap().id,
            target.id
        );
        drop(original);
        drop(state);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // Whoever read or edited it had nothing left of it, and HTTP no row.
    #[tokio::test]
    async fn what_a_forced_switch_takes_out_of_intercept_leaves_a_row() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-held-row-forced-switch");
        let session = state.session().await;
        let settings = serde_json::json!({
            "intercept_enabled": true, "intercept_scope_only": false
        });
        let settings = serde_json::from_value(settings).unwrap();
        session.runtime.update(settings).await.unwrap();
        for (what, status, note) in [
            ("request", None, HELD_REQUEST_SWITCHED_NOTE),
            ("response", Some(200), HELD_ANSWER_SWITCHED_NOTE),
        ] {
            let held = tokio::spawn({
                let (state, session) = (state.clone(), session.clone());
                async move {
                    if what == "request" {
                        let peer = "127.0.0.1:1".parse().unwrap();
                        let (request, now) = (editable_request(what), (Utc::now(), Instant::now()));
                        maybe_intercept_request(&state, session, peer, request, false, now, None)
                            .await
                            .is_err()
                    } else {
                        let record = captured_transaction(what);
                        let (headers, body) = (HeaderMap::new(), Bytes::from_static(b"ok"));
                        let ok = (StatusCode::OK, None);
                        maybe_intercept_response(&state, session, &record, ok, &headers, &body)
                            .await
                            .is_err()
                    }
                }
            });
            while session.intercepts.held().await + session.response_intercepts.held().await == 0 {
                tokio::task::yield_now().await;
            }
            assert_eq!(abort_session_carriers(session.id()), 1);
            assert!(held.await.unwrap(), "the {what} was let go");
            drain_proxy_connections(Duration::from_secs(30)).await;
            let rows = session.store.snapshot(None).await;
            let kept: Vec<_> = rows.iter().filter(|row| row.host == what).collect();
            let [row] = kept[..] else {
                panic!("{} rows of the held {what}", kept.len());
            };
            assert_eq!(
                (row.status, &row.notes[..]),
                (status, &[note.to_string()][..])
            );
        }
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // The port of the client is noise, and so is an address when it is this
    // machine's: the line names another device alone.
    #[tokio::test]
    async fn a_held_request_is_named_in_the_log_and_leads_to_the_queue() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-held-request-event");
        let session = state.session().await;
        let settings = serde_json::json!({
            "intercept_enabled": true, "intercept_scope_only": false
        });
        let settings = serde_json::from_value(settings).unwrap();
        session.runtime.update(settings).await.unwrap();
        for (peer, said) in [
            ("127.0.0.1:5000", "GET example.com/"),
            ("192.0.2.7:5000", "GET example.com/ from 192.0.2.7"),
        ] {
            let held = tokio::spawn({
                let (state, session) = (state.clone(), session.clone());
                let (peer, request) = (peer.parse().unwrap(), editable_request("example.com"));
                let now = (Utc::now(), Instant::now());
                async move {
                    maybe_intercept_request(&state, session, peer, request, false, now, None).await
                }
            });
            while session.intercepts.list().await.is_empty() {
                tokio::task::yield_now().await;
            }
            let id = session.intercepts.list().await[0].id;
            let queued = &session.event_log.list(Some(1)).await[0];
            let queued = serde_json::to_value(queued).unwrap();
            assert_eq!(queued["message"], said);
            let here = serde_json::json!({ "screen": "intercept", "id": id });
            assert_eq!(queued["about"], here);
            session.intercepts.drop_all().await;
            assert!(held.await.unwrap().is_ok());
        }
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn a_full_intercept_queue_says_once_how_many_it_let_go() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        for what in ["request", "response"] {
            let (state, data_dir) = test_proxy_state("sniper-full-intercept-queue");
            let session = state.session().await;
            session
                .runtime
                .update(
                    serde_json::from_value(serde_json::json!({
                        "intercept_enabled": true, "intercept_scope_only": false
                    }))
                    .unwrap(),
                )
                .await
                .unwrap();
            let hold = |count: usize| {
                for _ in 0..count {
                    let (state, session) = (state.clone(), session.clone());
                    let peer = "127.0.0.1:1".parse().unwrap();
                    let request = editable_request("example.com");
                    tokio::spawn(async move {
                        if what == "request" {
                            let now = (Utc::now(), Instant::now());
                            let _ = maybe_intercept_request(
                                &state, session, peer, request, false, now, None,
                            )
                            .await;
                            return;
                        }
                        let record = TransactionRecord::http(
                            Utc::now(),
                            request.method,
                            request.scheme,
                            request.host,
                            request.path,
                            Some(200),
                            0,
                            message_record_with_sizes(0, None, false),
                            None,
                            Vec::new(),
                            None,
                            None,
                        );
                        let _ = maybe_intercept_response(
                            &state,
                            session,
                            &record,
                            (StatusCode::OK, None),
                            &HeaderMap::new(),
                            &Bytes::new(),
                        )
                        .await;
                    });
                }
            };
            // Time for a line that should not come. One that should is waited for, by
            // its words: the log keeps few lines here, and lets the older ones go.
            let told = async |newest: &str| {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                let deadline = Instant::now() + Duration::from_secs(30);
                loop {
                    let events = session.event_log.list(None).await;
                    let told: Vec<_> = events
                        .into_iter()
                        .filter(|event| event.title == "Intercept queue full")
                        .map(|event| event.message)
                        .collect();
                    let has_come = told.first().is_some_and(|it| it.starts_with(newest));
                    if newest.is_empty() || has_come || Instant::now() >= deadline {
                        break told;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            };

            hold(MAX_INTERCEPT_QUEUE_ENTRIES);
            assert_eq!(told("").await, Vec::<String>::new(), "nothing went yet");

            hold(3);
            let first = told(&format!("3 held {what}s ")).await;
            assert_eq!(first.len(), 1, "{first:?}");
            assert!(first[0].starts_with("3 held"), "{first:?}");

            // It is still full, which was said.
            hold(2);
            assert_eq!(told("").await, first);

            // With room again the rest is said, and a queue that fills up
            // after that is a new line.
            if what == "request" {
                session.intercepts.drop_all().await;
            } else {
                session.response_intercepts.drop_all().await;
            }
            let more = format!("2 held {what}s ");
            let second = told(&more).await;
            assert_eq!(second.len(), 2, "{second:?}");
            assert!(second[0].starts_with(&more), "{second:?}");
            hold(MAX_INTERCEPT_QUEUE_ENTRIES + 1);
            let more = format!("1 held {what} ");
            let third = told(&more).await;
            assert!(third[0].starts_with(&more), "{third:?}");

            session.intercepts.drop_all().await;
            session.response_intercepts.drop_all().await;
            let _ = std::fs::remove_dir_all(data_dir);
        }
    }

    #[tokio::test]
    async fn aborting_session_tasks_releases_work_that_never_finishes() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        // An HTTPS tunnel or a WebSocket relay runs for as long as the client
        // keeps it open, so waiting never clears it. A forced session switch has
        // to be able to cut them, which is what abort_session_tracked_tasks does.
        let session_id = Uuid::new_v4();
        assert!(!session_has_active_proxy_work(session_id));

        spawn_tracked_proxy_task(session_id, PROXY_WORK_TUNNEL, async move {
            std::future::pending::<()>().await;
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(session_has_active_proxy_work(session_id));
        assert_eq!(describe_session_proxy_work(session_id), "1 HTTPS tunnel");

        assert_eq!(abort_session_tracked_tasks(session_id), 1);
        let deadline = Instant::now() + Duration::from_secs(30);
        while session_has_active_proxy_work(session_id) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            !session_has_active_proxy_work(session_id),
            "aborting the task must release the session"
        );
        assert_eq!(describe_session_proxy_work(session_id), "");
    }

    // A task that panics unwinds past whatever follows its work. What it
    // left behind kept counting as a live connection, which a shutdown waits
    // for until its time is up.
    #[tokio::test]
    async fn a_tracked_task_that_panics_leaves_no_connection_behind() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let session_id = Uuid::new_v4();
        let left = || connections_where(|owner| owner == ConnectionOwner::Storing(session_id));
        spawn_tracked_proxy_task(session_id, PROXY_WORK_CAPTURE_TASK, async move {
            panic!("a task of this test panics");
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        while session_has_active_proxy_work(session_id) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(left().len(), 0, "the connection is still listed");
        assert_eq!(
            abort_session_tracked_tasks(session_id),
            0,
            "its abort handle is still kept"
        );
    }

    // A runtime that ends drops the tasks that it has not begun. Each left its
    // connection on the list of the process, and every drain in another test then
    // took its whole minute.
    #[test]
    fn a_task_that_never_began_leaves_no_connection_behind() {
        let session_id = Uuid::new_v4();
        let runtime = tokio::runtime::Builder::new_current_thread();
        let runtime = { runtime }.enable_all().build().unwrap();
        runtime.block_on(async {
            spawn_tracked_proxy_task(session_id, PROXY_WORK_CAPTURE_TASK, async {});
        });
        drop(runtime);

        let connections = ACTIVE_PROXY_CONNECTIONS.lock().unwrap();
        let mut owners = connections.values().map(|(owner, _)| *owner);
        assert!(!owners.any(|owner| owner == ConnectionOwner::Storing(session_id)));
        drop(connections);
        assert_eq!(abort_session_tracked_tasks(session_id), 0);
    }

    #[tokio::test]
    async fn a_send_that_is_stopped_while_its_answer_is_stored_keeps_its_row() {
        let data_dir = std::env::temp_dir().join(format!("sniper-stored-{}", Uuid::new_v4()));
        let state = Arc::new(
            AppState::new(crate::config::AppConfig {
                proxy_addr: "127.0.0.1:0".parse().unwrap(),
                ui_addr: "127.0.0.1:0".parse().unwrap(),
                max_entries: 100,
                max_transaction_entries: 100,
                body_preview_bytes: 4096,
                data_dir: data_dir.clone(),
            })
            .unwrap(),
        );
        let session = state.session().await;
        let request: EditableRequest = serde_json::from_value(serde_json::json!({
            "scheme": "http", "host": "shop.example.com", "method": "GET", "path": "/",
            "headers": [], "body": "", "body_encoding": "utf8", "preview_truncated": false,
        }))
        .unwrap();
        let capture = super::intercept_request_original(&request, 4096).message;
        let mut record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "http".to_string(),
            "shop.example.com".to_string(),
            "/".to_string(),
            Some(200),
            1,
            capture,
            None,
            Vec::new(),
            None,
            None,
        );
        let id = record.id;
        let busy = session.store.hold_inserts().await;
        let store = super::store_sent_record(&state, &session, &mut record);
        assert!(tokio::time::timeout(Duration::from_millis(50), store)
            .await
            .is_err());
        drop(busy);
        for _ in 0..3_000 {
            if session.store.get(id).await.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(session.store.get(id).await.is_some());
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn an_intercept_edit_records_the_client_request_line_not_just_headers_and_body() {
        // The original view rebuilds the request line from the record's own method
        // and path. Keeping only headers and a body meant an edit to the query
        // string rendered byte-for-byte identical to the modified request.
        let client_request = EditableRequest {
            scheme: "https".to_string(),
            host: "edit.example".to_string(),
            method: "POST".to_string(),
            path: "/pay?amount=25000&hash=abc".to_string(),
            headers: vec![HeaderRecord {
                name: "content-type".to_string(),
                value: "application/json".to_string(),
            }],
            body: "{\"a\":1}".to_string(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };

        let original = super::intercept_request_original(&client_request, 4096);
        assert_eq!(original.method, "POST");
        assert_eq!(original.path, "/pay?amount=25000&hash=abc");
        assert_eq!(original.message.body_preview, "{\"a\":1}");

        // And the record carries the request line through to the client.
        let record = TransactionRecord::http(
            Utc::now(),
            "POST".to_string(),
            "https".to_string(),
            "edit.example".to_string(),
            "/pay?amount=1&hash=zzz".to_string(),
            Some(200),
            1,
            original.message.clone(),
            None,
            Vec::new(),
            Some(original),
            None,
        );
        assert_eq!(record.original_method.as_deref(), Some("POST"));
        assert_eq!(
            record.original_path.as_deref(),
            Some("/pay?amount=25000&hash=abc")
        );
    }

    #[test]
    fn proxy_editable_request_preserves_raw_compressed_body_and_headers() {
        let compressed = Bytes::from_static(&[0x1f, 0x8b, 0x08, 0x00, 0x00]);
        let request = Request::builder()
            .method("POST")
            .uri("http://example.com/upload")
            .header(HOST, "example.com")
            .header(http::header::CONTENT_ENCODING, "gzip")
            .header(CONTENT_LENGTH, compressed.len().to_string())
            .body(())
            .unwrap();
        let (parts, _) = request.into_parts();
        let absolute_uri: Uri = "http://example.com/upload".parse().unwrap();

        let editable = editable_request_from_parts(&parts, &compressed, &absolute_uri);

        assert_eq!(editable.body_encoding, BodyEncoding::Base64);
        assert_eq!(editable.body_bytes(), compressed.as_ref());
        assert!(editable.headers.iter().any(|header| {
            header.name.eq_ignore_ascii_case("content-encoding") && header.value == "gzip"
        }));
        assert!(editable
            .headers
            .iter()
            .any(|header| header.name.eq_ignore_ascii_case("content-length")));
    }

    #[test]
    fn proxy_intercept_preserves_utf8_shaped_binary_bodies() {
        let body = Bytes::from_static(b"\x0a\x03A\r\n");
        for mime in [
            "application/protobuf",
            "application/msgpack",
            "application/cbor",
            "application/grpc+json",
        ] {
            let request = Request::builder()
                .method("POST")
                .uri("http://example.com/upload")
                .header(CONTENT_TYPE, mime)
                .body(())
                .unwrap();
            let (parts, _) = request.into_parts();
            let uri: Uri = "http://example.com/upload".parse().unwrap();
            let editable = editable_request_from_parts(&parts, &body, &uri);
            assert_eq!(editable.body_encoding, BodyEncoding::Base64);
            assert_eq!(editable.body_bytes(), body.as_ref());
        }
    }

    #[test]
    fn proxy_editable_request_canonicalizes_plain_chunked_body() {
        let body = Bytes::from_static(b"hello");
        let request = Request::builder()
            .method("POST")
            .uri("http://example.com/upload")
            .header(HOST, "example.com")
            .header(TRANSFER_ENCODING, "chunked")
            .header(CONTENT_LENGTH, "999")
            .body(())
            .unwrap();
        let (parts, _) = request.into_parts();
        let absolute_uri: Uri = "http://example.com/upload".parse().unwrap();

        let editable = editable_request_from_parts(&parts, &body, &absolute_uri);

        assert_eq!(editable.body_encoding, BodyEncoding::Utf8);
        assert_eq!(editable.body, "hello");
        assert!(!editable
            .headers
            .iter()
            .any(|header| header.name.eq_ignore_ascii_case("transfer-encoding")));
        let content_lengths = editable
            .headers
            .iter()
            .filter(|header| header.name.eq_ignore_ascii_case("content-length"))
            .collect::<Vec<_>>();
        assert_eq!(content_lengths.len(), 1);
        assert_eq!(content_lengths[0].value, "5");
    }

    #[test]
    fn held_chunked_response_is_described_by_its_length() {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/html"));
        headers.insert(TRANSFER_ENCODING, HeaderValue::from_static("chunked"));
        let framing = |response: &EditableResponse| {
            response
                .headers
                .iter()
                .filter(|header| {
                    header.name.eq_ignore_ascii_case("transfer-encoding")
                        || header.name.eq_ignore_ascii_case("content-length")
                })
                .map(|header| format!("{}: {}", header.name, header.value))
                .collect::<Vec<_>>()
        };

        let held = editable_response_from_parts(StatusCode::OK, &headers, b"hello");
        assert_eq!(framing(&held), ["content-length: 5"]);
        // A HEAD answer arrives chunked with no body; its length is not zero.
        let empty = editable_response_from_parts(StatusCode::OK, &headers, b"");
        assert!(framing(&empty).is_empty());
    }

    #[test]
    fn connect_target_rejects_non_authority_path_before_upgrade() {
        let uri: Uri = "/".parse().unwrap();
        let error = connect_target(&uri).unwrap_err();

        assert!(error
            .to_string()
            .contains("invalid CONNECT target authority"));
    }

    #[test]
    fn connect_host_header_must_match_target_authority() {
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_static("attacker.example:443"));

        let error = validate_connect_host_header(&headers, "127.0.0.1:443").unwrap_err();

        assert!(error
            .to_string()
            .contains("does not match CONNECT target authority"));
    }

    #[test]
    fn connect_host_header_accepts_matching_ipv6_authority() {
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_static("[::1]:443"));

        validate_connect_host_header(&headers, "[::1]:443").unwrap();
    }

    #[test]
    fn render_resources_are_only_what_draws() {
        let allowed = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(
                http::header::CONTENT_TYPE,
                HeaderValue::from_str(value).unwrap(),
            );
            render_resource_content_type(&headers)
        };
        assert_eq!(allowed("image/png").as_deref(), Some("image/png"));
        assert_eq!(
            allowed("Text/CSS; charset=utf-8").as_deref(),
            Some("text/css")
        );
        for drawable in [
            "font/woff2",
            "image/svg+xml",
            "application/octet-stream",
            "application/font-woff",
        ] {
            assert!(allowed(drawable).is_some(), "{drawable}");
        }
        for active in [
            "text/html",
            "application/javascript",
            "text/javascript",
            "application/json",
        ] {
            assert!(allowed(active).is_none(), "{active}");
        }
        assert!(render_resource_content_type(&HeaderMap::new()).is_none());
    }

    #[tokio::test]
    async fn another_machine_is_refused_the_ports_of_a_browser_sniper_opened() {
        let (state, data_dir) = test_proxy_state("sniper-proxy-driver-ports");
        let profile = data_dir.join("browser-profiles").join("example");
        let remote: IpAddr = "192.0.2.10".parse().unwrap();
        let local: IpAddr = "127.0.0.1".parse().unwrap();
        let devtools: Uri = "http://127.0.0.1:45123/json/version".parse().unwrap();
        assert!(!remote_client_reaches_guarded(&state, remote, &devtools).await);

        crate::browser::remember_driver_ports(&profile, vec![45123]);
        assert!(remote_client_reaches_guarded(&state, remote, &devtools).await);
        assert!(!remote_client_reaches_guarded(&state, local, &devtools).await);

        // Once the browser exits the port is anyone's again.
        crate::browser::forget_driver_ports(&profile);
        assert!(!remote_client_reaches_guarded(&state, remote, &devtools).await);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A session port is one more second hop: a client that makes Sniper
    // connect to it arrives there as a local client.
    #[tokio::test]
    async fn another_machine_is_refused_a_session_port() {
        let (state, data_dir) = test_proxy_state("sniper-proxy-session-port-guard");
        let agent = state
            .create_inactive_session(Some("agent".into()))
            .await
            .unwrap()
            .id;
        let status = state.open_session_port(agent).await.unwrap();
        let port = status.proxy_port.unwrap();
        let remote: IpAddr = "192.0.2.10".parse().unwrap();
        let local: IpAddr = "127.0.0.1".parse().unwrap();
        let targets = [
            format!("http://127.0.0.1:{port}/"),
            format!("http://[::1]:{port}/"),
            format!("http://example.com:{port}/"),
        ];
        for target in &targets {
            let uri: Uri = target.parse().unwrap();
            assert!(
                remote_client_reaches_guarded(&state, remote, &uri).await,
                "{target}"
            );
            assert!(
                !remote_client_reaches_guarded(&state, local, &uri).await,
                "{target}"
            );
        }

        // Once it is closed the port is anyone's again.
        state.close_session_port(agent).await.unwrap();
        for target in &targets {
            let uri: Uri = target.parse().unwrap();
            assert!(
                !remote_client_reaches_guarded(&state, remote, &uri).await,
                "{target}"
            );
        }
        let _ = std::fs::remove_dir_all(data_dir);
    }

    /// A WebSocket the session captured that a relay still carries.
    async fn live_relay(state: &Arc<AppState>, session: &Arc<SessionContext>) -> Uuid {
        let websocket_id = Uuid::new_v4();
        session
            .websockets
            .open(WebSocketSessionRecord {
                id: websocket_id,
                sequence: 0,
                started_at: Utc::now(),
                closed_at: None,
                duration_ms: None,
                scheme: "wss".to_string(),
                host: "example.test".to_string(),
                path: "/ws".to_string(),
                status: Some(StatusCode::SWITCHING_PROTOCOLS.as_u16()),
                request: MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 1024),
                response: None,
                frames: Vec::new(),
                notes: Vec::new(),
            })
            .await;
        let (abort, registration) = AbortHandle::new_pair();
        remember_live_websocket_relay(
            websocket_id,
            Some(WebSocketRecorder::start(
                state,
                session,
                websocket_id,
                Instant::now(),
            )),
            session,
            abort,
        );
        // The relay's task, as `handle_websocket_upgrade` runs it.
        spawn_tracked_proxy_task(session.id(), PROXY_WORK_WEBSOCKET, async move {
            let _ = Abortable::new(std::future::pending::<()>(), registration).await;
            forget_live_websocket_relay_unless_close_pending(websocket_id);
        });
        websocket_id
    }

    // Closing must leave nothing that refuses a delete: a relay cut from
    // outside stays registered, and a save still pending holds the session.
    #[tokio::test]
    async fn closing_a_session_port_ends_its_work_so_the_session_can_be_deleted() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-proxy-port-close");
        let agent = state
            .create_inactive_session(Some("agent".into()))
            .await
            .unwrap()
            .id;
        state.open_session_port(agent).await.unwrap();
        let session = state.session_port_context(agent).unwrap();
        let websocket_id = live_relay(&state, &session).await;
        spawn_tracked_proxy_task(agent, PROXY_WORK_TUNNEL, std::future::pending());
        mark_session_persist_pending(&state, &session);
        assert!(session_has_live_websocket_relays(agent));

        state.close_session_port(agent).await.unwrap();

        assert!(!session_has_live_websocket_relays(agent));
        assert!(!session_has_active_proxy_work(agent));
        assert!(!session_has_pending_persist(agent));
        let closed = session.websockets.get(websocket_id).await.unwrap();
        assert!(closed.closed_at.is_some());
        assert!(closed.notes.iter().any(|note| note.contains("port")));
        state.delete_session(agent).await.unwrap();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn closing_a_session_port_saves_what_the_port_logged() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-proxy-port-close-log");
        let agent = state.create_inactive_session(None).await.unwrap().id;
        state.open_session_port(agent).await.unwrap();
        let session = state.session_port_context(agent).unwrap();
        session
            .event_log
            .push(EventLevel::Warn, "proxy", "Upstream request failed", "why")
            .await;

        state.close_session_port(agent).await.unwrap();

        let saved = state.sessions.load_context_read_only(agent).unwrap();
        let log = saved.event_log.list(None).await;
        assert!(log.iter().any(|entry| entry.message == "why"), "{log:?}");
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn closing_a_session_port_leaves_work_the_api_started() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-proxy-port-close-api-work");
        let agent = state
            .create_inactive_session(Some("agent".into()))
            .await
            .unwrap()
            .id;
        state.open_session_port(agent).await.unwrap();
        let replay = remember_active_proxy_session_owner(agent, PROXY_WORK_REPLAY);
        // Post-capture work, as a Replay starts it. It outlasts the moment the
        // close gives a request to finish, so it is still running when the
        // close cuts what the port carried.
        let finished = Arc::new(AtomicBool::new(false));
        let done = finished.clone();
        spawn_tracked_proxy_task(agent, PROXY_WORK_CAPTURE_TASK, async move {
            tokio::time::sleep(SESSION_PORT_CLOSE_WAIT + Duration::from_millis(500)).await;
            done.store(true, Ordering::Release);
        });

        state.close_session_port(agent).await.unwrap();

        assert!(finished.load(Ordering::Acquire), "the close cut it");
        assert_eq!(describe_session_proxy_work(agent), "1 replay");
        drop(replay);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // Closing is what was asked, and it happened. A save that then fails is
    // not a reason to answer that the close failed.
    #[tokio::test]
    async fn a_port_is_closed_even_when_its_session_cannot_be_saved() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-proxy-port-close-unsaved");
        let agent = state
            .create_inactive_session(Some("agent".into()))
            .await
            .unwrap()
            .id;
        let opened = state.open_session_port(agent).await.unwrap();
        let session = state.session_port_context(agent).unwrap();
        mark_session_persist_pending(&state, &session);
        let storage = session.storage_dir().to_path_buf();
        let held = storage.with_extension("held");
        std::fs::rename(&storage, &held).unwrap();
        std::fs::write(&storage, b"storage unavailable").unwrap();

        let closed = state.close_session_port(agent).await.unwrap();

        assert!(!closed.open);
        assert_eq!(closed.proxy_port, opened.proxy_port);
        assert!(session_has_pending_persist(agent));
        let events = session.event_log.snapshot(None).await;
        assert!(
            events
                .iter()
                .any(|event| event.title == "Session port closed, session not saved"),
            "{events:?}"
        );
        std::fs::remove_file(&storage).unwrap();
        std::fs::rename(&held, &storage).unwrap();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A relay cut by its outer task never forgets itself, and that entry then
    // refused every delete of the session until Sniper restarted.
    #[tokio::test]
    async fn a_forced_switch_leaves_no_relay_that_refuses_a_delete() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-proxy-forced-switch-relay");
        let first = state.session().await;
        let websocket_id = live_relay(&state, &first).await;

        state
            .create_inactive_session(Some("second".into()))
            .await
            .unwrap();
        let second = state.list_sessions().await;
        let second = second.iter().find(|s| s.id != first.id()).unwrap().id;
        state
            .activate_session_with_options(second, true)
            .await
            .unwrap();

        assert!(!session_has_live_websocket_relays(first.id()));
        assert!(first
            .websockets
            .get(websocket_id)
            .await
            .unwrap()
            .closed_at
            .is_some());
        state.delete_session(first.id()).await.unwrap();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // The page opened its WebSocket again while the switch waited for the first
    // one to go.
    #[tokio::test]
    async fn a_forced_switch_leaves_no_relay_that_opened_while_it_cut_others() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-proxy-forced-switch-reopened");
        let first = state.session().await;
        let second = state
            .create_inactive_session(Some("second".into()))
            .await
            .unwrap()
            .id;
        let (cut, is_cut) = tokio::sync::oneshot::channel::<()>();
        spawn_tracked_proxy_task(first.id(), PROXY_WORK_TUNNEL, async move {
            let _cut = cut;
            std::future::pending::<()>().await;
        });
        let reopened = tokio::spawn({
            let (state, first) = (state.clone(), first.clone());
            async move {
                let _ = is_cut.await;
                live_relay(&state, &first).await
            }
        });
        // It holds the switch until the relay is there.
        let (relay, is_open) = tokio::sync::oneshot::channel();
        spawn_tracked_proxy_task(first.id(), PROXY_WORK_CAPTURE_TASK, async move {
            relay.send(reopened.await.unwrap()).unwrap();
        });

        state
            .activate_session_with_options(second, true)
            .await
            .unwrap();

        let websocket_id = is_open.await.unwrap();
        assert!(!session_has_live_websocket_relays(first.id()));
        let relay = first.websockets.get(websocket_id).await.unwrap();
        assert!(relay.closed_at.is_some());
        state.delete_session(first.id()).await.unwrap();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // `force` cuts what holds the session the main listener leaves. The
    // session it moves to has only work the API started there, a Fuzzer
    // attack for one, and cutting that would lose it for nothing.
    #[tokio::test]
    async fn a_forced_switch_cuts_nothing_in_the_session_it_moves_to() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-proxy-forced-switch-target");
        let target = state
            .create_inactive_session(Some("target".into()))
            .await
            .unwrap()
            .id;
        let context = state.session_context_for_id(target).await.unwrap();
        spawn_tracked_proxy_task(
            target,
            PROXY_WORK_CAPTURE_TASK,
            std::future::pending::<()>(),
        );

        state
            .activate_session_with_options(target, true)
            .await
            .unwrap();

        assert!(session_has_active_proxy_work(target), "its task still runs");
        assert!(Arc::ptr_eq(&state.session().await, &context));
        assert_eq!(abort_session_tracked_tasks(target), 1);
        wait_for_session_proxy_work_to_finish(target, Duration::from_secs(30)).await;
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // Cut between the journal and the list in memory, the row of a request that
    // its client had the answer to was in neither session.
    #[tokio::test]
    async fn a_forced_switch_lets_the_row_of_an_answered_request_be_stored() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-proxy-forced-switch-stores");
        let original = state.session().await.id();
        let target = state
            .create_inactive_session(Some("target".into()))
            .await
            .unwrap()
            .id;
        let (cut, is_cut) = tokio::sync::oneshot::channel::<()>();
        spawn_tracked_proxy_task(original, PROXY_WORK_TUNNEL, async move {
            let _cut = cut;
            std::future::pending::<()>().await;
        });
        let began = Instant::now();
        let (stored, is_stored) = tokio::sync::oneshot::channel();
        spawn_tracked_proxy_task(original, PROXY_WORK_CAPTURE_TASK, async move {
            let _ = is_cut.await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            stored.send(()).unwrap();
        });

        state
            .activate_session_with_options(target, true)
            .await
            .unwrap();

        // On a machine that is too busy it was at it for as long as it may be.
        let took = began.elapsed();
        assert!(
            is_stored.await.is_ok() || took >= crate::state::SESSION_SWITCH_CAPTURE_LIMIT,
            "what stores the row was cut after {took:?}"
        );
        assert_eq!(state.session().await.id(), target);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A forced switch that ran out of time cut every such task, the one that had
    // just begun to store an answered request too.
    #[tokio::test]
    async fn only_a_capture_task_that_took_too_long_is_cut() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let session = Uuid::new_v4();
        for reason in [PROXY_WORK_CAPTURE_TASK, PROXY_WORK_TUNNEL] {
            spawn_tracked_proxy_task(session, reason, std::future::pending::<()>());
        }
        let cut = |limit| abort_session_capture_tasks(session, limit);

        assert_eq!(cut(Duration::from_secs(600)), 0);
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(cut(Duration::from_millis(10)), 1);
        assert_eq!(abort_session_tracked_tasks(session), 1, "the tunnel");
    }

    // Another port for the proxy and a shutdown cut whatever was left after a
    // moment, the task that stored an answered request too.
    #[tokio::test]
    async fn a_drain_lets_the_row_of_an_answered_request_be_stored() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let short = Duration::from_millis(100);
        for is_shutdown in [false, true] {
            let session = Uuid::new_v4();
            let (cut, is_cut) = tokio::sync::oneshot::channel::<()>();
            spawn_tracked_proxy_task(session, PROXY_WORK_TUNNEL, async move {
                let _cut = cut;
                std::future::pending::<()>().await;
            });
            let (stored, is_stored) = tokio::sync::oneshot::channel();
            spawn_tracked_proxy_task(session, PROXY_WORK_CAPTURE_TASK, async move {
                let _ = is_cut.await;
                tokio::time::sleep(short / 2).await;
                let _ = stored.send(());
            });
            if is_shutdown {
                drain_proxy_connections(short).await;
            } else {
                drain_main_listener(session, short).await;
            }
            is_stored.await.expect("what stores the row was cut");
        }
    }

    // A page with a WebSocket had each forced switch, and each close of a session
    // port, write the whole session again.
    #[tokio::test]
    async fn closing_a_websocket_writes_no_captured_traffic_again() {
        let (state, data_dir) = test_proxy_state("sniper-proxy-ws-close-light");
        let session = state.session().await;
        state.persist_active_session().await.unwrap();
        let file = session.storage_dir().join("snapshot.json");
        let written = || std::fs::metadata(&file).unwrap().modified().unwrap();
        let before = written();
        let id = Uuid::new_v4();
        session
            .open_websocket_capture(websocket_record(id))
            .await
            .unwrap();
        let (abort, _registration) = AbortHandle::new_pair();
        let recorder = WebSocketRecorder::start(&state, &session, id, Instant::now());
        remember_live_websocket_relay(id, Some(recorder), &session, abort);

        close_session_websocket_relays(&state, session.id(), "test cut the relay.")
            .await
            .unwrap();

        assert_eq!(written(), before);
        assert!(!session_has_live_websocket_relays(session.id()));
        let reloaded = state.sessions.load_context_read_only(session.id()).unwrap();
        let record = reloaded.websockets.get(id).await.unwrap();
        assert!(record.closed_at.is_some());
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn another_machine_is_refused_every_port_sniper_listens_on() {
        let (state, data_dir) = test_proxy_state("sniper-proxy-own-ports");
        state
            .set_active_proxy_addr("127.0.0.1:18080".parse().unwrap())
            .await;
        state
            .set_active_ui_addr("127.0.0.1:18081".parse().unwrap())
            .await;
        let remote: IpAddr = "192.0.2.10".parse().unwrap();
        let local: IpAddr = "127.0.0.1".parse().unwrap();
        let mut refused = vec![
            // The proxy itself: a tunnel to it arrives there as a local client.
            "http://127.0.0.1:18080/".to_string(),
            "http://[::1]:18080/".to_string(),
            // The connection looks a name up again, so no lookup here can clear it.
            "http://example.com:18080/".to_string(),
            "http://example.com:18081/".to_string(),
        ];
        // A UI on every interface is announced as 127.0.0.1 and answers on the others.
        for ip in local_interface_ips() {
            if !ip.is_loopback() {
                refused.push(match ip {
                    IpAddr::V4(ip) => format!("http://{ip}:18081/"),
                    IpAddr::V6(ip) => format!("http://[{ip}]:18081/"),
                });
            }
        }
        for target in &refused {
            let uri: Uri = target.parse().unwrap();
            assert!(
                remote_client_reaches_guarded(&state, remote, &uri).await,
                "{target}"
            );
            assert!(
                !remote_client_reaches_guarded(&state, local, &uri).await,
                "{target}"
            );
        }
        for open in [
            // Other ports of this machine stay reachable from a phone.
            "http://127.0.0.1:3000/",
            "http://example.com:3000/",
            // The same port on another machine is not Sniper's.
            "http://192.0.2.44:18080/",
            // The page Sniper serves itself is never dialled.
            "http://sniper:18080/",
        ] {
            let uri: Uri = open.parse().unwrap();
            assert!(
                !remote_client_reaches_guarded(&state, remote, &uri).await,
                "{open}"
            );
        }
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // The connections a listener accepted live on after it goes down: its
    // accept task ends and they do not. A client on another machine that
    // keeps one must still be refused the listener's address, or it opens a
    // tunnel there while the listener is down, sends nothing until it is back,
    // and arrives on it as a local client, which the UI trusts.
    #[tokio::test]
    async fn another_machine_is_refused_the_main_listener_s_address_while_it_is_down() {
        let (state, data_dir) = test_proxy_state("sniper-proxy-down-guard");
        state
            .set_active_proxy_addr("0.0.0.0:18080".parse().unwrap())
            .await;
        state.set_proxy_online(false);
        let remote: IpAddr = "192.0.2.10".parse().unwrap();
        let local: IpAddr = "127.0.0.1".parse().unwrap();
        for target in ["http://127.0.0.1:18080/", "http://example.com:18080/"] {
            let uri: Uri = target.parse().unwrap();
            assert!(
                remote_client_reaches_guarded(&state, remote, &uri).await,
                "{target}"
            );
            assert!(
                !remote_client_reaches_guarded(&state, local, &uri).await,
                "{target}"
            );
        }
        // For this machine the address is whoever has the port now.
        let session = state.session().await;
        let uri: Uri = "http://127.0.0.1:18080/".parse().unwrap();
        assert_eq!(own_proxy_listener_for(&state, &session, &uri).await, None);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn another_machine_is_refused_the_proxy_listener_itself() {
        let (state, data_dir) = test_proxy_state("sniper-proxy-self-guard");
        state
            .set_active_proxy_addr("0.0.0.0:18080".parse().unwrap())
            .await;
        let remote: IpAddr = "192.0.2.10".parse().unwrap();
        let local: IpAddr = "127.0.0.1".parse().unwrap();
        let proxy_loopback: Uri = "http://127.0.0.1:18080/".parse().unwrap();
        assert!(remote_client_reaches_guarded(&state, remote, &proxy_loopback).await);
        assert!(!remote_client_reaches_guarded(&state, local, &proxy_loopback).await);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A relay often listens on the port of the service it relays, 443 for a
    // TLS relay. Another machine is refused that port on this machine, where
    // the relay is. The same port anywhere else is the service itself: with
    // every name refused, a phone got 403 for each HTTPS request it made.
    #[tokio::test]
    async fn another_machine_is_refused_a_relay_s_port_on_this_machine_only() {
        let (state, data_dir) = test_proxy_state("sniper-proxy-relay-guard");
        let session = state.session().await;
        let _relay = state
            .own_listeners()
            .guard_capture_listener("0.0.0.0:443".parse().unwrap());
        let remote: IpAddr = "192.0.2.10".parse().unwrap();
        let local: IpAddr = "127.0.0.1".parse().unwrap();
        let refused = |client: IpAddr, target: &str| {
            let (state, session) = (state.clone(), session.clone());
            let uri: Uri = target.parse().unwrap();
            async move {
                remote_client_reaches_guarded(&state, client, &uri).await
                    || remote_client_reaches_relay(&state, &session, client, &uri).await
            }
        };
        for target in [
            "https://127.0.0.1/",
            "https://[::1]/",
            "http://127.0.0.1:443/",
            // A name is looked up, and this one is this machine.
            "https://localhost/",
        ] {
            assert!(refused(remote, target).await, "{target}");
            assert!(!refused(local, target).await, "{target}");
        }
        for open in [
            "https://example.com/",
            "https://192.0.2.44/",
            "https://example.com:8443/",
        ] {
            assert!(!refused(remote, open).await, "{open}");
        }
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // Through an upstream proxy the name is that proxy's to look up. One on
    // this machine looks it up as this machine does and connects from this
    // machine, so `localhost` on a relay's port is the relay, reached as a
    // local client. One elsewhere reaches the relay only as the other machine
    // it is, and its `localhost` is itself.
    #[tokio::test]
    async fn another_machine_is_refused_a_relay_s_port_through_a_proxy_on_this_machine() {
        let (state, data_dir) = test_proxy_state("sniper-proxy-relay-guard-chain");
        let session = state.session().await;
        let _relay = state
            .own_listeners()
            .guard_capture_listener("0.0.0.0:443".parse().unwrap());
        let remote: IpAddr = "192.0.2.10".parse().unwrap();
        let uri: Uri = "https://localhost/".parse().unwrap();
        for (upstream, refused) in [
            ("http://127.0.0.1:9", true),
            ("socks5h://localhost:9", true),
            ("http://192.0.2.50:8080", false),
        ] {
            session
                .runtime
                .update(crate::runtime::RuntimeSettingsUpdate {
                    upstream_proxy: Some(crate::upstream_proxy::UpstreamProxy {
                        enabled: true,
                        url: upstream.into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .await
                .unwrap();
            assert_eq!(
                remote_client_reaches_relay(&state, &session, remote, &uri).await,
                refused,
                "{upstream}"
            );
        }
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn a_client_on_another_machine_cannot_reach_the_ui_through_the_proxy() {
        // The UI, and a DevTools port of a browser Sniper opened.
        let guarded = [8081, 9222];
        let remote: IpAddr = "192.0.2.10".parse().unwrap();
        let mapped: IpAddr = "::ffff:192.0.2.10".parse().unwrap();
        let local: IpAddr = "127.0.0.1".parse().unwrap();
        for target in [
            "http://127.0.0.1:8081/api/runtime",
            "http://localhost:8081/",
            "http://127.1:8081/",
            "http://0.0.0.0:8081/",
            "http://[::ffff:127.0.0.1]:8081/",
            "http://127.0.0.1:9222/json/version",
            "http://localhost:9222/",
            // A host that does not parse is not let through on the doubt.
            "http://exa_mple..com:8081/",
        ] {
            let uri: Uri = target.parse().unwrap();
            assert!(remote_client_targets(remote, &uri, &guarded), "{target}");
            assert!(remote_client_targets(mapped, &uri, &guarded), "{target}");
            // A browser on this machine, Sniper's own among them, opens the UI
            // through the proxy; that machine reaches the UI directly anyway.
            assert!(!remote_client_targets(local, &uri, &guarded), "{target}");
        }
        // A dev server on this machine stays reachable from a phone.
        let elsewhere: Uri = "http://127.0.0.1:3000/".parse().unwrap();
        assert!(!remote_client_targets(remote, &elsewhere, &guarded));
    }

    #[test]
    fn own_listener_guard_detects_self_targets() {
        let wildcard: SocketAddr = "0.0.0.0:8080".parse().unwrap();
        // Loopback and localhost on the listener port loop back into the proxy.
        assert!(request_targets_own_listener(
            &"http://127.0.0.1:8080/".parse().unwrap(),
            wildcard
        ));
        assert!(request_targets_own_listener(
            &"https://localhost:8080/".parse().unwrap(),
            wildcard
        ));
        // A different port cannot reach this listener, so it is not a loop.
        assert!(!request_targets_own_listener(
            &"http://127.0.0.1:9999/".parse().unwrap(),
            wildcard
        ));
        // An external host on the same port is a legitimate forward target.
        assert!(!request_targets_own_listener(
            &"http://example.com:8080/".parse().unwrap(),
            wildcard
        ));
        assert!(!request_targets_own_listener(
            &"http://93.184.216.34:8080/".parse().unwrap(),
            wildcard
        ));

        // Loopback-only bind: a LAN IP never reaches the listener, so no guard.
        let loopback: SocketAddr = "127.0.0.1:8080".parse().unwrap();
        assert!(request_targets_own_listener(
            &"http://127.0.0.1:8080/".parse().unwrap(),
            loopback
        ));
        assert!(!request_targets_own_listener(
            &"http://93.184.216.34:8080/".parse().unwrap(),
            loopback
        ));
    }

    #[test]
    fn own_listener_guard_reads_hosts_as_the_outbound_client_does() {
        let loopback: SocketAddr = "127.0.0.1:8080".parse().unwrap();
        // reqwest's WHATWG parser reaches 127.0.0.1 through each of these.
        for target in [
            "http://127.1:8080/",
            "http://0:8080/",
            "http://0x7f.0.0.1:8080/",
            "http://2130706433:8080/",
            "http://127.0.0.1.:8080/",
            "http://localhost.:8080/",
            "http://LOCALHOST:8080/",
            "http://[::ffff:127.0.0.1]:8080/",
        ] {
            assert!(
                request_targets_own_listener(&target.parse().unwrap(), loopback),
                "{target}"
            );
        }
        assert!(!request_targets_own_listener(
            &"http://127.1:8081/".parse().unwrap(),
            loopback
        ));
    }

    // The guards look at the server that a host is led to as they do at one that
    // a client names: by the address, and by a name that is this machine.
    #[tokio::test]
    async fn connect_elsewhere_leads_nobody_to_sniper_itself() {
        let (state, data_dir) = test_proxy_state("sniper-led-to-itself");
        state
            .set_active_proxy_addr("127.0.0.1:18080".parse().unwrap())
            .await;
        state
            .set_active_ui_addr("127.0.0.1:18081".parse().unwrap())
            .await;
        state.set_proxy_online(true);
        let _relay = state
            .own_listeners()
            .guard_capture_listener("0.0.0.0:443".parse().unwrap());
        let session = state.session().await;
        let remote: IpAddr = "192.0.2.10".parse().unwrap();
        let uri: Uri = "https://shop.example.com:8443/".parse().unwrap();
        for (server, loops, refused) in [
            ("127.0.0.1:18080", true, true),
            ("localhost:18080", true, true),
            ("127.0.0.1:18081", false, true),
            ("localhost:18081", false, true),
            ("127.0.0.1:443", false, true),
            ("localhost:443", false, true),
            ("127.0.0.1", false, false),
            ("192.0.2.20:18080", false, false),
        ] {
            let entry = crate::upstream_proxy::ConnectElsewhere {
                host: "*.example.com".into(),
                server: server.into(),
            };
            let update = crate::runtime::RuntimeSettingsUpdate {
                connect_elsewhere: Some(vec![entry]),
                ..Default::default()
            };
            session.runtime.update(update).await.unwrap();
            let own = own_proxy_listener_for(&state, &session, &uri).await;
            assert_eq!(own.is_some(), loops, "{server}");
            let is_refused = remote_client_is_refused(&state, &session, remote, &uri).await;
            assert_eq!(is_refused, refused, "{server}");
            // The agent is kept from all of it.
            let request = editable_request("shop.example.com:8443");
            let checked =
                check_agent_target(&state, &session, true, (&request, None), &request).await;
            assert_eq!(checked.is_err(), refused, "{server}");
        }
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn own_listener_guard_resolves_names_that_go_out_directly() {
        let (state, data_dir) = test_proxy_state("sniper-loop-names");
        let session = state.session().await;
        let listener: SocketAddr = "127.0.0.1:8080".parse().unwrap();
        // `localhost` stands in for a name such as `localtest.me` and resolves
        // without a network.
        let looped: Uri = "http://localhost:8080/".parse().unwrap();
        assert!(name_resolves_to_own_listener(&session, &looped, listener).await);
        let other_port: Uri = "http://localhost:8081/".parse().unwrap();
        assert!(!name_resolves_to_own_listener(&session, &other_port, listener).await);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn local_interface_ips_are_enumerable() {
        // Platform enumeration should include at least the loopback interface.
        assert!(!local_interface_ips().is_empty());
    }

    #[test]
    fn connect_host_header_accepts_port_omitted() {
        // iOS/Chrome send `Host: example.com` (no port) on CONNECT; the port
        // lives in the CONNECT target authority. Inherit it instead of rejecting.
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_static("example.com"));

        validate_connect_host_header(&headers, "example.com:443").unwrap();
    }

    #[test]
    fn normalize_request_path_preserves_asterisk_form() {
        assert_eq!(normalize_request_path("*"), "*");
    }

    #[test]
    fn replay_uri_builder_rejects_asterisk_form_request_target() {
        let mut request = editable_request("example.com");
        request.method = "OPTIONS".to_string();
        request.path = "*".to_string();

        let error = build_uri_from_request(&request, None).unwrap_err();

        assert!(error.to_string().contains("star-form request targets"));
    }

    #[test]
    fn proxy_uri_builder_rejects_asterisk_form_request_target() {
        let uri: Uri = "*".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_static("example.com"));

        let error = resolve_absolute_uri(&uri, &headers, "http", None, None).unwrap_err();

        assert!(error.to_string().contains("star-form request targets"));
    }

    #[test]
    fn connect_target_requires_explicit_port() {
        let uri: Uri = "http://example.com".parse().unwrap();
        let error = connect_target(&uri).unwrap_err();

        assert!(error
            .to_string()
            .contains("must be authority-form host:port"));
    }

    #[test]
    fn connect_target_rejects_empty_host_authority_before_upgrade() {
        let uri: Uri = ":80".parse().unwrap();
        let error = connect_target(&uri).unwrap_err();

        assert!(error.to_string().contains("must include a host"));
    }

    #[test]
    fn client_authority_rejects_empty_and_invalid_hosts() {
        for authority in [":80", "[]:443"] {
            let error = parse_client_authority(authority, "test authority").unwrap_err();
            assert!(
                error.to_string().contains("must include a host"),
                "{authority} should be rejected as empty host"
            );
        }

        for authority in ["example.com:", "example.com:70000"] {
            assert!(
                parse_client_authority(authority, "test authority").is_err(),
                "{authority} should be rejected as invalid authority"
            );
        }
    }

    #[test]
    fn connect_target_rejects_absolute_form_with_path() {
        let uri: Uri = "http://example.com:443/ignored".parse().unwrap();
        let error = connect_target(&uri).unwrap_err();

        assert!(error
            .to_string()
            .contains("must be authority-form host:port"));
    }

    #[test]
    fn absolute_form_inside_connect_must_match_tunnel_authority() {
        let uri: Uri = "https://other.example/private".parse().unwrap();
        let headers = HeaderMap::new();
        let error = resolve_absolute_uri(&uri, &headers, "https", Some("origin.example:443"), None)
            .unwrap_err();

        assert!(error
            .to_string()
            .contains("does not match CONNECT tunnel authority"));
    }

    #[test]
    fn absolute_form_inside_connect_accepts_default_port_match() {
        let uri: Uri = "https://origin.example/private".parse().unwrap();
        let headers = HeaderMap::new();
        let resolved =
            resolve_absolute_uri(&uri, &headers, "https", Some("origin.example:443"), None)
                .unwrap();

        assert_eq!(resolved, uri);
    }

    #[test]
    fn absolute_form_inside_connect_accepts_ipv6_authority_match() {
        let uri: Uri = "https://[::1]/private".parse().unwrap();
        let headers = HeaderMap::new();
        let resolved =
            resolve_absolute_uri(&uri, &headers, "https", Some("[::1]:443"), None).unwrap();

        assert_eq!(resolved, uri);
    }

    #[test]
    fn origin_form_inside_connect_goes_where_the_tunnel_does() {
        let uri: Uri = "/private".parse().unwrap();
        for host in ["other.example", "origin.example:8443", "origin.example"] {
            let mut headers = HeaderMap::new();
            headers.insert(HOST, HeaderValue::from_static(host));
            let resolved =
                resolve_absolute_uri(&uri, &headers, "https", Some("origin.example:443"), None)
                    .unwrap();
            assert_eq!(resolved.to_string(), "https://origin.example:443/private");
        }
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_static("a@origin.example"));
        validate_forwardable_host_headers(&headers).unwrap_err();
    }

    #[test]
    fn origin_form_inside_connect_accepts_matching_host_default_port() {
        let uri: Uri = "/private".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_static("origin.example"));
        let resolved =
            resolve_absolute_uri(&uri, &headers, "https", Some("origin.example:443"), None)
                .unwrap();

        assert_eq!(resolved.to_string(), "https://origin.example:443/private");
    }

    #[test]
    fn websocket_origin_form_inside_connect_goes_where_the_tunnel_does() {
        let uri: Uri = "/socket".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_static("other.example"));
        headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
        headers.insert(CONNECTION, HeaderValue::from_static("Upgrade"));
        headers.insert(
            SEC_WEBSOCKET_KEY,
            HeaderValue::from_static("dGhlIHNhbXBsZSBub25jZQ=="),
        );
        headers.insert(SEC_WEBSOCKET_VERSION, HeaderValue::from_static("13"));

        assert!(websocket_upgrade_validation_error(&Method::GET, &headers).is_none());
        let resolved =
            resolve_absolute_uri(&uri, &headers, "https", Some("origin.example:443"), None)
                .unwrap();
        assert_eq!(resolved.to_string(), "https://origin.example:443/socket");
    }

    #[test]
    fn absolute_form_inside_connect_rejects_scheme_mismatch() {
        let uri: Uri = "http://origin.example:443/private".parse().unwrap();
        let headers = HeaderMap::new();
        let error = resolve_absolute_uri(&uri, &headers, "https", Some("origin.example:443"), None)
            .unwrap_err();

        assert!(error
            .to_string()
            .contains("scheme does not match CONNECT tunnel scheme"));
    }

    #[test]
    fn websocket_upgrade_accepts_split_connection_headers() {
        let mut headers = HeaderMap::new();
        headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
        headers.append(CONNECTION, HeaderValue::from_static("keep-alive"));
        headers.append(CONNECTION, HeaderValue::from_static("Upgrade"));

        assert!(is_websocket_upgrade_headers(&headers));
    }

    #[test]
    fn websocket_upgrade_accepts_upgrade_token_lists() {
        let mut headers = HeaderMap::new();
        headers.insert(UPGRADE, HeaderValue::from_static("h2c, websocket"));
        headers.insert(CONNECTION, HeaderValue::from_static("keep-alive, Upgrade"));

        assert!(is_websocket_upgrade_headers(&headers));
    }

    #[test]
    fn websocket_upgrade_note_reflects_capture_setting() {
        assert_eq!(
            websocket_upgrade_transaction_note(true),
            "WebSocket upgrade proxied and mirrored into WebSockets history."
        );
        assert_eq!(
            websocket_upgrade_transaction_note(false),
            "WebSocket upgrade proxied; WebSocket capture is disabled."
        );
    }

    #[test]
    fn websocket_upgrade_validation_accepts_valid_handshake() {
        let mut headers = HeaderMap::new();
        headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
        headers.insert(CONNECTION, HeaderValue::from_static("Upgrade"));
        headers.insert(
            SEC_WEBSOCKET_KEY,
            HeaderValue::from_static("dGhlIHNhbXBsZSBub25jZQ=="),
        );
        headers.insert(SEC_WEBSOCKET_VERSION, HeaderValue::from_static("13"));

        assert_eq!(
            websocket_upgrade_validation_error(&Method::GET, &headers),
            None
        );
    }

    #[test]
    fn websocket_upgrade_validation_rejects_non_get_before_upstream_dial() {
        let mut headers = HeaderMap::new();
        headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
        headers.insert(CONNECTION, HeaderValue::from_static("Upgrade"));
        headers.insert(
            SEC_WEBSOCKET_KEY,
            HeaderValue::from_static("dGhlIHNhbXBsZSBub25jZQ=="),
        );
        headers.insert(SEC_WEBSOCKET_VERSION, HeaderValue::from_static("13"));

        assert_eq!(
            websocket_upgrade_validation_error(&Method::POST, &headers),
            Some("WebSocket upgrade requests must use GET")
        );
    }

    #[test]
    fn websocket_upgrade_validation_rejects_missing_client_key_before_upstream_dial() {
        let mut headers = HeaderMap::new();
        headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
        headers.insert(CONNECTION, HeaderValue::from_static("Upgrade"));
        headers.insert(SEC_WEBSOCKET_VERSION, HeaderValue::from_static("13"));

        assert_eq!(
            websocket_upgrade_validation_error(&Method::GET, &headers),
            Some("missing or invalid Sec-WebSocket-Key")
        );
    }

    #[test]
    fn websocket_upgrade_validation_rejects_duplicate_key_or_version() {
        let mut headers = HeaderMap::new();
        headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
        headers.insert(CONNECTION, HeaderValue::from_static("Upgrade"));
        headers.append(
            SEC_WEBSOCKET_KEY,
            HeaderValue::from_static("dGhlIHNhbXBsZSBub25jZQ=="),
        );
        headers.append(
            SEC_WEBSOCKET_KEY,
            HeaderValue::from_static("AAAAAAAAAAAAAAAAAAAAAA=="),
        );
        headers.insert(SEC_WEBSOCKET_VERSION, HeaderValue::from_static("13"));

        assert_eq!(
            websocket_upgrade_validation_error(&Method::GET, &headers),
            Some("missing or invalid Sec-WebSocket-Key")
        );

        headers.remove(SEC_WEBSOCKET_KEY);
        headers.insert(
            SEC_WEBSOCKET_KEY,
            HeaderValue::from_static("dGhlIHNhbXBsZSBub25jZQ=="),
        );
        headers.append(SEC_WEBSOCKET_VERSION, HeaderValue::from_static("13"));

        assert_eq!(
            websocket_upgrade_validation_error(&Method::GET, &headers),
            Some("unsupported Sec-WebSocket-Version")
        );
    }

    #[test]
    fn websocket_upgrade_validation_rejects_body_framing_before_collecting_body() {
        let mut headers = HeaderMap::new();
        headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
        headers.insert(CONNECTION, HeaderValue::from_static("Upgrade"));
        headers.insert(
            SEC_WEBSOCKET_KEY,
            HeaderValue::from_static("dGhlIHNhbXBsZSBub25jZQ=="),
        );
        headers.insert(SEC_WEBSOCKET_VERSION, HeaderValue::from_static("13"));
        headers.insert(CONTENT_LENGTH, HeaderValue::from_static("1"));

        assert_eq!(
            websocket_upgrade_validation_error(&Method::GET, &headers),
            Some("WebSocket upgrade requests must not include a request body")
        );

        headers.remove(CONTENT_LENGTH);
        headers.insert(TRANSFER_ENCODING, HeaderValue::from_static("chunked"));
        assert_eq!(
            websocket_upgrade_validation_error(&Method::GET, &headers),
            Some("WebSocket upgrade requests must not include a request body")
        );
    }

    #[test]
    fn websocket_upgrade_validation_rejects_edited_non_get_request() {
        let mut request = editable_request("upstream.example");
        request.method = "POST".to_string();
        request.headers.extend([
            record("Connection", "Upgrade"),
            record("Upgrade", "websocket"),
            record("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
            record("Sec-WebSocket-Version", "13"),
        ]);
        let headers = header_map_from_records(&request.headers);

        assert_eq!(
            websocket_upgrade_validation_error_for_editable(&request, &headers),
            Some("WebSocket upgrade requests must use GET")
        );
    }

    #[test]
    fn websocket_upgrade_validation_rejects_edited_body_without_framing_headers() {
        let mut request = editable_request("upstream.example");
        request.headers.extend([
            record("Connection", "Upgrade"),
            record("Upgrade", "websocket"),
            record("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
            record("Sec-WebSocket-Version", "13"),
        ]);
        request.body = "SHOULD_NOT_FORWARD".to_string();
        let headers = header_map_from_records(&request.headers);

        assert_eq!(
            websocket_upgrade_validation_error_for_editable(&request, &headers),
            Some("WebSocket upgrade requests must not include a request body")
        );
    }

    #[tokio::test]
    async fn a_refused_upgrade_keeps_what_came_of_a_body_that_was_cut() {
        for (header, sent, closes, why) in [
            (
                ("content-length", "9"),
                "part",
                true,
                "closed the connection",
            ),
            (
                ("content-length", "9"),
                "part",
                false,
                "did not send the rest",
            ),
            (("content-length", "x"), "", true, "invalid Content-Length"),
            (
                ("transfer-encoding", "chunked"),
                "4\r\npart\r\nz\r\n",
                true,
                "chunk size",
            ),
            (("content-length", "99999999999"), "", true, "exceeds"),
            (
                ("connection", "close"),
                "part",
                false,
                "did not send the rest",
            ),
        ] {
            let (mut server, client) = tokio::io::duplex(1024);
            tokio::io::AsyncWriteExt::write_all(&mut server, sent.as_bytes())
                .await
                .unwrap();
            let _open = (!closes).then_some(server);
            let headers = header_map_from_records(&[record(header.0, header.1)]);
            let (body, cut) =
                read_refused_upgrade_body(client, &headers, Duration::from_millis(100)).await;
            let expected = if sent.is_empty() { "" } else { "part" };
            assert_eq!(body, expected, "{why}");
            let cut = format!("{:#}", cut.expect(why));
            assert!(cut.contains(why), "{cut}");
        }
    }

    // The certificate is checked unless the session accepts invalid ones.
    #[tokio::test]
    async fn an_upstream_websocket_opens_over_tls() {
        let (state, data_dir) = test_proxy_state("sniper-proxy-ws-tls");
        let acceptor = state
            .certificates
            .tls_acceptor_for_host("127.0.0.1")
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let request = EditableRequest {
            headers: vec![record("Host", "example.com")],
            ..editable_request(&listener.local_addr().unwrap().to_string())
        };
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let Ok(stream) = acceptor.accept(stream).await else {
                    continue;
                };
                let mut websocket = tokio_tungstenite::accept_async(stream).await.unwrap();
                websocket.send("over TLS".into()).await.unwrap();
                // More than the library takes in one frame by itself.
                let _ = websocket.send(vec![7; 17 << 20].into()).await;
            }
        });

        let direct = Default::default();
        let mut handshake = request.headers.clone();
        as_written::settle_upgrade(&mut handshake, "");
        let came = HeaderMap::new();
        let Err(UpstreamWebSocketConnectError::Unreadable(refused, _)) =
            connect_upstream_websocket(&request, (&handshake, &[]), &came, false, &direct, None)
                .await
        else {
            panic!("the certificate is taken");
        };
        assert_eq!(
            format!("{refused:#}"),
            "TLS handshake failed: invalid peer certificate: UnknownIssuer"
        );
        let Ok(connected) =
            connect_upstream_websocket(&request, (&handshake, &[]), &came, true, &direct, None)
                .await
        else {
            panic!("the WebSocket does not open");
        };
        let mut websocket = connected.websocket().await;
        assert_eq!(
            websocket.next().await.unwrap().unwrap(),
            WebSocketMessage::text("over TLS")
        );
        assert_eq!(websocket.next().await.unwrap().unwrap().len(), 17 << 20);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn what_a_server_says_behind_its_101() {
        fn heard(read: &[u8], size: usize) -> Spoken {
            let (mut said, mut came) = (Spoken::default(), Vec::new());
            for part in read.chunks(size) {
                came.extend_from_slice(part);
                said.hear(&mut came);
            }
            said
        }
        // The frames, the messages, whether the first is whole, and the close.
        let table: [(&[u8], &str, bool, Option<&str>); 13] = [
            (b"", "", false, None),
            (b"\x81\x05hello", "hello", true, None),
            (b"\x81\x05hel", "hel", false, None),
            (b"\x81", "", false, None),
            (b"\x81\x02hi\x81\x02ho", "hi\n\x1eho", true, None),
            // One that the second cut is none.
            (b"\x81\x02hi\x81\x02ho\x81\x02h", "hi\n\x1eho", true, None),
            (b"\x81\x02hi\x01\x02ho", "hi", true, None),
            (
                b"\x81\x02hi\x89\x00\x01\x01h\x89\x00\x80\x01o\x88\x00",
                "hi\n\x1eho",
                true,
                Some(""),
            ),
            // In two parts, with a ping between them.
            (b"\x01\x02he\x89\x01x\x80\x03llo", "hello", true, None),
            (b"\x88\x06\x11\x31wait", "", false, Some(": 4401 wait")),
            (b"\x88\x00", "", false, Some("")),
            (b"\x81\x02no\x88\x02\x03\xf0", "no", true, Some(": 1008")),
            // A length that no memory has.
            (
                b"\x82\x7f\xff\xff\xff\xff\xff\xff\xff\xffab",
                "ab",
                false,
                None,
            ),
        ];
        for (read, message, is_whole, hung_up) in table {
            // At once, and byte by byte.
            for size in [read.len().max(1), 1] {
                let said = heard(read, size);
                assert_eq!(said.messages(), message.as_bytes(), "{read:x?}");
                assert_eq!(said.is_over && !said.is_cut, is_whole, "{read:x?}");
                assert_eq!(said.hung_up.as_deref(), hung_up, "{read:x?}");
            }
        }
        // As much of a long one is kept, however the network parts it, and what comes
        // behind it is heard.
        let long = vec![b'x'; 3 * MOST_HEARD];
        let length = (long.len() as u64).to_be_bytes();
        let read = [&b"\x81\x7f"[..], &length, &long, b"\x88\x02\x11\x33"].concat();
        for size in [70_001, 1_000_003, read.len()] {
            let said = heard(&read, size);
            assert_eq!(said.messages().len(), MOST_HEARD, "{size}");
            assert!(said.is_over && said.is_cut, "{size}");
            assert_eq!(said.hung_up.as_deref(), Some(": 4403"), "{size}");
            // Behind a short one it is left out, and so is all that follows.
            let said = heard(&[b"\x81\x02hi", &*read, b"\x81\x02ho"].concat(), size);
            assert_eq!(
                (said.messages(), said.is_cut),
                (&b"hi"[..], false),
                "{size}"
            );
        }
    }

    #[test]
    fn websocket_text_preview_does_not_split_utf8_codepoint() {
        let frame = capture_websocket_frame(
            0,
            WebSocketFrameDirection::ClientToServer,
            &WebSocketMessage::Text("éx".into()),
            1,
        )
        .expect("text frame should capture");

        assert_eq!(frame.body_preview, "");
        assert!(frame.preview_truncated);

        let frame = capture_websocket_frame(
            0,
            WebSocketFrameDirection::ClientToServer,
            &WebSocketMessage::Text("éx".into()),
            2,
        )
        .expect("text frame should capture");

        assert_eq!(frame.body_preview, "é");
        assert!(frame.preview_truncated);
    }

    // A close frame showed 0 bytes until a restart, and then the length of the
    // words the list has for it.
    #[tokio::test]
    async fn a_close_frame_keeps_its_size_over_a_restart() {
        let close = |frame| {
            capture_websocket_frame(
                0,
                WebSocketFrameDirection::ClientToServer,
                &WebSocketMessage::Close(frame),
                usize::MAX,
            )
            .expect("close frame should capture")
        };
        let frames = vec![
            close(None),
            close(Some(tokio_tungstenite::tungstenite::protocol::CloseFrame {
                code: 1000.into(),
                reason: "bye".into(),
            })),
        ];
        let sizes = |frames: &[WebSocketFrameRecord]| -> Vec<usize> {
            frames.iter().map(|frame| frame.body_size).collect()
        };
        assert_eq!(sizes(&frames), [0, 5]);

        let id = Uuid::new_v4();
        let restored = crate::websocket::WebSocketStore::from_sessions(
            4,
            16,
            vec![WebSocketSessionRecord {
                id,
                sequence: 0,
                started_at: Utc::now(),
                closed_at: Some(Utc::now()),
                duration_ms: Some(1),
                scheme: "ws".to_string(),
                host: "example.com".to_string(),
                path: "/".to_string(),
                status: Some(101),
                request: MessageRecord::from_headers_and_body(&HeaderMap::new(), b"", 1024),
                response: None,
                frames,
                notes: Vec::new(),
            }],
        );
        assert_eq!(sizes(&restored.get(id).await.unwrap().frames), [0, 5]);
    }

    #[test]
    fn websocket_text_preview_is_capped_below_http_preview_limit() {
        let text = "x".repeat(WEBSOCKET_CAPTURE_PREVIEW_BYTES + 1);
        let frame = capture_websocket_frame(
            0,
            WebSocketFrameDirection::ClientToServer,
            &WebSocketMessage::Text(text.into()),
            usize::MAX,
        )
        .expect("text frame should capture");

        assert_eq!(frame.body_preview.len(), WEBSOCKET_CAPTURE_PREVIEW_BYTES);
        assert_eq!(frame.body_size, WEBSOCKET_CAPTURE_PREVIEW_BYTES + 1);
        assert!(frame.preview_truncated);
    }

    #[test]
    fn replay_exchange_rejects_invalid_header_records() {
        let mut request = editable_request("origin.example:443");
        request.headers.push(record("X-Token", "abc\ndef"));

        let error = build_replay_exchange_request(&request, None).unwrap_err();

        assert!(error
            .to_string()
            .contains("invalid request header value for X-Token"));
    }

    #[test]
    fn replay_exchange_revalidates_request_authority_after_rewrite() {
        let mut request = editable_request("origin.example:443");
        request.host = "user@127.0.0.1:8080".to_string();

        let error = build_replay_exchange_request(&request, None).unwrap_err();

        assert!(error.to_string().contains("invalid request host"));
    }

    #[test]
    fn replay_target_override_preserves_request_authority() {
        let request = editable_request("origin.example:443");
        let target = RequestTargetOverride {
            scheme: "https".to_string(),
            host: "target.example".to_string(),
            port: "9443".to_string(),
        };

        let rewritten = build_replay_exchange_request(&request, Some(&target)).unwrap();

        assert_eq!(rewritten.host, "origin.example:443");
        assert_eq!(rewritten.headers[0].value, "origin.example:443");
    }

    #[test]
    fn replay_target_override_accepts_ipv6_target_host() {
        let request = editable_request("origin.example:443");
        let target = RequestTargetOverride {
            scheme: "https".to_string(),
            host: "::1".to_string(),
            port: "9443".to_string(),
        };

        let rewritten = build_replay_exchange_request(&request, Some(&target)).unwrap();

        assert_eq!(rewritten.host, "origin.example:443");
        assert_eq!(rewritten.headers[0].value, "origin.example:443");
    }

    // A Host header test: the server is the target's, the name it reads is not.
    #[tokio::test]
    async fn a_request_whose_host_is_an_address_reaches_another_target() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let received = tokio::spawn(async move {
            let mut received = Vec::new();
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0u8; 4096];
                let read = tokio::io::AsyncReadExt::read(&mut socket, &mut buffer)
                    .await
                    .unwrap();
                received.push(String::from_utf8_lossy(&buffer[..read]).into_owned());
                let answer = b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
                tokio::io::AsyncWriteExt::write_all(&mut socket, answer)
                    .await
                    .unwrap();
            }
            received
        });
        let (state, data_dir) = test_proxy_state("host-is-an-address");
        for host in ["192.0.2.1", "[2001:db8::1]:8443"] {
            let mut request = editable_request(host);
            request.scheme = "http".to_string();
            let target = RequestTargetOverride {
                scheme: "http".to_string(),
                host: "localhost".to_string(),
                port: port.to_string(),
            };
            let record =
                super::send_replay_request(state.clone(), request, Some(target), None, None)
                    .await
                    .unwrap();
            assert_eq!(
                (record.status, record.host),
                (Some(200), format!("localhost:{port}"))
            );
        }
        let received = received.await.unwrap();
        assert!(
            received[0].contains("\r\nHost: 192.0.2.1\r\n"),
            "{received:?}"
        );
        assert!(
            received[1].contains("\r\nHost: [2001:db8::1]:8443\r\n"),
            "{received:?}"
        );
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // The row is what the request is sent again from.
    #[tokio::test]
    async fn a_send_that_is_stopped_leaves_a_row_of_the_place_it_went_to() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = RequestTargetOverride {
            scheme: "http".to_string(),
            host: "127.0.0.1".to_string(),
            port: listener.local_addr().unwrap().port().to_string(),
        };
        let place = format!("127.0.0.1:{}", target.port);
        let (state, data_dir) = test_proxy_state("stopped-send-place");
        let mut request = editable_request("shop.example.com");
        request.scheme = "http".to_string();
        let send = super::send_replay_request(state.clone(), request, Some(target), None, None);
        // The server has the request and never answers.
        tokio::select! {
            _ = send => panic!("nothing answers"),
            taken = async {
                let (mut socket, _) = listener.accept().await.unwrap();
                tokio::io::AsyncReadExt::read(&mut socket, &mut [0u8; 4096]).await.unwrap()
            } => assert!(taken > 0),
        }
        let store = &state.session().await.store;
        let deadline = Instant::now() + Duration::from_secs(10);
        let row = loop {
            if let Some(row) = store.snapshot(None).await.into_iter().next() {
                break row;
            }
            assert!(Instant::now() < deadline, "no row");
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert_eq!((row.status, row.host.as_str()), (None, place.as_str()));
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // Nothing else ends it before the last save: it runs in the API's own task.
    #[tokio::test]
    async fn a_send_that_a_shutdown_cuts_leaves_a_row() {
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (state, data_dir) = test_proxy_state("send-cut-by-shutdown");
        let mut request = editable_request(&listener.local_addr().unwrap().to_string());
        request.scheme = "http".to_string();
        let sending = state.clone();
        let send = tokio::spawn(async move {
            super::send_replay_request(sending, request, None, None, None).await
        });
        // The server has the request and never answers.
        let (mut socket, _) = listener.accept().await.unwrap();
        let taken = tokio::io::AsyncReadExt::read(&mut socket, &mut [0u8; 4096]).await;
        assert!(taken.unwrap() > 0);

        drain_proxy_connections(Duration::from_secs(1)).await;

        let rows = state.session().await.store.snapshot(None).await;
        let kept: Vec<_> = rows
            .iter()
            .map(|row| (row.status, &row.notes[..]))
            .collect();
        let [(None, [.., note])] = kept[..] else {
            panic!("not the one row: {kept:?}");
        };
        assert_eq!(note, SEND_STOPPED_BEFORE_ANSWER_NOTE);
        assert!(send.await.unwrap().is_err());
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn replay_target_override_allows_equivalent_ip_literal_request_host() {
        let request = editable_request("127.0.0.1:443");
        let target = RequestTargetOverride {
            scheme: "https".to_string(),
            host: "127.0.0.1".to_string(),
            port: "443".to_string(),
        };

        build_replay_client(
            false,
            &Default::default(),
            &request,
            Some(&target),
            None,
            REPLAY_TIMEOUTS,
            None,
            None,
        )
        .expect("equivalent target override should be treated as a no-op");
    }

    #[test]
    fn replay_target_override_uses_port_embedded_in_target_host() {
        let request = editable_request("origin.example:443");
        let target = RequestTargetOverride {
            scheme: "https".to_string(),
            host: "target.example:9443".to_string(),
            port: String::new(),
        };

        let rewritten = build_replay_exchange_request(&request, Some(&target)).unwrap();

        assert_eq!(rewritten.host, "origin.example:443");
        assert_eq!(rewritten.headers[0].value, "origin.example:443");
    }

    #[test]
    fn replay_outbound_uri_authority_omits_logical_port_for_target_override() {
        let request = editable_request("origin.example:8443");
        let target = RequestTargetOverride {
            scheme: "https".to_string(),
            host: "127.0.0.1".to_string(),
            port: "9443".to_string(),
        };

        let authority = build_replay_outbound_uri_authority(&request, Some(&target)).unwrap();

        assert_eq!(authority.as_deref(), Some("origin.example"));
    }

    #[test]
    fn replay_target_override_injects_original_host_when_missing() {
        let headers = HeaderMap::new();
        let host_override =
            replay_host_override(&headers, Some("origin.example"), "origin.example:8080")
                .expect("target override should synthesize original Host");

        assert_eq!(host_override, "origin.example:8080");
    }

    #[test]
    fn replay_target_override_keeps_explicit_host_header() {
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_static("signed.example:9443"));

        let host_override =
            replay_host_override(&headers, Some("origin.example"), "origin.example:8080")
                .expect("explicit Host should be preserved");

        assert_eq!(host_override, "signed.example:9443");
    }

    #[test]
    fn replay_outbound_uri_authority_ignores_equivalent_target_override() {
        let request = editable_request("origin.example:8443");
        let target = RequestTargetOverride {
            scheme: "https".to_string(),
            host: "origin.example".to_string(),
            port: "8443".to_string(),
        };

        let authority = build_replay_outbound_uri_authority(&request, Some(&target)).unwrap();

        assert_eq!(authority, None);
    }

    #[test]
    fn replay_outbound_uri_authority_names_the_target_for_an_address() {
        let request = editable_request("192.0.2.1:8443");
        let target = RequestTargetOverride {
            scheme: "https".to_string(),
            host: "::1".to_string(),
            port: "9443".to_string(),
        };

        let authority = build_replay_outbound_uri_authority(&request, Some(&target)).unwrap();

        assert_eq!(authority.as_deref(), Some("[::1]:9443"));
    }

    #[test]
    fn merges_multiple_cookie_headers_into_one() {
        let records = vec![
            record("cookie", "ssoLogin_pc_kr=null"),
            record("cookie", "ssoLogin_pc_en=null"),
            record("cookie", "DFPKO_JSESSIONID=abc123"),
            record("cookie", "uid=42"),
        ];
        let map = header_map_from_records(&records);
        assert_eq!(map.get_all(COOKIE).iter().count(), 1);
        let merged = map.get(COOKIE).unwrap().to_str().unwrap();
        assert_eq!(
            merged,
            "ssoLogin_pc_kr=null; ssoLogin_pc_en=null; DFPKO_JSESSIONID=abc123; uid=42"
        );
    }

    #[test]
    fn preserves_other_repeated_headers() {
        let records = vec![
            record("accept", "text/html"),
            record("accept-encoding", "gzip"),
            record("accept-encoding", "deflate"),
        ];
        let map = header_map_from_records(&records);
        assert_eq!(map.get_all("accept-encoding").iter().count(), 2);
        assert_eq!(map.get("accept").unwrap(), "text/html");
    }

    #[test]
    fn skips_empty_cookie_values() {
        let records = vec![
            record("cookie", "a=1"),
            record("cookie", "   "),
            record("cookie", ""),
            record("cookie", "b=2"),
        ];
        let map = header_map_from_records(&records);
        assert_eq!(map.get(COOKIE).unwrap(), "a=1; b=2");
    }

    #[test]
    fn handles_request_without_cookies() {
        let records = vec![record("user-agent", "test")];
        let map = header_map_from_records(&records);
        assert!(map.get(COOKIE).is_none());
        assert_eq!(map.get("user-agent").unwrap(), "test");
    }

    #[test]
    fn strip_hop_by_hop_headers_reads_all_connection_values() {
        let mut headers = HeaderMap::new();
        headers.append(CONNECTION, HeaderValue::from_static("keep-alive"));
        headers.append(CONNECTION, HeaderValue::from_static("X-Hop"));
        headers.insert("x-hop", HeaderValue::from_static("leaks"));

        strip_hop_by_hop_headers(&mut headers);

        assert!(!headers.contains_key("x-hop"));
        assert!(!headers.contains_key(CONNECTION));
    }

    #[tokio::test]
    async fn head_synthetic_error_response_has_empty_wire_and_capture_body() {
        let (state, data_dir) = test_proxy_state("sniper-head-synthetic-response");

        let (response, capture) = synthetic_error_response_for_method(
            StatusCode::BAD_REQUEST,
            "invalid host",
            &state,
            "HEAD",
        );

        assert_eq!(capture.body_size, 0);
        assert!(capture.body_preview.is_empty());
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert!(body.is_empty());

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn dropped_head_transaction_has_empty_wire_and_capture_body() {
        let (state, data_dir) = test_proxy_state("sniper-head-dropped-response");
        let request = EditableRequest {
            scheme: "http".to_string(),
            host: "example.com".to_string(),
            method: "HEAD".to_string(),
            path: "/".to_string(),
            headers: vec![record("Host", "example.com")],
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };

        let dropped = build_dropped_transaction(
            state.as_ref(),
            request,
            Utc::now(),
            Instant::now(),
            "Request dropped in intercept.",
            Some(Version::HTTP_11),
        );

        let response_capture = dropped.record.response.as_ref().unwrap();
        assert_eq!(response_capture.body_size, 0);
        assert!(response_capture.body_preview.is_empty());
        let body = dropped
            .response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        assert!(body.is_empty());

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn http_special_host_head_exchange_records_empty_response_body() {
        let (state, data_dir) = test_proxy_state("sniper-http-special-host-head");
        let session = state.session().await;
        session
            .runtime
            .set_upstream_peer_capture_config(true, Some(1))
            .await;
        let request = EditableRequest {
            scheme: "http".to_string(),
            host: "sniper".to_string(),
            method: "HEAD".to_string(),
            path: "/".to_string(),
            headers: vec![record("Host", "sniper")],
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };

        let exchange = execute_http_exchange(
            state.clone(),
            session,
            &build_client(Uuid::new_v4(), false, &Default::default()).unwrap(),
            request,
            Utc::now(),
            Instant::now(),
            Vec::new(),
            false,
            None,
            Some(Version::HTTP_11),
            None,
            None,
            None,
            SocketPeerCapture::ForwardedHttp(
                crate::upstream_proxy::UpstreamProxy::default().route_snapshot(),
            ),
            None,
            UsedIn::Proxy,
            None,
            None,
            None,
            None,
        )
        .await;

        assert!(exchange.record.observed_socket_peer.is_none());
        assert_eq!(
            exchange
                .record
                .response
                .as_ref()
                .map(|response| response.body_size),
            Some(0)
        );
        let response = match exchange.response {
            Ok(response) => response,
            Err(error) => panic!("special-host exchange failed: {}", error.message),
        };
        assert!(response.body.is_empty());

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn rebuild_response_preserves_head_content_length_and_removes_wire_body() {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_LENGTH, HeaderValue::from_static("1234"));

        let response = rebuild_response(
            headers,
            StatusCode::OK,
            Bytes::from_static(b"hidden"),
            "HEAD",
        );

        assert_eq!(response.headers().get(CONTENT_LENGTH).unwrap(), "1234");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn rebuild_response_preserves_not_modified_content_length_and_removes_wire_body() {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_LENGTH, HeaderValue::from_static("55"));

        let response = rebuild_response(
            headers,
            StatusCode::NOT_MODIFIED,
            Bytes::from_static(b"not-on-the-wire"),
            "GET",
        );

        assert_eq!(response.headers().get(CONTENT_LENGTH).unwrap(), "55");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn rebuild_response_removes_reset_content_body_and_framing() {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_LENGTH, HeaderValue::from_static("7"));

        let response = rebuild_response(
            headers,
            StatusCode::RESET_CONTENT,
            Bytes::from_static(b"illegal"),
            "GET",
        );

        assert!(!response.headers().contains_key(CONTENT_LENGTH));
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn rebuild_streaming_response_removes_reset_content_framing() {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_LENGTH, HeaderValue::from_static("7"));

        let response = rebuild_streaming_response(
            headers,
            StatusCode::RESET_CONTENT,
            Body::from("illegal"),
            Some(7),
            "GET",
        );

        assert!(!response.headers().contains_key(CONTENT_LENGTH));
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert!(body.is_empty());
    }

    #[test]
    fn rebuild_response_removes_content_length_from_switching_protocols() {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_LENGTH, HeaderValue::from_static("0"));

        let response = rebuild_response(
            headers,
            StatusCode::SWITCHING_PROTOCOLS,
            Bytes::new(),
            "GET",
        );

        assert!(!response.headers().contains_key(CONTENT_LENGTH));
    }

    #[test]
    fn websocket_extension_header_is_not_forwarded_or_reflected() {
        let mut request_headers = HeaderMap::new();
        request_headers.insert(
            SEC_WEBSOCKET_KEY,
            HeaderValue::from_static("dGhlIHNhbXBsZSBub25jZQ=="),
        );
        let mut upstream_headers = HeaderMap::new();
        upstream_headers.insert(
            SEC_WEBSOCKET_EXTENSIONS,
            HeaderValue::from_static("permessage-deflate"),
        );

        let response_headers =
            build_websocket_client_response_headers(&request_headers, upstream_headers).unwrap();

        assert!(!response_headers.contains_key(SEC_WEBSOCKET_EXTENSIONS));
        assert!(response_headers.contains_key(SEC_WEBSOCKET_ACCEPT));
    }

    #[test]
    fn websocket_response_uses_original_client_key_for_accept() {
        let mut client_headers = HeaderMap::new();
        client_headers.insert(
            SEC_WEBSOCKET_KEY,
            HeaderValue::from_static("dGhlIHNhbXBsZSBub25jZQ=="),
        );
        let mut rewritten_headers = HeaderMap::new();
        rewritten_headers.insert(
            SEC_WEBSOCKET_KEY,
            HeaderValue::from_static("AAAAAAAAAAAAAAAAAAAAAA=="),
        );

        let response_headers =
            build_websocket_client_response_headers(&client_headers, HeaderMap::new()).unwrap();

        assert_ne!(
            response_headers.get(SEC_WEBSOCKET_ACCEPT).unwrap(),
            &HeaderValue::from_str(&derive_accept_key(
                single_header_value(&rewritten_headers, SEC_WEBSOCKET_KEY)
                    .unwrap()
                    .as_bytes()
            ))
            .unwrap()
        );
        assert_eq!(
            response_headers.get(SEC_WEBSOCKET_ACCEPT).unwrap(),
            &HeaderValue::from_str(&derive_accept_key(
                single_header_value(&client_headers, SEC_WEBSOCKET_KEY)
                    .unwrap()
                    .as_bytes()
            ))
            .unwrap()
        );
    }

    #[test]
    fn websocket_response_validation_rejects_mutated_accept_header() {
        let mut request_headers = HeaderMap::new();
        request_headers.insert(
            SEC_WEBSOCKET_KEY,
            HeaderValue::from_static("dGhlIHNhbXBsZSBub25jZQ=="),
        );
        let mut response_headers =
            build_websocket_client_response_headers(&request_headers, HeaderMap::new()).unwrap();
        response_headers.insert(SEC_WEBSOCKET_ACCEPT, HeaderValue::from_static("bad"));

        assert_eq!(
            websocket_response_validation_error(
                &request_headers,
                &HeaderMap::new(),
                &response_headers
            ),
            Some("invalid Sec-WebSocket-Accept")
        );
    }

    #[test]
    fn websocket_response_validation_rejects_extensions_added_after_sanitization() {
        let mut request_headers = HeaderMap::new();
        request_headers.insert(
            SEC_WEBSOCKET_KEY,
            HeaderValue::from_static("dGhlIHNhbXBsZSBub25jZQ=="),
        );
        let mut response_headers =
            build_websocket_client_response_headers(&request_headers, HeaderMap::new()).unwrap();
        response_headers.insert(
            SEC_WEBSOCKET_EXTENSIONS,
            HeaderValue::from_static("permessage-deflate"),
        );

        assert_eq!(
            websocket_response_validation_error(
                &request_headers,
                &HeaderMap::new(),
                &response_headers
            ),
            Some("WebSocket extensions must not be negotiated by match/replace")
        );
    }

    #[test]
    fn websocket_response_validation_rejects_unoffered_protocol() {
        let mut request_headers = HeaderMap::new();
        request_headers.insert(
            SEC_WEBSOCKET_KEY,
            HeaderValue::from_static("dGhlIHNhbXBsZSBub25jZQ=="),
        );
        request_headers.insert(
            SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("chat, superchat"),
        );
        let mut response_headers =
            build_websocket_client_response_headers(&request_headers, HeaderMap::new()).unwrap();
        response_headers.insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("other"));

        assert_eq!(
            websocket_response_validation_error(
                &request_headers,
                &HeaderMap::new(),
                &response_headers
            ),
            Some("Sec-WebSocket-Protocol was not offered by the client")
        );

        response_headers.append(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("chat"));
        assert_eq!(
            websocket_response_validation_error(
                &request_headers,
                &HeaderMap::new(),
                &response_headers
            ),
            Some("invalid Sec-WebSocket-Protocol")
        );
        response_headers.remove(SEC_WEBSOCKET_PROTOCOL);
        response_headers.insert(
            SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("superchat"),
        );
        let mut upstream_headers = HeaderMap::new();
        upstream_headers.insert(
            SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("superchat"),
        );
        assert_eq!(
            websocket_response_validation_error(
                &request_headers,
                &upstream_headers,
                &response_headers
            ),
            None
        );
    }

    #[test]
    fn websocket_response_validation_rejects_protocol_changed_after_upstream() {
        let mut request_headers = HeaderMap::new();
        request_headers.insert(
            SEC_WEBSOCKET_KEY,
            HeaderValue::from_static("dGhlIHNhbXBsZSBub25jZQ=="),
        );
        request_headers.insert(
            SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("chat, superchat"),
        );
        let mut upstream_headers = HeaderMap::new();
        upstream_headers.insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("chat"));
        let mut response_headers =
            build_websocket_client_response_headers(&request_headers, upstream_headers.clone())
                .unwrap();
        response_headers.insert(
            SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("superchat"),
        );

        assert_eq!(
            websocket_response_validation_error(
                &request_headers,
                &upstream_headers,
                &response_headers
            ),
            Some("Sec-WebSocket-Protocol changed after upstream negotiation")
        );

        response_headers.remove(SEC_WEBSOCKET_PROTOCOL);
        assert_eq!(
            websocket_response_validation_error(
                &request_headers,
                &upstream_headers,
                &response_headers
            ),
            Some("Sec-WebSocket-Protocol changed after upstream negotiation")
        );
    }

    #[test]
    fn cookie_header_name_is_case_insensitive() {
        let records = vec![
            record("Cookie", "a=1"),
            record("COOKIE", "b=2"),
            record("cookie", "c=3"),
        ];
        let map = header_map_from_records(&records);
        assert_eq!(map.get_all(COOKIE).iter().count(), 1);
        assert_eq!(map.get(COOKIE).unwrap(), "a=1; b=2; c=3");
    }

    #[test]
    fn verbatim_header_map_preserves_duplicate_and_empty_cookies() {
        let records = vec![
            record("Cookie", "role=user"),
            record("Cookie", ""),
            record("Cookie", "role=admin"),
        ];
        let map = verbatim_header_map_from_records(&records);
        let cookies: Vec<&str> = map
            .get_all(COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap())
            .collect();
        assert_eq!(cookies, vec!["role=user", "", "role=admin"]);
    }

    #[test]
    fn normalize_h2_cookies_preserves_raw_non_utf8_other_headers() {
        let mut headers = HeaderMap::new();
        headers.append(COOKIE, HeaderValue::from_static("a=1"));
        headers.append(COOKIE, HeaderValue::from_static("b=2"));
        let raw_latin1 = HeaderValue::from_bytes(b"caf\xe9").unwrap();
        headers.insert("x-raw", raw_latin1.clone());

        let normalized = normalize_h2_cookie_headers_if_needed(headers, Some(Version::HTTP_2));
        assert_eq!(normalized.get_all(COOKIE).iter().count(), 1);
        assert_eq!(normalized.get(COOKIE).unwrap(), "a=1; b=2");
        assert_eq!(
            normalized.get("x-raw").unwrap().as_bytes(),
            raw_latin1.as_bytes()
        );
    }

    #[test]
    fn a_tunnels_first_bytes_tell_tls_http_and_everything_else() {
        use TunnelStart::{Http, Other, Tls};
        let long = |start: &str, more: &str| {
            let mut line = [start, &more.repeat(TUNNEL_HEAD_BYTES)]
                .concat()
                .into_bytes();
            line.truncate(TUNNEL_HEAD_BYTES);
            line
        };
        for (head, complete, start) in [
            (&b""[..], false, None),
            (b"", true, Some(Tls)),
            (b"\x16\x03\x01\x02\x00", false, Some(Tls)),
            (b"\x16", false, None),
            (b"\x16", true, Some(Other)),
            (b"\x16\x01\x00", false, Some(Other)),
            (
                b"GET / HTTP/1.1\r\nHost: example.com\r\n",
                false,
                Some(Http),
            ),
            (b"OPTIONS * HTTP/1.0\n", false, Some(Http)),
            (b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n", false, Some(Http)),
            (b"GET / HT", false, None),
            (b"GET / HT", true, Some(Other)),
            (b"NICK sniper\r\n", false, Some(Other)),
            (b"SET k v\x00", false, Some(Other)),
            (b"\x00\x01ping", false, Some(Other)),
            (b"*1\r\n$4\r\nPING\r\n", false, Some(Other)),
            // A client may send UTF-8 as it is. What the HTTP path would refuse
            // stays with the relay.
            (
                "GET /search?q=한글 HTTP/1.1\r\n".as_bytes(),
                false,
                Some(Http),
            ),
            (b"GET /search?q=\xed\x95", false, None),
            (b"GET /search?q=\xed\x95 HTTP/1.1\r\n", false, Some(Other)),
            (b"GET /search?q=\xff\xfe", false, Some(Other)),
            (b"GET /search?q=a b HTTP/1.1\r\n", false, Some(Other)),
            // A line longer than what is read of it.
            (&long("GET /?next=", "a"), true, Some(Http)),
            (&long("GET /?next=", "한"), true, Some(Http)),
            (
                &long("GET http://example.com/?next=", "a"),
                true,
                Some(Http),
            ),
            (
                &long(&format!("GET /{} HTTP/", "a".repeat(8_181)), "1"),
                true,
                Some(Http),
            ),
            (&long("GET /?next=", "a b "), true, Some(Other)),
            (&long("GET /?next=\u{1}", "a"), true, Some(Other)),
            (&long("PASS ", "a"), true, Some(Other)),
            (&long("a", "a"), true, Some(Other)),
        ] {
            assert_eq!(
                tunnel_start(head, complete),
                start,
                "{:?}",
                String::from_utf8_lossy(head)
            );
        }
    }

    // A client that opens a tunnel and waits before it speaks, as a phone's
    // spare connection does, had said nothing when the wait for the target's
    // greeting ended. The tunnel was then the target's: handed over as raw
    // bytes, so the TLS that came later went by undecrypted and unrecorded.
    #[tokio::test]
    async fn a_tunnel_whose_two_ends_stay_silent_is_not_the_targets() {
        use std::future::pending;
        let wait = Duration::from_millis(20);
        assert!(!target_speaks_first(pending::<()>(), pending::<bool>(), wait).await);
        // A target that greets is still relayed, a client that speaks is still
        // read, and a target that closes without a word did not speak.
        let long = Duration::from_secs(30);
        assert!(target_speaks_first(pending::<()>(), async { true }, long).await);
        assert!(!target_speaks_first(async {}, pending::<bool>(), long).await);
        assert!(!target_speaks_first(pending::<()>(), async { false }, long).await);
    }

    // Silence says something of the client only where the server is there: one
    // that waits to be greeted has nothing to say to a server that is not.
    #[tokio::test]
    async fn a_silent_client_is_told_unless_its_server_is_not_there() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-proxy-silent-client");
        let session = state.session().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let proxy = tokio::spawn(serve_proxy(listener, state.clone()));
        let closes = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let there = closes.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            while let Ok((socket, _)) = closes.accept().await {
                drop(socket);
            }
        });
        let gone = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let not_there = gone.local_addr().unwrap().to_string();
        drop(gone);

        let mut tunnels = Vec::new();
        for (target, says) in [
            (&there, &b""[..]),
            (&not_there, b""),
            (&"half.example.com:443".to_string(), b"\x16\x03\x01\x02\x00"),
        ] {
            let mut tunnel = tokio::net::TcpStream::connect(proxy_addr).await.unwrap();
            let connect = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n");
            // In one write: a client that is quiet for a moment has its target
            // dialled, and this one's is a name.
            let connect = [connect.as_bytes(), says].concat();
            tunnel.write_all(&connect).await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(tunnel.read_u8().await.unwrap());
            }
            tunnels.push(tunnel);
        }
        for _ in 0..400 {
            if session.store.len().await == tunnels.len() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let mut told: Vec<_> = session.store.unread_hosts(&[]).await.hosts;
        told.sort_by_key(|row| row.host.contains("half"));
        let told: Vec<_> = told.iter().map(|row| (&*row.host, row.reason)).collect();
        assert_eq!(
            told,
            [
                (&*there, UnreadReason::Silent),
                ("half.example.com", UnreadReason::HandshakeFailed),
            ]
        );
        let rows = session.store.snapshot(None).await;
        let row = rows.iter().find(|row| row.host == not_there).unwrap();
        assert!(
            row.notes[0].starts_with("CONNECT tunnel could not reach the target"),
            "{:?}",
            row.notes
        );
        proxy.abort();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A page that loads in pieces stayed empty for as long as a script waited.
    #[tokio::test]
    async fn a_script_waits_a_while_for_the_end_of_an_answer_and_a_plain_rule_to_it() {
        use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-proxy-slow-answer");
        let session = state.session().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let proxy = tokio::spawn(serve_proxy(listener, state.clone()));
        let rule = |name: &str, more: serde_json::Value| {
            let mut rule = serde_json::json!({
                "id": Uuid::new_v4(), "enabled": true, "description": name,
                "scope": "response", "target": "body", "search": "tick", "replace": "tock",
                "regex": false, "case_sensitive": false,
            });
            let more = more.as_object().unwrap().clone();
            rule.as_object_mut().unwrap().extend(more);
            serde_json::from_value::<MatchReplaceRule>(rule).unwrap()
        };
        let code = "function onResponse(response) { response.body = 'mine'; }";
        let script = serde_json::json!({ "script": true, "search": "", "replace": code });
        for (rules, goes_on, told) in [
            (
                vec![rule("Mine", script.clone())],
                true,
                &["Mine did not run on the response: it had not ended after"][..],
            ),
            (
                vec![rule("Tock", serde_json::json!({}))],
                false,
                &["Replace rule applied to the response: Tock"],
            ),
        ] {
            session.match_replace.replace_all(rules).await;
            let site = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let target = site.local_addr().unwrap();
            let (has_come, end) = tokio::sync::oneshot::channel::<()>();
            tokio::spawn(async move {
                let (socket, _) = site.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut line = String::new();
                while socket.read_line(&mut line).await.unwrap() > 2 {
                    line.clear();
                }
                let head =
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n";
                socket.write_all(head.as_bytes()).await.unwrap();
                // For the script it ends once the client has some of it.
                let long_enough = async move {
                    match goes_on {
                        true => drop(end.await),
                        false => tokio::time::sleep(HOLD_READ_WAIT * 3).await,
                    }
                };
                let mut long_enough = std::pin::pin!(long_enough);
                loop {
                    socket.write_all(b"tick\n").await.unwrap();
                    let pause = Duration::from_millis(20);
                    if tokio::time::timeout(pause, &mut long_enough).await.is_ok() {
                        break;
                    }
                }
            });
            let asked = async {
                let mut client = tokio::net::TcpStream::connect(proxy_addr).await.unwrap();
                let ask = format!(
                    "GET http://{target}/ HTTP/1.1\r\nHost: {target}\r\nConnection: close\r\n\r\n"
                );
                client.write_all(ask.as_bytes()).await.unwrap();
                let mut got = Vec::new();
                while !String::from_utf8_lossy(&got).contains("\nt") {
                    assert!(client.read_buf(&mut got).await.unwrap() > 0);
                }
                drop(has_come);
                client.read_to_end(&mut got).await.unwrap();
                String::from_utf8(got).unwrap()
            };
            let asked = tokio::time::timeout(Duration::from_secs(30), asked);
            let got = asked.await.expect("the answer did not come");
            assert_eq!(got.contains("tick"), goes_on, "{got}");
            wait_for_session_proxy_work_to_finish(session.id(), Duration::from_secs(30)).await;
            let rows = session.store.snapshot(None).await;
            let row = session.store.get(rows[0].id).await.unwrap();
            assert!(row.response.unwrap().body_size > 5);
            let notes = row.notes;
            assert_eq!(notes.len(), told.len(), "{notes:?}");
            assert!(notes[0].starts_with(told[0]), "{notes:?}");
        }
        proxy.abort();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // The row had a status and a response that nobody was there to read.
    #[tokio::test]
    async fn an_upload_whose_client_is_gone_has_no_answer_in_its_row() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-proxy-cut-upload");
        let session = state.session().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let proxy = tokio::spawn(serve_proxy(listener, state.clone()));

        let part = "Content-Length: 100\r\n\r\nthe part";
        let bad_chunk = "Transfer-Encoding: chunked\r\n\r\nzz\r\n";
        for (path, rest) in [
            ("/closed", part),
            ("/reset", part),
            ("/half-closed", part),
            ("/bad-chunk", bad_chunk),
        ] {
            let mut client = tokio::net::TcpStream::connect(proxy_addr).await.unwrap();
            let head = format!("POST http://example.com{path} HTTP/1.1\r\nHost: example.com\r\nX-Case: 1\r\n{rest}");
            client.write_all(head.as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
            match path {
                "/closed" => continue,
                "/reset" => {
                    client.set_zero_linger().unwrap();
                    continue;
                }
                "/half-closed" => client.shutdown().await.unwrap(),
                _ => {}
            }
            let mut answer = Vec::new();
            let _ = tokio::time::timeout(Duration::from_secs(30), client.read_to_end(&mut answer))
                .await
                .expect("the answer does not end");
            let answer = String::from_utf8(answer).unwrap();
            assert!(answer.starts_with("HTTP/1.1 400"), "{path}: {answer}");
            assert!(answer.contains("body collection failed"), "{answer}");
        }
        for _ in 0..1200 {
            if session.store.len().await == 4 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let rows = session.store.snapshot(None).await;
        assert_eq!(rows.len(), 4);
        for row in rows {
            let is_gone = matches!(&*row.path, "/closed" | "/reset");
            assert_eq!(row.status, (!is_gone).then_some(400), "{}", row.path);
            assert_eq!(row.response.is_none(), is_gone, "{}", row.path);
            if is_gone {
                assert_eq!(row.notes, [CLIENT_LEFT_IN_UPLOAD_NOTE]);
                assert_eq!(row.request.body_bytes(), b"the part");
                let named = row
                    .request
                    .headers
                    .iter()
                    .any(|header| header.name == "X-Case");
                assert!(named, "{:?}", row.request.headers);
            }
        }
        proxy.abort();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // It waits for a greeting that does not come, and then speaks no TLS.
    #[tokio::test]
    async fn a_client_that_speaks_late_is_told_nothing_of_tls_by_a_server_that_is_down() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let _global_proxy_work = GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let (state, data_dir) = test_proxy_state("sniper-proxy-late-client");
        let session = state.session().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let proxy = tokio::spawn(serve_proxy(listener, state.clone()));
        let gone = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = gone.local_addr().unwrap().to_string();
        drop(gone);

        let mut tunnel = tokio::net::TcpStream::connect(proxy_addr).await.unwrap();
        let connect = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n");
        tunnel.write_all(connect.as_bytes()).await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(tunnel.read_u8().await.unwrap());
        }
        tokio::time::sleep(TUNNEL_QUIET * 3).await;
        tunnel.write_all(b"EHLO example.com\r\n").await.unwrap();
        let mut heard = Vec::new();
        // It may end with a reset: nobody read what the client said.
        let _ = tokio::time::timeout(Duration::from_secs(30), tunnel.read_to_end(&mut heard))
            .await
            .expect("the tunnel stays open");
        assert_eq!(heard, b"");
        for _ in 0..400 {
            if session.store.len().await == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let rows = session.store.snapshot(None).await;
        let note = &rows[0].notes[0];
        assert!(
            note.starts_with("CONNECT tunnel could not reach the target: "),
            "{note}"
        );
        assert!(session.store.unread_hosts(&[]).await.hosts.is_empty());
        proxy.abort();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A client that looks a name up itself opens the tunnel to the address. Its
    // certificate named that address, and the client closed the connection.
    #[tokio::test]
    async fn a_tunnels_certificate_names_what_its_client_asks_for() {
        let (state, data_dir) = test_proxy_state("sniper-proxy-tunnel-name");
        let session = state.session().await;
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(state.certificates.root_der_bytes().to_vec().into())
            .unwrap();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(
            rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
        ));
        for (target, asked) in [
            ("192.0.2.10:443", "example.com"),
            // An address is not sent as a server name: the tunnel's own is used.
            ("192.0.2.10:443", "192.0.2.10"),
            ("example.com:443", "example.com"),
        ] {
            let (client, server) = tokio::io::duplex(16 * 1024);
            let (state, session) = (state.clone(), session.clone());
            let served = tokio::spawn(async move {
                let mut server: Box<dyn Io> = Box::new(server);
                let hello = read_client_hello(&mut server, &mut Vec::new()).await?;
                serve_https_mitm(
                    server,
                    hello,
                    None,
                    tokio::time::Instant::now() + TLS_ACCEPT_TIMEOUT,
                    state,
                    session,
                    target.parse().unwrap(),
                    MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 0),
                    Utc::now(),
                    Instant::now(),
                    "127.0.0.1:50000".parse().unwrap(),
                    Version::HTTP_11,
                )
                .await
            });
            let stream = connector
                .connect(
                    rustls::pki_types::ServerName::try_from(asked).unwrap(),
                    client,
                )
                .await
                .unwrap_or_else(|error| panic!("{target} asked for {asked}: {error}"));
            drop(stream);
            // An error here is only that the client has gone.
            let _ = served.await.unwrap();
        }
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A URL reads `0x7f000001` as 127.0.0.1, which led the request there.
    #[test]
    fn a_name_that_a_url_reads_as_an_address_is_not_asked_for() {
        let asked = |name| AskedName::in_tunnel_to("192.0.2.10", name).map(|asked| asked.0);
        assert_eq!(
            asked("shop.example.com").as_deref(),
            Some("shop.example.com")
        );
        for name in ["0x7f000001", "127.1", "192.0.2.10", "192.0.2.11", "a b"] {
            assert_eq!(asked(name), None, "{name}");
        }
        assert!(AskedName::in_tunnel_to("example.com", "EXAMPLE.com").is_none());
    }

    // A chain looks a name up itself, and could lead it to another server than
    // the address the client chose: it is asked for the address, which is what
    // the bypass list and the row look at, too.
    #[test]
    fn a_chain_is_given_the_address_and_not_the_asked_name() {
        let request = editable_request("192.0.2.10:8443");
        let asked = AskedName("shop.example.com".into());
        let chain = |bypass: &[&str]| crate::upstream_proxy::UpstreamProxy {
            enabled: true,
            url: "http://192.0.2.1:3128".into(),
            bypass_hosts: bypass.iter().map(|host| host.to_string()).collect(),
            ..Default::default()
        };
        use ObservedSocketPeerRoute::{Direct, HttpProxy};
        for (proxy, peer) in [
            (Default::default(), Direct),
            (chain(&["192.0.2.10"]), Direct),
            (chain(&["shop.example.com"]), HttpProxy),
        ] {
            let version = Version::HTTP_11;
            let route = forward_route(
                Uuid::new_v4(),
                true,
                &proxy,
                &request,
                Some(&asked),
                version,
                None,
                false,
            )
            .unwrap();
            let named = route.named.unwrap();
            assert_eq!(named, "shop.example.com:8443");
            let url = format!("https://{named}/");
            let dialed = route.client.dials(&url.parse().unwrap()).unwrap();
            assert_eq!(dialed, "https://192.0.2.10:8443/");
            assert_eq!(route.peer.route_for(&url.parse().unwrap()), peer);
        }
    }

    #[tokio::test]
    async fn post_mutation_guards_fail_closed_and_check_actual_dialed_host() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-proxy-post-guard-{}", uuid::Uuid::new_v4()));
        let proxy_addr: std::net::SocketAddr = "127.0.0.1:18940".parse().unwrap();
        let ui_addr: std::net::SocketAddr = "127.0.0.1:18941".parse().unwrap();
        let state = Arc::new(
            AppState::new(crate::config::AppConfig {
                proxy_addr,
                ui_addr,
                max_entries: 32,
                max_transaction_entries: 32,
                body_preview_bytes: 4096,
                data_dir: data_dir.clone(),
            })
            .unwrap(),
        );
        let session = state.session().await;
        let local_peer: std::net::IpAddr = "127.0.0.1".parse().unwrap();
        let remote_peer: std::net::IpAddr = "198.51.100.42".parse().unwrap();

        // 1. Unparseable mutated host must fail closed with 400 Bad Request.
        let invalid = EditableRequest {
            method: "GET".into(),
            scheme: "http".into(),
            host: "bad host with spaces".into(),
            path: "/".into(),
            headers: vec![HeaderRecord {
                name: "Host".into(),
                value: "example.com".into(),
            }],
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };
        let res = check_post_mutation_guards(&state, &session, local_peer, &invalid, false)
            .await
            .expect("invalid mutated host must fail closed");
        assert_eq!(res.0, StatusCode::BAD_REQUEST);

        // 2. Dialed host targeting Sniper's own proxy listener must be refused
        //    with 508 even when the Host header names a benign external domain.
        let loop_req = EditableRequest {
            method: "GET".into(),
            scheme: "http".into(),
            host: proxy_addr.to_string(),
            path: "/".into(),
            headers: vec![HeaderRecord {
                name: "Host".into(),
                value: "example.com".into(),
            }],
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };
        let res = check_post_mutation_guards(&state, &session, local_peer, &loop_req, false)
            .await
            .expect("dialed own proxy listener must be refused");
        assert_eq!(res.0, StatusCode::LOOP_DETECTED);

        // 3. Remote client rewritten to dial Sniper's UI listener must get 403.
        let ui_req = EditableRequest {
            method: "GET".into(),
            scheme: "http".into(),
            host: ui_addr.to_string(),
            path: "/api/transactions".into(),
            headers: vec![HeaderRecord {
                name: "Host".into(),
                value: "example.com".into(),
            }],
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };
        let res = check_post_mutation_guards(&state, &session, remote_peer, &ui_req, false)
            .await
            .expect("remote client targeting UI must be refused");
        assert_eq!(res.0, StatusCode::FORBIDDEN);

        // 4. The same for the port of a relay that listens on this machine.
        let _relay = state
            .own_listeners()
            .guard_capture_listener("127.0.0.1:18942".parse().unwrap());
        let mut relay_req = ui_req.clone();
        relay_req.host = "localhost:18942".into();
        let res = check_post_mutation_guards(&state, &session, remote_peer, &relay_req, false)
            .await
            .expect("remote client targeting a relay must be refused");
        assert_eq!(res.0, StatusCode::FORBIDDEN);
        let local =
            check_post_mutation_guards(&state, &session, local_peer, &relay_req, false).await;
        assert!(local.is_none());

        drop(session);
        drop(state);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A rule for one address changes what that address answers, and the answers
    // of the others go on to the client as they arrive.
    #[tokio::test]
    async fn a_rule_for_one_path_neither_changes_nor_holds_the_answer_of_another() {
        let (state, data_dir) = test_proxy_state("sniper-rule-for-one-path");
        let session = state.session().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let rule = serde_json::from_value(serde_json::json!({
            "id": Uuid::new_v4(), "enabled": true, "description": "",
            "scope": "response", "target": "body",
            "search": "false", "replace": "true", "regex": false, "case_sensitive": true,
            "host_pattern": "127.0.0.1", "path_pattern": "/me",
        }))
        .unwrap();
        session.match_replace.replace_all(vec![rule]).await;
        let (finish, finished) = tokio::sync::oneshot::channel::<()>();
        let site = tokio::spawn(async move {
            let mut finished = Some(finished);
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(stream.read_u8().await.unwrap());
                }
                let answer = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 18\r\nConnection: close\r\n\r\n{\"is_admin\":";
                stream.write_all(answer.as_bytes()).await.unwrap();
                if head.starts_with(b"GET /other") {
                    finished.take().unwrap().await.unwrap();
                }
                stream.write_all(b"false}").await.unwrap();
            }
        });
        let get = |path: &'static str| {
            let (state, session) = (state.clone(), session.clone());
            async move {
                let request = Request::get(format!("http://{address}{path}"))
                    .header(HOST, address.to_string())
                    .body(())
                    .unwrap();
                let (parts, _) = request.into_parts();
                let uri = parts.uri.clone();
                let client = "127.0.0.1:40123".parse().unwrap();
                let (at, clock) = (Utc::now(), Instant::now());
                let answer = forward_http_request(
                    parts,
                    Bytes::new(),
                    None,
                    uri,
                    state,
                    session,
                    client,
                    at,
                    clock,
                    false,
                );
                tokio::time::timeout(Duration::from_secs(30), answer)
                    .await
                    .expect("the answer is not held")
                    .into_body()
            }
        };
        let changed = get("/api/me").await.collect().await.unwrap().to_bytes();
        assert_eq!(changed.as_ref(), b"{\"is_admin\":true}");
        let mut other = get("/other").await;
        let first = tokio::time::timeout(Duration::from_secs(30), other.frame());
        let first = first.await.expect("it comes as it arrives").unwrap();
        let first = first.unwrap().into_data().unwrap();
        assert_eq!(first.as_ref(), b"{\"is_admin\":");
        finish.send(()).unwrap();
        assert_eq!(
            other.collect().await.unwrap().to_bytes().as_ref(),
            b"false}"
        );
        site.await.unwrap();
        drop(session);
        drop(state);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // An upgrade goes out on its own path. A rule that names the UI in `Host`
    // must not lead another machine there either: its server can be a proxy.
    #[tokio::test]
    async fn an_upgrade_whose_host_a_rule_changed_is_checked_again() {
        let ui = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ui_addr = ui.local_addr().unwrap();
        let data_dir =
            std::env::temp_dir().join(format!("sniper-proxy-ws-guard-{}", uuid::Uuid::new_v4()));
        let state = Arc::new(
            AppState::new(crate::config::AppConfig {
                proxy_addr: "127.0.0.1:0".parse().unwrap(),
                ui_addr,
                max_entries: 32,
                max_transaction_entries: 32,
                body_preview_bytes: 4096,
                data_dir: data_dir.clone(),
            })
            .unwrap(),
        );
        let session = state.session().await;
        let rule = serde_json::from_value(serde_json::json!({
            "id": uuid::Uuid::new_v4(), "enabled": true, "description": "Elsewhere",
            "scope": "request", "target": "header_value",
            "search": "example.com", "replace": ui_addr.to_string(),
            "regex": false, "case_sensitive": false,
        }))
        .unwrap();
        session.match_replace.replace_all(vec![rule]).await;

        let mut request = http::Request::get("http://example.com/api/events")
            .header("host", "example.com")
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
            .header("sec-websocket-version", "13")
            .body(())
            .unwrap();
        let on_upgrade = hyper::upgrade::on(&mut request);
        let uri = request.uri().clone();
        let forwarding = forward_websocket_request(
            request.into_parts().0,
            Bytes::new(),
            uri,
            on_upgrade,
            state.clone(),
            session,
            "198.51.100.42:5000".parse().unwrap(),
            Utc::now(),
            Instant::now(),
            false,
        );
        tokio::select! {
            response = forwarding => assert_eq!(response.status(), StatusCode::FORBIDDEN),
            _ = ui.accept() => panic!("the UI was dialed"),
        }
        drop(state);
        let _ = std::fs::remove_dir_all(data_dir);
    }
}
