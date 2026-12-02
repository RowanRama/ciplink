//! The WebSocket protocol (v1, the protocol of ciplink-tagserver and `@ciplink/react`) on `/ws`: the first
//! northbound protocol on the [`TagService`]. Each connection says hello with a token, then its JSON requests are
//! run on the service's task, and its [`Outbox`] is the connection's [`Sink`].

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::response::Response;
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use indexmap::IndexMap;
use serde_json::{Map, Value as Json, json};
use tokio::sync::{Notify, watch};

use crate::config::py_repr;
use crate::kinds::PlcState;
use crate::server::{AppState, detail, ms};
use crate::tagservice::{ClientId, Momentary, Msg, Sink, TagInfo, TagService, Update};
use crate::worker::WriteResult;

/// The protocol version.
pub const PROTOCOL: u64 = 1;
/// What `welcome` says the server supports.
pub const FEATURES: [&str; 4] = ["info", "momentary", "readback", "errors"];
/// Control messages a connection may have queued; one more closes it (a client that does not read).
pub const CONTROL_MAX: usize = 1000;
/// Their total size: a message past it closes the connection (one message alone always fits).
pub const CONTROL_MAX_BYTES: usize = 4 * MAX_MESSAGE_BYTES;
/// How much of a bad message an error reply quotes.
const QUOTE_MAX: usize = 100;
/// Largest WebSocket message (and frame) a client may send.
pub const MAX_MESSAGE_BYTES: usize = 1 << 20;
/// Client messages of one connection the service may have queued; one more closes the connection with 1008.
pub const MAX_INFLIGHT: usize = 256;
/// Their total size: one more byte closes the connection with 1008.
pub const MAX_INFLIGHT_BYTES: usize = 4 * MAX_MESSAGE_BYTES;

// ------------------------------------------------------------------------------------------------ outbox

/// What the service queues for one connection: control messages (ack, info, status, meta, error) sent in order,
/// then one values message with everything pending. Values are queued serialized: a value is serialized once,
/// however many connections it goes to.
#[derive(Default)]
pub struct Outbox {
    queue: Mutex<Queue>,
    notify: Notify,
    /// Client messages handed to the service and not handled yet.
    pub inflight: AtomicUsize,
    /// Their size in bytes.
    pub inflight_bytes: AtomicUsize,
}

#[derive(Default)]
struct Queue {
    control: VecDeque<String>,
    /// the bytes of `control`
    control_bytes: usize,
    values: IndexMap<String, Arc<str>>,
    close: Option<(u16, &'static str)>,
}

/// What the sender does next.
#[derive(Debug, PartialEq)]
pub enum Next {
    /// Send these messages.
    Send(Vec<String>),
    /// Close the connection with this code and reason.
    Close(u16, &'static str),
}

impl Outbox {
    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues a control message; past [`CONTROL_MAX`] or [`CONTROL_MAX_BYTES`] the connection is closed instead.
    pub fn send(&self, message: Json) {
        let text = message.to_string();
        {
            let mut queue = self.lock();
            let full = queue.control.len() >= CONTROL_MAX
                || (!queue.control.is_empty()
                    && queue.control_bytes + text.len() > CONTROL_MAX_BYTES);
            if full {
                queue
                    .close
                    .get_or_insert((1008, "too many messages queued"));
            } else {
                queue.control_bytes += text.len();
                queue.control.push_back(text);
            }
        }
        self.notify.notify_one();
    }

    /// Queues the latest entries (serialized `[value, quality, t, error]`) of several names at once, so the sender
    /// never splits them across values messages.
    pub fn push_all(&self, entries: Vec<(String, Arc<str>)>) {
        if entries.is_empty() {
            return;
        }
        self.lock().values.extend(entries);
        self.notify.notify_one();
    }

    /// Whether the connection is to be closed.
    pub fn closing(&self) -> bool {
        self.lock().close.is_some()
    }

    /// Closes the connection; what is still queued is dropped.
    pub fn close(&self, code: u16, reason: &'static str) {
        self.lock().close.get_or_insert((code, reason));
        self.notify.notify_one();
    }

