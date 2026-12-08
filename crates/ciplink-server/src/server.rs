//! The HTTP side (`GET /health`, `/stats`, `/metrics`, `/status`, `/tags`, and the WebSocket `/ws` of `crate::ws`)
//! and the server that ties the tag service and the PLC workers together.

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::time::Duration;

use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use indexmap::IndexMap;
use serde_json::{Map, Value as Json, json};
use tokio::net::TcpListener;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio_rustls::TlsAcceptor;
use tower_http::cors::{Any, CorsLayer};

use crate::config::{Config, py_repr};
use crate::diag;
use crate::plc::Factory;
use crate::rules::Rules;
use crate::tagservice::{Msg, Shared, TagService, constant_time_eq};
use crate::worker::{PlcWorker, WorkerOptions};
pub use crate::ws::{MAX_INFLIGHT, MAX_INFLIGHT_BYTES, MAX_MESSAGE_BYTES};

/// What the HTTP handlers share.
#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) shared: Arc<Shared>,
    /// to the tag service's task
    pub(crate) tx: mpsc::UnboundedSender<Msg>,
    /// the next client id
    pub(crate) next_id: Arc<AtomicU64>,
    /// true once the server is stopping
    pub(crate) closing: watch::Receiver<bool>,
    /// open WebSockets, hello or not
    pub(crate) open: Arc<AtomicUsize>,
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
        audit_errors: Arc::new(AtomicU64::new(0)),
        started: std::time::Instant::now(),
        mqtt: crate::mqtt::MqttStats::default(),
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
    let opcua = crate::opcua::bind(&config).await?;
    let mqtt = mqtt_options(&config)?;
    let (tx, rx) = mpsc::unbounded_channel();
    let shared = build(config, factory, &tx)?;
    serve_built(shared, tx, rx, listener, opcua, tls, mqtt, shutdown).await
}

