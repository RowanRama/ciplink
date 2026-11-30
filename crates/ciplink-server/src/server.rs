//! The HTTP side (WebSocket `/ws`, `GET /health`, `/stats`, `/metrics`, `/status`, `/tags`) and the server that ties the hub and the PLC
//! workers together.

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use indexmap::IndexMap;
use serde_json::{Map, Value as Json, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;
use tower_http::cors::{Any, CorsLayer};

use crate::config::{Config, py_repr};
use crate::diag;
use crate::hub::{FEATURES, Hub, Msg, Next, Outbox, PROTOCOL, Shared};
use crate::plc::Factory;
use crate::rules::Rules;
use crate::worker::{PlcWorker, WorkerOptions};

#[derive(Clone)]
struct AppState {
    shared: Arc<Shared>,
    tx: mpsc::UnboundedSender<Msg>,
    next_id: Arc<AtomicU64>,
    closing: watch::Receiver<bool>,
    /// open WebSockets, hello or not
    open: Arc<AtomicUsize>,
}

/// The shared state of a server on this config: its rules and a (not yet started) worker per PLC, whose events go
/// to `tx`.
pub(crate) fn build(
    config: Config,
    factory: Factory,
    tx: &mpsc::UnboundedSender<Msg>,
) -> Result<Arc<Shared>, String> {
    let config = Arc::new(config);
    let rules = Arc::new(Rules::new(&config)?);
    let options = WorkerOptions {
        cycle: config.cycle_ms as f64 / 1000.0,
        tier2_period: config.tier2_period_s,
        grace_s: config.grace_s,
        planner: config.planner,
        whole_max_bytes: config.whole_max_bytes,
    };
    let workers: IndexMap<String, Arc<PlcWorker>> = config
        .plcs
        .iter()
        .map(|(name, cfg)| {
            let events = tx.clone();
            let on_event = Arc::new(move |event| {
                let _ = events.send(Msg::Worker(event));
            });
            let worker = PlcWorker::new(
                cfg.clone(),
                Arc::clone(&factory),
                options.clone(),
                Arc::clone(&rules),
                on_event,
            );
            (name.clone(), Arc::new(worker))
        })
        .collect();
    Ok(Arc::new(Shared {
        config,
        rules,
        workers,
        sessions: AtomicUsize::new(0),
        writes: AtomicU64::new(0),
        write_rejects: AtomicU64::new(0),
        momentary_timeouts: AtomicU64::new(0),
        audit_errors: AtomicU64::new(0),
        started: std::time::Instant::now(),
    }))
}

/// Serves on `listener` until `shutdown` completes, then closes the WebSockets, releases every pressed button,
/// stops the PLC workers (their queued writes still go out) and flushes the audit log.
pub async fn serve(
    config: Config,
    factory: Factory,
    listener: TcpListener,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), String> {
    let tls = tls_acceptor(&config)?;
    let (tx, rx) = mpsc::unbounded_channel();
    let shared = build(config, factory, &tx)?;
    serve_built(shared, tx, rx, listener, tls, shutdown).await
}

/// The TLS acceptor of the config's `tls_cert` and `tls_key`, None without them.
fn tls_acceptor(config: &Config) -> Result<Option<TlsAcceptor>, String> {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    let (Some(cert), Some(key)) = (&config.tls_cert, &config.tls_key) else {
        return Ok(None);
    };
    let certs = CertificateDer::pem_file_iter(cert)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|e| format!("{}: {e}", cert.display()))?;
    if certs.is_empty() {
        return Err(format!("{}: no certificate in it", cert.display()));
    }
    let key = PrivateKeyDer::from_pem_file(key).map_err(|e| format!("{}: {e}", key.display()))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(|b| b.with_no_client_auth().with_single_cert(certs, key))
        .map_err(|e| format!("server.tls_cert: {e}"))?;
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Some(TlsAcceptor::from(Arc::new(tls))))
}

/// A listener that hands out TLS connections, handshaken on tasks of their own so a slow client holds up no one.
struct TlsListener {
    incoming: mpsc::Receiver<(TlsStream<TcpStream>, SocketAddr)>,
    addr: Option<SocketAddr>,
    accept: tokio::task::JoinHandle<()>,
}