    /// Waits for messages, then takes them: the control messages, then a values message if any are pending; once
    /// closed, only the close.
    pub async fn next(&self) -> Next {
        loop {
            {
                let mut queue = self.lock();
                if let Some((code, reason)) = queue.close {
                    return Next::Close(code, reason);
                }
                let mut out: Vec<String> = queue.control.drain(..).collect();
                queue.control_bytes = 0;
                if !queue.values.is_empty() {
                    let mut text = String::from(r#"{"op":"values","d":{"#);
                    for (i, (name, entry)) in
                        std::mem::take(&mut queue.values).into_iter().enumerate()
                    {
                        if i > 0 {
                            text.push(',');
                        }
                        text.push_str(&Json::String(name).to_string());
                        text.push(':');
                        text.push_str(&entry);
                    }
                    text.push_str("}}");
                    out.push(text);
                }
                if !out.is_empty() {
                    return Next::Send(out);
                }
            }
            self.notify.notified().await;
        }
    }

    /// The control messages queued (taken).
    #[cfg(test)]
    pub(crate) fn take_control(&self) -> Vec<Json> {
        self.lock()
            .control
            .drain(..)
            .map(|m| serde_json::from_str(&m).unwrap_or(Json::Null))
            .collect()
    }

    /// The values queued, serialized.
    #[cfg(test)]
    pub(crate) fn queued_values(&self) -> IndexMap<String, Arc<str>> {
        self.lock().values.clone()
    }

    /// Drops the values queued.
    #[cfg(test)]
    pub(crate) fn clear_values(&self) {
        self.lock().values.clear();
    }
}

/// PLC name -> state, as `welcome` and `status` send them.
fn states_json(states: &[(String, PlcState)]) -> Map<String, Json> {
    states
        .iter()
        .map(|(name, state)| (name.clone(), json!(state)))
        .collect()
}

impl Sink for Outbox {
    fn values(&self, updates: Vec<(String, Arc<Update>)>) {
        self.push_all(
            updates
                .into_iter()
                .map(|(name, update)| (name, update.json()))
                .collect(),
        );
    }

    fn info(&self, info: Vec<(String, TagInfo)>) {
        let d: Map<String, Json> = info
            .into_iter()
            .map(|(name, info)| (name, info.to_json()))
            .collect();
        self.send(json!({"op": "info", "d": d}));
    }

    fn status(&self, states: &[(String, PlcState)]) {
        self.send(json!({"op": "status", "plcs": states_json(states)}));
    }

    fn meta(&self, plc: &str) {
        self.send(json!({"op": "meta", "plc": plc}));
    }