/// The MQTT client options of the config's `[mqtt]` table, None without one.
fn mqtt_options(config: &Config) -> Result<Option<rumqttc::MqttOptions>, String> {
    config.mqtt.as_ref().map(crate::mqtt::options).transpose()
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

/// A connection's stream, plain or TLS.
trait Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static> Io for T {}

/// An accepted connection and its place in the connection limit.
type Connection = (Box<dyn Io>, OwnedSemaphorePermit);

/// HTTP connections open at once beyond `max_sessions` (a WebSocket stops counting once upgraded).
const HTTP_HEADROOM: usize = 64;
/// How long the open HTTP requests get to finish once the server stops.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// Accepts connections while fewer than `limit` are open, each handed out with the permit it holds while open. A
/// TLS one is handed out once its handshake is done (within `handshake`), on a task of its own so a slow client holds
/// up no one.
fn accept(
    listener: TcpListener,
    tls: Option<TlsAcceptor>,
    handshake: Duration,
    limit: usize,
) -> (mpsc::Receiver<Connection>, tokio::task::JoinHandle<()>) {
    let limit = Arc::new(Semaphore::new(limit));
    let (tx, incoming) = mpsc::channel::<Connection>(16);
    let task = tokio::spawn(async move {
        loop {
            let Ok(permit) = Arc::clone(&limit).acquire_owned().await else {
                return;
            };
            let (tcp, peer) = match listener.accept().await {
                Ok(connection) => connection,
                Err(err) => {
                    log::debug!("accept: {err}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            };
            let Some(acceptor) = tls.clone() else {
                if tx.send((Box::new(tcp), permit)).await.is_err() {
                    return;
                }
                continue;
            };
            let tx = tx.clone();
            tokio::spawn(async move {
                match tokio::time::timeout(handshake, acceptor.accept(tcp)).await {
                    Ok(Ok(tls)) => {
                        let _ = tx.send((Box::new(tls), permit)).await;
                    }
                    Ok(Err(err)) => log::debug!("TLS handshake with {peer}: {err}"),
                    Err(_) => log::debug!("TLS handshake with {peer} timed out"),
                }
            });
        }
    });
    (incoming, task)
}

/// Serves `app` on the `incoming` connections until `shutdown`, closing one that takes longer than `header_timeout`
/// to send a request's headers (idle keep-alive included). Then gives the requests in progress `STOP_GRACE` to
/// finish and drops the rest.
async fn serve_http(
    mut incoming: mpsc::Receiver<Connection>,
    app: Router,
    header_timeout: Duration,
    shutdown: impl Future<Output = ()>,
) {
    let (stop_tx, stop) = watch::channel(false);
    let mut connections = tokio::task::JoinSet::new();
    let mut shutdown = std::pin::pin!(shutdown);
    loop {
        let (io, permit) = tokio::select! {
            () = &mut shutdown => break,
            Some(connection) = incoming.recv() => connection,
        };
        while connections.try_join_next().is_some() {}
        let service = TowerToHyperService::new(app.clone());
        let mut stop = stop.clone();
        let mut http = hyper::server::conn::http1::Builder::new();
        http.timer(TokioTimer::new())
            .header_read_timeout(header_timeout);
        connections.spawn(async move {
            let _permit = permit;
            let connection = http
                .serve_connection(TokioIo::new(io), service)
                .with_upgrades();
            let mut connection = std::pin::pin!(connection);
            tokio::select! {
                _ = connection.as_mut() => return,
                _ = stop.wait_for(|stop| *stop) => connection.as_mut().graceful_shutdown(),
            }
            let _ = connection.await;
        });
    }
    drop(incoming);
    let _ = stop_tx.send(true);
    let finished = async { while connections.join_next().await.is_some() {} };
    if tokio::time::timeout(STOP_GRACE, finished).await.is_err() {
        log::info!("dropping {} HTTP connections still open", connections.len());
    }
}

#[allow(clippy::too_many_arguments)]
async fn serve_built(
    shared: Arc<Shared>,
    tx: mpsc::UnboundedSender<Msg>,
    rx: mpsc::UnboundedReceiver<Msg>,
    listener: TcpListener,
    opcua: Option<TcpListener>,
    tls: Option<TlsAcceptor>,
    mqtt: Option<rumqttc::MqttOptions>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), String> {
    let handshake = ms(shared.config.hello_timeout_ms);
    let service = TagService::new(Arc::clone(&shared), tx.clone());
    let service_task = tokio::spawn(service.run(rx));
    let next_id = Arc::new(AtomicU64::new(1));
    let opcua = match opcua {
        Some(listener) => Some(crate::opcua::start(
            Arc::clone(&shared),
            tx.clone(),
            Arc::clone(&next_id),
            listener,
        )?),
        None => None,
    };

    let (closing_tx, closing) = watch::channel(false);
    let state = AppState {
        shared,
        tx: tx.clone(),
        next_id,
        closing,
        open: Arc::new(AtomicUsize::new(0)),
    };
    let limit = state.shared.config.max_sessions + HTTP_HEADROOM;
    let mqtt = mqtt.map(|options| tokio::spawn(crate::mqtt::run(state.clone(), options)));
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
        .route("/ws", get(crate::ws::upgrade))
        .layer(cors)
        .with_state(state);
    let signal = async move {
        shutdown.await;
        let _ = closing_tx.send(true); // the WebSockets close, so the graceful shutdown can finish
    };
    let (incoming, accepting) = accept(listener, tls, handshake, limit);
    serve_http(incoming, app, handshake, signal).await;
    accepting.abort();
    if let Some(opcua) = opcua {
        opcua.stop().await;
    }
    if let Some(mqtt) = mqtt {
        // its goodbye (NDEATH) goes out while the PLCs are still served
        let _ = tokio::time::timeout(2 * crate::mqtt::STOP_TIMEOUT, mqtt).await;
    }
    let (done_tx, done_rx) = oneshot::channel();
    if tx.send(Msg::Stop(done_tx)).is_ok() {
        let _ = done_rx.await;
    }
    let _ = service_task.await;
    Ok(())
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
    opcua_addr: Option<SocketAddr>,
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
        let mqtt = mqtt_options(&config)?;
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
                    let listeners = async {
                        let listener = TcpListener::bind((host.as_str(), port))
                            .await
                            .map_err(|e| format!("cannot listen on {host}:{port}: {e}"))?;
                        let opcua = crate::opcua::bind(&server.config).await?;
                        let addr = listener.local_addr().map_err(|e| e.to_string())?;
                        let opcua_addr = match &opcua {
                            Some(l) => Some(l.local_addr().map_err(|e| e.to_string())?),
                            None => None,
                        };
                        Ok::<_, String>((listener, opcua, addr, opcua_addr))
                    };
                    let (listener, opcua) = match listeners.await {
                        Ok((listener, opcua, addr, opcua_addr)) => {
                            let _ = ready_tx.send(Ok((addr, opcua_addr)));
                            (listener, opcua)
                        }
                        Err(error) => {
                            let _ = ready_tx.send(Err(error.clone()));
                            return Err(error);
                        }
                    };
                    serve_built(server, tx, rx, listener, opcua, tls, mqtt, async {
                        let _ = stop_rx.await;
                    })
                    .await
                })
            })
            .map_err(|e| e.to_string())?;
        let (addr, opcua_addr) = ready_rx
            .recv()
            .map_err(|_| "the server thread ended".to_owned())??;
        Ok(ServerHandle {
            addr,
            opcua_addr,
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

    /// The address the OPC UA server listens on, None without an `[opcua]` table.
    pub fn opcua_addr(&self) -> Option<SocketAddr> {
        self.opcua_addr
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

pub(crate) fn detail(status: StatusCode, message: &str) -> Response {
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
        .all(|w| w.state() == crate::kinds::PlcState::Connected);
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
    constant_time_eq(token.as_bytes(), given.as_bytes())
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
    axum::Json(diag::stats(&state.shared)).into_response()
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
    if shared.authenticate(secret).is_none() {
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
        "protocol": cfg.protocol,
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

pub(crate) fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}