impl TlsListener {
    fn new(listener: TcpListener, acceptor: TlsAcceptor, handshake: Duration) -> Self {
        let addr = listener.local_addr().ok();
        let (tx, incoming) = mpsc::channel(64);
        let accept = tokio::spawn(async move {
            loop {
                let (tcp, peer) = match listener.accept().await {
                    Ok(connection) => connection,
                    Err(err) => {
                        log::debug!("accept: {err}");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let (acceptor, tx) = (acceptor.clone(), tx.clone());
                tokio::spawn(async move {
                    match tokio::time::timeout(handshake, acceptor.accept(tcp)).await {
                        Ok(Ok(tls)) => {
                            let _ = tx.send((tls, peer)).await;
                        }
                        Ok(Err(err)) => log::debug!("TLS handshake with {peer}: {err}"),
                        Err(_) => log::debug!("TLS handshake with {peer} timed out"),
                    }
                });
            }
        });
        TlsListener {
            incoming,
            addr,
            accept,
        }
    }
}

impl Drop for TlsListener {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.incoming.recv().await {
            Some(connection) => connection,
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.addr
            .ok_or_else(|| std::io::Error::other("no local address"))
    }
}

async fn serve_built(
    shared: Arc<Shared>,
    tx: mpsc::UnboundedSender<Msg>,
    rx: mpsc::UnboundedReceiver<Msg>,
    listener: TcpListener,
    tls: Option<TlsAcceptor>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), String> {
    let handshake = ms(shared.config.hello_timeout_ms);
    let hub = Hub::new(Arc::clone(&shared), tx.clone());
    let hub_task = tokio::spawn(hub.run(rx));

    let (closing_tx, closing) = watch::channel(false);
    let state = AppState {
        shared,
        tx: tx.clone(),
        next_id: Arc::new(AtomicU64::new(1)),
        closing,
        open: Arc::new(AtomicUsize::new(0)),
    };
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET])
        .allow_headers([header::AUTHORIZATION]);
    let app = Router::new()
        .route("/health", get(health))
        .route("/stats", get(stats))
        .route("/metrics", get(metrics))
        .route("/status", get(status))
        .route("/tags", get(tags))
        .route("/ws", get(ws))
        .layer(cors)
        .with_state(state);
    let signal = async move {
        shutdown.await;
        let _ = closing_tx.send(true); // the WebSockets close, so the graceful shutdown can finish
    };
    let result = match tls {
        Some(acceptor) => {
            let listener = TlsListener::new(listener, acceptor, handshake);
            axum::serve(listener, app)
                .with_graceful_shutdown(signal)
                .await
        }
        None => {
            axum::serve(listener, app)
                .with_graceful_shutdown(signal)
                .await
        }
    }
    .map_err(|e| e.to_string());
    let (done_tx, done_rx) = oneshot::channel();
    if tx.send(Msg::Stop(done_tx)).is_ok() {
        let _ = done_rx.await;
    }
    let _ = hub_task.await;
    result
}

/// Binds the config's host and port and serves until Ctrl+C.
pub async fn run(config: Config, factory: Factory) -> Result<(), String> {
    let listener = TcpListener::bind((config.host.as_str(), config.port))
        .await
        .map_err(|e| format!("cannot listen on {}:{}: {e}", config.host, config.port))?;
    log::info!(
        "serving on {}://{}",
        if config.tls_cert.is_some() {
            "https"
        } else {
            "http"
        },
        listener
            .local_addr()
            .map_or_else(|_| "?".into(), |a| a.to_string())
    );
    serve(config, factory, listener, async {
        let _ = tokio::signal::ctrl_c().await;
        log::info!("stopping");
    })
    .await
}

/// A server running on its own threads, for embedding (bindings, tests).
pub struct ServerHandle {
    addr: SocketAddr,
    shared: Arc<Shared>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<Result<(), String>>>,
}