    fn write_done(&self, reply_to: Json, result: &WriteResult) {
        self.send(json!({
            "op": "ack", "id": reply_to, "ok": result.ok, "error": result.error, "kind": result.kind,
            "value": result.value,
        }));
    }
}

// ------------------------------------------------------------------------------------------------ requests

/// Python's `str()` of a JSON value, for names that are not strings.
fn py_str(value: &Json) -> String {
    match value {
        Json::Null => "None".into(),
        Json::Bool(true) => "True".into(),
        Json::Bool(false) => "False".into(),
        Json::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Python's `repr()` of a JSON value in error messages.
fn py_value_repr(value: &Json) -> String {
    match value {
        Json::String(s) => py_repr(s),
        other => py_str(other),
    }
}

/// One client message, run on the service; a bad one gets an error message.
pub fn handle(service: &mut TagService, id: ClientId, outbox: &Outbox, text: &str) {
    if service.token(id).is_none() {
        return; // closed meanwhile
    }
    let msg: Json = match serde_json::from_str(text) {
        Ok(msg) => msg,
        Err(err) => {
            outbox.send(json!({"op": "error", "id": null, "error": err.to_string()}));
            return;
        }
    };
    let Json::Object(msg) = msg else {
        let quote = match text.char_indices().nth(QUOTE_MAX) {
            Some((end, _)) => format!("{}...", py_repr(&text[..end])),
            None => py_repr(text),
        };
        outbox.send(json!({"op": "error", "id": null, "error": format!("{quote}: not an object")}));
        return;
    };
    let msg_id = msg.get("id").cloned().unwrap_or(Json::Null);
    if let Err(error) = request(service, id, &msg, outbox) {
        outbox.send(json!({"op": "error", "id": msg_id, "error": error}));
    }
}

/// The names of a `sub` as strings; the first one that is no string, or does not resolve, is the error.
fn names(service: &TagService, tags: &Json) -> Result<Vec<String>, String> {
    let Json::Array(items) = tags else {
        return Err("tags must be a list".into());
    };
    let max = service.shared().config.max_tags_per_sub;
    if items.len() > max {
        return Err(format!("at most {max} tags per subscription"));
    }
    items
        .iter()
        .map(|item| match item {
            Json::String(name) => service.qualify(name).map(|_| name.clone()),
            _ => Err("tag names must be strings".into()),
        })
        .collect()
}

fn request(
    service: &mut TagService,
    id: ClientId,
    msg: &Map<String, Json>,
    outbox: &Outbox,
) -> Result<(), String> {
    let field = |key: &str| {
        msg.get(key)
            .ok_or_else(|| format!("missing field {}", py_repr(key)))
    };
    let msg_id = msg.get("id").cloned().unwrap_or(Json::Null);
    match field("op")? {
        Json::String(op) if op == "sub" => {
            let (tags, page) = (
                msg.get("tags").filter(|t| !t.is_null()),
                msg.get("page").filter(|p| !p.is_null()),
            );
            if tags.is_none() && page.is_none() {
                return Err("missing field 'tags'".into());
            }
            let sub_id = field("id")?.clone();
            let tier = match msg.get("tier") {
                None => 1,
                Some(t) => match t.as_f64() {
                    Some(x) if x == 1.0 || x == 2.0 || x == 3.0 => x as u8,
                    _ => return Err("tier must be 1, 2 or 3".into()),
                },
            };
            let page = match page {
                None => None,
                Some(Json::String(p)) => Some(p.clone()),
                Some(_) => return Err("page must be a string".into()),
            };
            let names = tags.map(|t| names(service, t)).transpose()?;
            service.subscribe(
                id,
                &sub_id.to_string(),
                names.as_deref(),
                tier,
                page.as_deref(),
            )?;
            outbox.send(json!({"op": "ack", "id": msg_id, "ok": true, "error": null}));
        }
        Json::String(op) if op == "unsub" => {
            let sub_id = field("id")?.clone();
            let ok = service.unsubscribe(id, &sub_id.to_string());
            outbox.send(json!({"op": "ack", "id": msg_id, "ok": ok, "error": if ok { Json::Null } else { json!("unknown id") }}));
        }
        Json::String(op) if op == "write" => {
            let write_id = field("id")?.clone();
            let tag = msg.get("tag").cloned().unwrap_or(Json::Null);
            let value = msg.get("value").cloned().unwrap_or(Json::Null);
            write(service, id, write_id, &tag, &value, None);
        }
        Json::String(op) if op == "momentary" => {
            let action = field("action")?;
            let tag = msg.get("tag").cloned().unwrap_or(Json::Null);
            match action.as_str() {
                Some("hold") => {
                    if let Json::String(name) = &tag {
                        service.hold(id, name);
                    }
                }
                Some(a @ ("press" | "release")) => {
                    let write_id = field("id")?.clone();
                    let momentary = if a == "press" {
                        Momentary::Press
                    } else {
                        Momentary::Release
                    };
                    write(
                        service,
                        id,
                        write_id,
                        &tag,
                        &json!(a == "press"),
                        Some(momentary),
                    );
                }
                _ => return Err(format!("unknown action {}", py_value_repr(action))),
            }
        }
        op => return Err(format!("unknown op {}", py_value_repr(op))),
    }
    Ok(())
}

/// A write, press or release; a name that is no string is refused.
fn write(
    service: &mut TagService,
    id: ClientId,
    write_id: Json,
    tag: &Json,
    value: &Json,
    momentary: Option<Momentary>,
) {
    match tag {
        Json::String(name) => service.write(id, Some(write_id), name, value, momentary),
        other => service.refuse(
            id,
            Some(write_id),
            &py_str(other),
            value,
            momentary,
            "tag names must be strings",
        ),
    }
}

// ------------------------------------------------------------------------------------------------ connections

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

/// `GET /ws`: the upgrade, refused with 503 past `max_sessions`.
pub(crate) async fn upgrade(State(state): State<AppState>, upgrade: WebSocketUpgrade) -> Response {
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

async fn close(sink: &mut SplitSink<WebSocket, Message>, code: u16, reason: &str, wait: Duration) {
    let frame = CloseFrame {
        code,
        reason: reason.into(),
    };
    let _ = tokio::time::timeout(wait, sink.send(Message::Close(Some(frame)))).await;
}

/// One client: `hello` first (else closed with 4401, or 1008 after `hello_timeout_ms`), then messages to the
/// service and the outbox to the client. The server pings; a client not heard from for `idle_timeout_ms` is
/// dropped, as is one that does not take a message within `send_timeout_ms`.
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
        .and_then(|h| {
            state
                .shared
                .authenticate(h.get("token").and_then(Json::as_str))
        });
    let Some(token) = token else {
        close(&mut sink, 4401, "", send_timeout).await;
        return;
    };
    let id = state.next_id.fetch_add(1, Ordering::Relaxed);
    let outbox = Arc::new(Outbox::default());
    outbox.send(json!({
        "op": "welcome",
        "v": PROTOCOL,
        "plcs": states_json(&state.shared.states()),
        "write": !token.write.is_empty(),
        "features": FEATURES,
    }));
    let client: Arc<dyn Sink> = Arc::clone(&outbox) as Arc<dyn Sink>;
    if state.tx.send(Msg::Open(id, token, client)).is_err() {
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
                        let outbox = Arc::clone(&outbox);
                        let text = text.to_string();
                        let _ = state.tx.send(Msg::Call(Box::new(move |service| {
                            outbox.inflight.fetch_sub(1, Ordering::Relaxed);
                            outbox.inflight_bytes.fetch_sub(text.len(), Ordering::Relaxed);
                            handle(service, id, &outbox, &text);
                        })));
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