impl ServerHandle {
    /// Starts a server with its own runtime; returns once it listens. Port 0 picks a free port.
    pub fn start(config: Config, factory: Factory) -> Result<Self, String> {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let tls = tls_acceptor(&config)?;
        let (tx, rx) = mpsc::unbounded_channel();
        let shared = build(config, factory, &tx)?;
        let server = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("ciplink-server".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| e.to_string())?;
                runtime.block_on(async move {
                    let (host, port) = (server.config.host.clone(), server.config.port);
                    let listener = match TcpListener::bind((host.as_str(), port)).await {
                        Ok(l) => l,
                        Err(e) => {
                            let error = format!("cannot listen on {host}:{port}: {e}");
                            let _ = ready_tx.send(Err(error.clone()));
                            return Err(error);
                        }
                    };
                    let _ = ready_tx.send(listener.local_addr().map_err(|e| e.to_string()));
                    serve_built(server, tx, rx, listener, tls, async {
                        let _ = stop_rx.await;
                    })
                    .await
                })
            })
            .map_err(|e| e.to_string())?;
        let addr = ready_rx
            .recv()
            .map_err(|_| "the server thread ended".to_owned())??;
        Ok(ServerHandle {
            addr,
            shared,
            stop: Some(stop_tx),
            thread: Some(thread),
        })
    }

    /// The server's shared state (config, rules, workers, counters).
    #[doc(hidden)]
    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// The address the server listens on.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Stops the server (releasing pressed buttons, flushing the audit log) and waits for it.
    pub fn stop(mut self) -> Result<(), String> {
        self.shutdown()
    }

    fn shutdown(&mut self) -> Result<(), String> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        match self.thread.take() {
            Some(thread) => thread
                .join()
                .map_err(|_| "the server thread panicked".to_owned())?,
            None => Ok(()),
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

// ------------------------------------------------------------------------------------------------ HTTP

fn detail(status: StatusCode, message: &str) -> Response {
    (status, axum::Json(json!({"detail": message}))).into_response()
}

/// 200 while every PLC is connected, else 503 (for load balancers); the body is the same either way.
async fn health(State(state): State<AppState>) -> Response {
    let plcs: Map<String, Json> = state
        .shared
        .workers
        .iter()
        .map(|(name, w)| {
            let stats = w.stats();
            (
                name.clone(),
                json!({
                    "state": w.state(),
                    "last_cycle_ms": stats.last_cycle_ms,
                    "last_ok_ts": stats.last_ok_ts,
                    "reconnects": stats.reconnects,
                    "reloads": stats.reloads,
                }),
            )
        })
        .collect();
    let up = state
        .shared
        .workers
        .values()
        .all(|w| w.state() == "connected");
    let status = if up {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, axum::Json(json!({"plcs": plcs}))).into_response()
}

/// The Bearer secret of a request, if any.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
}

/// With `stats_token` set, whether the request carries it, as a Bearer token or as `?token=` (for a browser).
fn stats_allowed(state: &AppState, headers: &HeaderMap, query: &HashMap<String, String>) -> bool {
    let Some(token) = &state.shared.config.stats_token else {
        return true;
    };
    let given = bearer(headers)
        .or(query.get("token").map(String::as_str))
        .unwrap_or_default();
    crate::hub::constant_time_eq(token.as_bytes(), given.as_bytes())
}

/// The counters of the server and of each PLC; behind `stats_token` when it is set.
async fn stats(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if !stats_allowed(&state, &headers, &query) {
        return detail(StatusCode::UNAUTHORIZED, "invalid token");
    }
    let shared = &state.shared;
    let plcs: Map<String, Json> = shared
        .workers
        .iter()
        .map(|(name, w)| {
            let stats = w.stats();
            let mut entry = diag::plc_json(w, &stats);
            entry.insert("reads_per_cycle".into(), json!(stats.reads_per_cycle));
            entry.insert("tags_per_cycle".into(), json!(stats.tags_per_cycle));
            entry.insert("last_cycle_ms".into(), json!(stats.last_cycle_ms));
            entry.insert("cycle_ms".into(), json!(shared.config.cycle_ms));
            entry.insert("overruns".into(), json!(stats.overruns));
            entry.insert("subscriptions".into(), json!(w.subscriptions()));
            entry.extend(w.tier_counts());
            entry.insert("group_fallbacks".into(), json!(stats.group_fallbacks));
            entry.insert("groups".into(), Json::Object(w.group_stats()));
            (name.clone(), Json::Object(entry))
        })
        .collect();
    axum::Json(json!({
        "version": diag::VERSION,
        "uptime_s": (shared.started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
        "sessions": shared.sessions.load(Ordering::Relaxed),
        "writes": shared.writes.load(Ordering::Relaxed),
        "write_rejects": shared.write_rejects.load(Ordering::Relaxed),
        "momentary_timeouts": shared.momentary_timeouts.load(Ordering::Relaxed),
        "audit_errors": shared.audit_errors.load(Ordering::Relaxed),
        "plcs": plcs,
    }))
    .into_response()
}

/// The counters in the Prometheus text format; behind `stats_token` like `/stats`.
async fn metrics(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if !stats_allowed(&state, &headers, &query) {
        return detail(StatusCode::UNAUTHORIZED, "invalid token");
    }
    (
        [(header::CONTENT_TYPE, diag::METRICS_CONTENT_TYPE)],
        diag::metrics(&state.shared),
    )
        .into_response()
}

/// The status page for technicians (it polls `/stats`); behind `stats_token` like `/stats`, given as `?token=`.
async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if !stats_allowed(&state, &headers, &query) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            "This server needs its stats token: open /status?token=<stats_token>\n",
        )
            .into_response();
    }
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        diag::status_page(&state.shared),
    )
        .into_response()
}

async fn tags(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let shared = &state.shared;
    let secret = bearer(&headers);
    if shared
        .authenticate(secret.map(|s| Json::String(s.to_owned())).as_ref())
        .is_none()
    {
        return detail(StatusCode::UNAUTHORIZED, "invalid token");
    }
    let plc = match query.get("plc") {
        Some(plc) => plc.clone(),
        None if shared.workers.len() == 1 => {
            shared.workers.keys().next().cloned().unwrap_or_default()
        }
        None => return detail(StatusCode::NOT_FOUND, "unknown PLC None"),
    };
    let (Some(worker), Some(cfg)) = (shared.workers.get(&plc), shared.config.plcs.get(&plc)) else {
        return detail(
            StatusCode::NOT_FOUND,
            &format!("unknown PLC {}", py_repr(&plc)),
        );
    };
    let structure = worker.structure();
    let rows = |tables: &[Map<String, Json>]| {
        Json::Array(tables.iter().cloned().map(Json::Object).collect())
    };
    axum::Json(json!({
        "plc": plc,
        "state": worker.state(),
        "version": worker.version(),
        "tags": structure.tag_list,
        "types": structure.types,
        "rules": rows(&cfg.rules),
        "groups": rows(&cfg.groups),
        "decorators": shared.config.decorators,
        "udt": cfg.udt,
        "tag_settings": cfg.tags,
    }))
    .into_response()
}

// ------------------------------------------------------------------------------------------------ WebSocket

/// Largest WebSocket message (and frame) a client may send.
pub const MAX_MESSAGE_BYTES: usize = 1 << 20;
/// Client messages of one connection the hub may have queued; one more closes the connection with 1008.
pub const MAX_INFLIGHT: usize = 256;
/// Their total size: one more byte closes the connection with 1008.
pub const MAX_INFLIGHT_BYTES: usize = 4 * MAX_MESSAGE_BYTES;

/// Completes once the server is closing.
async fn closed(mut closing: watch::Receiver<bool>) {
    while !*closing.borrow_and_update() {
        if closing.changed().await.is_err() {
            return;
        }
    }
}

/// One open WebSocket counted against `max_sessions`, until dropped.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn ws(State(state): State<AppState>, upgrade: WebSocketUpgrade) -> Response {
    if state.open.fetch_add(1, Ordering::SeqCst) >= state.shared.config.max_sessions {
        state.open.fetch_sub(1, Ordering::SeqCst);
        return detail(StatusCode::SERVICE_UNAVAILABLE, "too many connections");
    }
    let slot = Slot(Arc::clone(&state.open));
    upgrade
        .max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| async move {
            session(socket, state).await;
            drop(slot);
        })
}

fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

async fn close(sink: &mut SplitSink<WebSocket, Message>, code: u16, reason: &str, wait: Duration) {
    let frame = CloseFrame {
        code,
        reason: reason.into(),
    };
    let _ = tokio::time::timeout(wait, sink.send(Message::Close(Some(frame)))).await;
}

/// One client: `hello` first (else closed with 4401, or 1008 after `hello_timeout_ms`), then messages to the hub
/// and the outbox to the client. The server pings; a client not heard from for `idle_timeout_ms` is dropped, as is
/// one that does not take a message within `send_timeout_ms`.
async fn session(socket: WebSocket, state: AppState) {
    let config = Arc::clone(&state.shared.config);
    let send_timeout = ms(config.send_timeout_ms);
    let (mut sink, mut stream) = socket.split();
    let hello = tokio::time::timeout(ms(config.hello_timeout_ms), async {
        loop {
            match stream.next().await {
                Some(Ok(Message::Text(text))) => {
                    break Some(serde_json::from_str::<Json>(&text).ok());
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Binary(_))) => break Some(None),
                _ => break None,
            }
        }
    })
    .await;
    let hello = match hello {
        Ok(Some(hello)) => hello,
        Ok(None) => return,
        Err(_) => {
            close(&mut sink, 1008, "no hello", send_timeout).await;
            return;
        }
    };
    let token = hello
        .filter(|h| h.get("op").and_then(Json::as_str) == Some("hello"))
        .filter(|h| h.get("v").and_then(Json::as_u64) == Some(PROTOCOL))
        .and_then(|h| state.shared.authenticate(h.get("token")));
    let Some(token) = token else {
        close(&mut sink, 4401, "", send_timeout).await;
        return;
    };
    let id = state.next_id.fetch_add(1, Ordering::Relaxed);
    let outbox = Arc::new(Outbox::default());
    outbox.send(json!({
        "op": "welcome",
        "v": PROTOCOL,
        "plcs": state.shared.states(),
        "write": !token.write.is_empty(),
        "features": FEATURES,
    }));
    if state
        .tx
        .send(Msg::Open(id, token, Arc::clone(&outbox)))
        .is_err()
    {
        return;
    }
    let idle = ms(config.idle_timeout_ms);
    let mut closing = Box::pin(closed(state.closing.clone()));
    let sending = Arc::clone(&outbox);
    let mut sender = tokio::spawn(async move {
        let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + idle / 3, idle / 3);
        loop {
            let message = tokio::select! {
                next = sending.next() => match next {
                    Next::Send(messages) => messages,
                    Next::Close(code, reason) => {
                        close(&mut sink, code, reason, send_timeout).await;
                        return;
                    }
                },
                _ = ping.tick() => vec![],
                () = &mut closing => {
                    close(&mut sink, 1001, "server stopping", send_timeout).await;
                    return;
                }
            };
            let frames: Vec<Message> = if message.is_empty() {
                vec![Message::Ping(Default::default())]
            } else {
                message
                    .into_iter()
                    .map(|m| Message::Text(m.into()))
                    .collect()
            };
            for frame in frames {
                // a client that does not take its messages is dropped
                if !matches!(
                    tokio::time::timeout(send_timeout, sink.send(frame)).await,
                    Ok(Ok(()))
                ) {
                    return;
                }
            }
        }
    });
    let mut closing = Box::pin(closed(state.closing.clone()));
    let mut heard = tokio::time::Instant::now();
    let mut sender_done = false;
    loop {
        tokio::select! {
            message = stream.next() => {
                heard = tokio::time::Instant::now();
                match message {
                    Some(Ok(Message::Text(text))) => {
                        let bytes = outbox.inflight_bytes.fetch_add(text.len(), Ordering::Relaxed);
                        if outbox.inflight.fetch_add(1, Ordering::Relaxed) >= MAX_INFLIGHT
                            || bytes + text.len() > MAX_INFLIGHT_BYTES
                        {
                            outbox.close(1008, "too many requests");
                            break;
                        }
                        let _ = state.tx.send(Msg::Text(id, text.to_string()));
                    }
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                    Some(Ok(_)) => {}
                }
            }
            () = tokio::time::sleep_until(heard + idle) => {
                outbox.close(1001, "idle");
                break;
            }
            _ = &mut sender => {
                sender_done = true; // it closed the connection, or the client is gone
                break;
            }
            () = &mut closing => break,
        }
    }
    let _ = state.tx.send(Msg::Close(id));
    if *state.closing.borrow() || outbox.closing() {
        // the sender sends the close frame (or has sent it); reading on until the client answers it (dropping what
        // it still sends) lets the client see the code, where closing with unread data would reset the connection
        let answered = async {
            while let Some(Ok(message)) = stream.next().await {
                if matches!(message, Message::Close(_)) {
                    break;
                }
            }
        };
        let _ = tokio::time::timeout(send_timeout, async {
            if sender_done {
                answered.await;
            } else {
                let _ = tokio::join!(&mut sender, answered);
            }
        })
        .await;
    }
    sender.abort();
}
