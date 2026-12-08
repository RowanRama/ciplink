//! The classic S7comm protocol state on the session core (`S7`) and the public [`S7Driver`].

use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::address::Address;
use super::pdu::{
    self, Confirm, Item, Negotiated, Reply, TPKT_HEADER, WireError, header_message, item_message,
};
use super::plan::{Limits, pack_reads, pack_writes, read_items, write_items};
use super::value::{decode, encode};
use crate::cip::TagResult;
use crate::s7plus::values::bad_value;
use crate::session::{Protocol, Session, SessionOptions, Traffic};
use crate::transport::tcp_stream;
use crate::{CommKind, Error, ErrorKind, Result, TagError, Value};

/// The ISO-on-TCP port (RFC 1006).
pub const DEFAULT_PORT: u16 = 102;

/// Options of an [`S7Driver`]. JSON: an object of these fields, durations in seconds, missing ones default.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct S7Options {
    /// Timeout of the TCP connect and of each reply. Default 5 s.
    #[serde(with = "crate::json::secs")]
    pub socket_timeout: Duration,
    /// Rack of the CPU (0 to 7). Default 0.
    pub rack: u8,
    /// Slot of the CPU (0 to 31): 2 on an S7-300, 1 on an S7-1200 / S7-1500 (0 works too on most), as in the
    /// hardware configuration on an S7-400. Default 1.
    pub slot: u8,
    /// Connection type, the high byte of the remote TSAP: 1 PG (programming device, the default), 2 OP
    /// (operator panel), 3 S7 basic. A CPU has a few connections of each type.
    pub connection_type: u8,
    /// The local (calling) TSAP. Default 0x0100.
    pub local_tsap: u16,
    /// The remote (called) TSAP, instead of the one made of `connection_type`, `rack` and `slot` (for a LOGO! or
    /// an S7-200 behind a CP, or a configured connection). Default None.
    pub remote_tsap: Option<u16>,
    /// The PDU size asked for in setup communication; the CPU answers with what it supports (240 on an S7-300,
    /// 480 or 960 on newer CPUs). Default 960.
    pub pdu_size: u16,
    /// Most items in one Read Var or Write Var request. Default 20.
    pub max_items: u16,
}

impl Default for S7Options {
    fn default() -> Self {
        S7Options {
            socket_timeout: Duration::from_secs(5),
            rack: 0,
            slot: 1,
            connection_type: 1,
            local_tsap: 0x0100,
            remote_tsap: None,
            pdu_size: 960,
            max_items: 20,
        }
    }
}

impl S7Options {
    /// The remote TSAP: `remote_tsap`, else `connection_type << 8 | rack * 32 + slot`.
    pub fn called_tsap(&self) -> u16 {
        self.remote_tsap.unwrap_or(
            (u16::from(self.connection_type) << 8)
                | (u16::from(self.rack) * 32)
                | u16::from(self.slot),
        )
    }
}

/// The CPU's identity from its system status lists (SZL 0x0111 and 0x011C); None for what the CPU does not
/// report. JSON: an object of these fields.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CpuInfo {
    /// Order number (MLFB) of the module, e.g. `6ES7 315-2EH14-0AB0`.
    pub order_number: Option<String>,
    /// Firmware version, e.g. `V3.2.6`.
    pub firmware: Option<String>,
    /// Module type name, e.g. `CPU 315-2 PN/DP`.
    pub module_type: Option<String>,
    /// Module name from the hardware configuration.
    pub module_name: Option<String>,
    /// Name of the automation system (station).
    pub station_name: Option<String>,
    /// Serial number of the module.
    pub serial_number: Option<String>,
    /// The negotiated PDU size.
    pub pdu_size: u16,
}

// ------------------------------------------------------------------------------------------------ state

/// The facts accessors read without waiting.
pub(crate) struct S7Facts {
    socket_timeout: Duration,
    negotiated: Option<Negotiated>,
}

/// The classic S7 protocol state: the TCP link and what setup communication negotiated.
pub(crate) struct S7 {
    host: String,
    port: u16,
    options: S7Options,
    stream: Option<TcpStream>,
    /// The TPDU size the CC confirmed.
    tpdu: usize,
    negotiated: Option<Negotiated>,
    reference: u16,
    /// Mirrors `stream.is_some()` for [`S7Driver::connected`] without the lock.
    opened: Arc<AtomicBool>,
    traffic: Arc<Traffic>,
}

fn failed(tag: &str, data_type: Option<String>, error: TagError) -> TagResult {
    TagResult {
        tag: tag.to_owned(),
        value: None,
        data_type,
        error: Some(error),
    }
}

/// Whether a tag's value is a list: it gives a count (`{n}`, `{1}` too), not only one of more than 1.
fn is_list(tag: &str, address: &Address) -> bool {
    address.count > 1 || tag.trim_end().ends_with('}')
}

/// The data type name of a result: the type, with `[count]` for a list.
fn type_name(address: &Address, list: bool) -> String {
    match address.count {
        1 if list => format!("{}[1]", address.data_type.name()),
        _ => address.type_name(),
    }
}

/// One item of a Read Var reply: its data or its return code.
type ItemData = std::result::Result<Vec<u8>, u8>;

/// A malformed reply: counted, and a protocol CommError.
fn bad_frame(traffic: &Traffic, e: &dyn fmt::Display) -> Error {
    traffic.bad_frame();
    Error::comm(CommKind::Protocol, format!("S7 reply malformed: {e}"))
}

/// The error of a request the CPU answered with an error class and code in its header.
fn header_error(error: u16) -> TagError {
    let kind = match error {
        0x8104 => ErrorKind::Access,
        0x8500 => ErrorKind::BadRequest,
        _ => ErrorKind::Device,
    };
    TagError::new(header_message(error), kind)
}

/// The error of an item return code.
fn item_error(tag: &str, code: u8, write: bool) -> TagError {
    let kind = match code {
        0x03 => ErrorKind::Access,
        0x05 | 0x0A => ErrorKind::NotFound,
        0x06 => ErrorKind::BadRequest,
        0x07 if write => ErrorKind::BadValue,
        0x07 => ErrorKind::BadRequest,
        _ => ErrorKind::Device,
    };
    TagError::new(
        format!(
            "'{tag}': {} (S7 item return code 0x{code:02X})",
            item_message(code)
        ),
        kind,
    )
}

impl S7 {
    fn set_link(&mut self, stream: Option<TcpStream>) {
        if let Some(old) = self.stream.take() {
            let _ = old.shutdown(Shutdown::Both);
        }
        self.opened.store(stream.is_some(), Ordering::SeqCst);
        self.stream = stream;
        if self.stream.is_none() {
            self.negotiated = None;
        }
    }

    fn limits(&self) -> Limits {
        Limits {
            pdu: usize::from(self.negotiated.map_or(240, |n| n.pdu_size)),
            max_items: usize::from(self.options.max_items),
        }
    }

    fn next_reference(&mut self) -> u16 {
        self.reference = self.reference.wrapping_add(1).max(1);
        self.reference
    }

    /// Reads one TPKT frame whole.
    fn read_frame(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
        let mut header = [0u8; TPKT_HEADER];
        stream.read_exact(&mut header)?;
        let len = pdu::tpkt_length(&header).map_err(io::Error::other)?;
        let mut frame = vec![0u8; len];
        frame[..TPKT_HEADER].copy_from_slice(&header);
        stream.read_exact(&mut frame[TPKT_HEADER..])?;
        Ok(frame)
    }

    /// Sends one PDU and returns the reply PDU (its DT frames joined). Every failure drops the link: the session
    /// reconnects.
    fn transact(&mut self, request: &[u8]) -> Result<Vec<u8>> {
        self.exchange(request).map_err(|(error, _)| error)
    }

    /// [`transact`](Self::transact), the error telling whether the request went out: false when it did not (not
    /// connected, or the send failed before its last byte), so the CPU cannot have acted on it; true when it was
    /// sent and the reply is missing or bad, so a write may have been applied.
    fn exchange(&mut self, request: &[u8]) -> std::result::Result<Vec<u8>, (Error, bool)> {
        let timeout = self.options.socket_timeout;
        let endpoint = format!("{}:{}", self.host, self.port);
        let traffic = Arc::clone(&self.traffic);
        let Some(stream) = self.stream.as_mut() else {
            return Err((
                Error::comm(CommKind::NotConnected, "not connected: call open() first"),
                false,
            ));
        };
        let frames = pdu::dt_frames(request, self.tpdu);
        let start = Instant::now();
        traffic.sent(&frames);
        if let Err(e) = stream.write_all(&frames).and_then(|()| stream.flush()) {
            self.set_link(None);
            return Err((
                Error::comm(CommKind::of_io(&e), format!("S7 send failed: {e}")),
                false,
            ));
        }
        let result = (|| -> Result<Vec<u8>> {
            let mut raw = Vec::new();
            let mut reply = Vec::new();
            loop {
                let frame = Self::read_frame(stream).map_err(|e| match CommKind::of_io(&e) {
                    CommKind::Timeout => {
                        traffic.timeout();
                        Error::comm(
                            CommKind::Timeout,
                            format!(
                                "no reply from {endpoint} within {} s",
                                timeout.as_secs_f64()
                            ),
                        )
                    }
                    CommKind::Other if e.kind() == io::ErrorKind::Other => bad_frame(&traffic, &e),
                    kind => Error::comm(kind, format!("S7 connection broken: {e}")),
                })?;
                let (payload, eot) =
                    pdu::dt_payload(&frame).map_err(|e| bad_frame(&traffic, &e))?;
                reply.extend_from_slice(payload);
                raw.extend_from_slice(&frame);
                if eot {
                    break;
                }
                if reply.len() > usize::from(u16::MAX) {
                    return Err(bad_frame(&traffic, &"S7 reply longer than any PDU"));
                }
            }
            traffic.received(&raw, start.elapsed());
            let sent = u16::from_be_bytes([request[4], request[5]]);
            match pdu::parse_reply(&reply) {
                Ok(r) if r.reference == sent => {}
                Ok(_) => {
                    return Err(bad_frame(
                        &traffic,
                        &"the reply does not answer the request (PDU reference)",
                    ));
                }
                Err(e) => return Err(bad_frame(&traffic, &e)),
            }
            Ok(reply)
        })();
        result.map_err(|error| {
            self.set_link(None);
            (error, true)
        })
    }

    fn bad(&self, e: WireError) -> Error {
        bad_frame(&self.traffic, &e)
    }

    /// TCP, the COTP connection with the TSAPs, setup communication. Ok(false): the CPU refused the COTP
    /// connection, with a DR or by resetting or closing the TCP connection (an S7-1500 with a wrong TSAP).
    fn connect(&mut self) -> Result<bool> {
        self.set_link(None);
        let timeout = self.options.socket_timeout;
        let mut stream = tcp_stream(&self.host, self.port, Some(timeout))?;
        let cotp = |e: &dyn fmt::Display| {
            Error::comm(CommKind::Connect, format!("S7 COTP connect failed: {e}"))
        };
        stream
            .set_read_timeout(Some(timeout))
            .and_then(|()| stream.set_write_timeout(Some(timeout)))
            .map_err(|e| cotp(&e))?;
        let tsap = self.options.called_tsap();
        let refused = |how: &str| {
            log::warn!(
                "S7 {}:{} refused the connection to TSAP 0x{tsap:04X} (rack {}, slot {}){how}: check rack and slot",
                self.host,
                self.port,
                self.options.rack,
                self.options.slot
            );
            Ok(false)
        };
        // a CPU answers a TSAP it does not have with a DR, or (an S7-1500) by resetting the TCP connection
        let reset = |e: &io::Error| {
            matches!(
                e.kind(),
                io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::UnexpectedEof
            )
        };
        let frame = match stream
            .write_all(&pdu::connect_request(self.options.local_tsap, tsap))
            .and_then(|()| Self::read_frame(&mut stream))
        {
            Ok(frame) => frame,
            Err(e) if reset(&e) => return refused(" by closing the TCP connection"),
            Err(e) => return Err(cotp(&e)),
        };
        let tpdu = match pdu::parse_confirm(&frame).map_err(|e| cotp(&e))? {
            Confirm::Accepted { tpdu } => tpdu,
            Confirm::Refused => return refused(""),
        };
        self.tpdu = tpdu;
        self.set_link(Some(stream));
        let reference = self.next_reference();
        let reply = self.transact(&pdu::setup_request(reference, 1, self.options.pdu_size))?;
        let negotiated = (|| {
            let r = pdu::parse_reply(&reply).map_err(|e| self.bad(e))?;
            if r.error != 0 {
                return Err(Error::comm(CommKind::Refused, header_message(r.error)));
            }
            let n = pdu::parse_setup(r.param).map_err(|e| self.bad(e))?;
            if n.pdu_size < 64 {
                return Err(Error::comm(
                    CommKind::Protocol,
                    format!(
                        "S7 setup communication negotiated a PDU of {} bytes",
                        n.pdu_size
                    ),
                ));
            }
            Ok(n)
        })()
        .inspect_err(|_| self.set_link(None))?;
        log::debug!(
            "S7 {}:{}: PDU {} bytes, TPDU {tpdu}, AmQ {}/{}",
            self.host,
            self.port,
            negotiated.pdu_size,
            negotiated.amq_calling,
            negotiated.amq_called
        );
        self.negotiated = Some(negotiated);
        Ok(true)
    }

    /// One request of `items`: per item its data or its error; Ok(Err) for an error class in the header.
    fn read_request(&mut self, items: &[Item]) -> Result<Result<Vec<ItemData>, u16>> {
        let reference = self.next_reference();
        let reply = self.transact(&pdu::read_request(reference, items))?;
        self.parse(&reply, |r| pdu::parse_read_reply(r, items.len()))
    }

    /// The parsed reply, Ok(Err) for an error class; a malformed reply drops the link.
    fn parse<T>(
        &mut self,
        reply: &[u8],
        f: impl FnOnce(&Reply<'_>) -> std::result::Result<T, WireError>,
    ) -> Result<std::result::Result<T, u16>> {
        let parsed = pdu::parse_reply(reply).and_then(|r| {
            if r.error != 0 {
                Ok(Err(r.error))
            } else {
                f(&r).map(Ok)
            }
        });
        parsed.map_err(|e| {
            let error = self.bad(e);
            self.set_link(None);
            error
        })
    }

    fn read_tags(&mut self, tags: &[&str]) -> Result<Vec<TagResult>> {
        let limits = self.limits();
        let max = limits.max_read_bytes();
        let mut results: Vec<Option<TagResult>> = vec![None; tags.len()];
        let mut targets: Vec<(usize, Address)> = Vec::new();
        let mut items: Vec<Item> = Vec::new();
        let mut owner: Vec<usize> = Vec::new();
        for (i, tag) in tags.iter().enumerate() {
            match Address::parse(tag) {
                Ok(address) => {
                    for item in read_items(&address, max) {
                        items.push(item);
                        owner.push(targets.len());
                    }
                    targets.push((i, address));
                }
                Err(error) => results[i] = Some(failed(tag, None, error)),
            }
        }
        let mut data: Vec<Vec<u8>> = vec![Vec::new(); targets.len()];
        let mut errors: Vec<Option<TagError>> = vec![None; targets.len()];
        for group in pack_reads(&items, limits) {
            if group.clone().all(|k| errors[owner[k]].is_some()) {
                continue;
            }
            match self.read_request(&items[group.clone()])? {
                Ok(replies) => {
                    for (k, reply) in group.zip(replies) {
                        let t = owner[k];
                        match reply {
                            Ok(bytes) if bytes.len() == items[k].bytes() => {
                                data[t].extend(bytes);
                            }
                            Ok(_) => {
                                self.traffic.bad_frame();
                                errors[t].get_or_insert_with(|| {
                                    TagError::comm(
                                        CommKind::Protocol,
                                        format!(
                                            "'{}': the reply has the wrong length",
                                            tags[targets[t].0]
                                        ),
                                    )
                                });
                            }
                            Err(code) => {
                                errors[t].get_or_insert_with(|| {
                                    item_error(tags[targets[t].0], code, false)
                                });
                            }
                        }
                    }
                }
                Err(error) => {
                    for k in group {
                        errors[owner[k]].get_or_insert_with(|| header_error(error));
                    }
                }
            }
        }
        for (t, (i, address)) in targets.iter().enumerate() {
            let tag = tags[*i];
            let list = is_list(tag, address);
            let type_name = type_name(address, list);
            let value = match errors[t].take() {
                Some(error) => Err(error),
                None => decode(address, &data[t]),
            };
            results[*i] = Some(match value {
                Err(error) => failed(tag, Some(type_name), error),
                Ok(value) => TagResult {
                    tag: tag.to_owned(),
                    value: Some(if list && address.count == 1 {
                        Value::Array(vec![value])
                    } else {
                        value
                    }),
                    data_type: Some(type_name),
                    error: None,
                },
            });
        }
        Ok(results.into_iter().flatten().collect())
    }

    fn write_tags(&mut self, entries: &[(&str, Value)]) -> Result<Vec<TagResult>> {
        let max = self.limits().max_write_bytes();
        let mut results: Vec<Option<TagResult>> = vec![None; entries.len()];
        let mut pieces: Vec<(Item, Vec<u8>)> = Vec::new();
        let mut owner: Vec<usize> = Vec::new();
        let mut targets: Vec<(usize, String)> = Vec::new();
        for (i, (tag, value)) in entries.iter().enumerate() {
            let address = match Address::parse(tag) {
                Ok(address) => address,
                Err(error) => {
                    results[i] = Some(failed(tag, None, error));
                    continue;
                }
            };
            let list = is_list(tag, &address);
            let type_name = type_name(&address, list);
            // `{1}`: a list of one value
            let one = match value {
                Value::Array(items) if list && address.count == 1 && items.len() == 1 => &items[0],
                _ if list && address.count == 1 => {
                    let error = bad_value(tag, value, "expected a list of 1 value");
                    results[i] = Some(failed(tag, Some(type_name), error));
                    continue;
                }
                _ => value,
            };
            match encode(tag, &address, one) {
                Ok(bytes) => {
                    for piece in write_items(&address, &bytes, max) {
                        pieces.push(piece);
                        owner.push(targets.len());
                    }
                    targets.push((i, type_name));
                }
                Err(error) => results[i] = Some(failed(tag, Some(type_name), error)),
            }
        }
        let lengths: Vec<usize> = pieces.iter().map(|(_, d)| d.len()).collect();
        let mut errors: Vec<Option<TagError>> = vec![None; targets.len()];
        let groups = pack_writes(&lengths, self.limits());
        for (n, group) in groups.iter().enumerate() {
            let reference = self.next_reference();
            let request = pdu::write_request(reference, &pieces[group.clone()]);
            let outcome = self.exchange(&request).and_then(|reply| {
                self.parse(&reply, |r| pdu::parse_write_reply(r, group.len()))
                    .map_err(|error| (error, true))
            });
            match outcome {
                Ok(Ok(codes)) => {
                    for (k, code) in group.clone().zip(codes) {
                        if code != pdu::ITEM_OK {
                            let t = owner[k];
                            let tag = entries[targets[t].0].0;
                            errors[t].get_or_insert_with(|| item_error(tag, code, true));
                        }
                    }
                }
                Ok(Err(error)) => {
                    for k in group.clone() {
                        errors[owner[k]].get_or_insert_with(|| header_error(error));
                    }
                }
                // nothing was sent: the call fails as a read would
                Err((error, false)) if n == 0 => return Err(error),
                // the link was lost mid-call, or the reply to a request sent is missing: Ok, so the caller sees which
                // items were applied, which may have been and which were not sent
                Err((error, sent)) => {
                    let sent_before = group.start;
                    for (t, slot) in errors.iter_mut().enumerate() {
                        let first = owner.iter().position(|&o| o == t).unwrap_or(0);
                        let last = owner.iter().rposition(|&o| o == t).unwrap_or(0);
                        if slot.is_some() || last < sent_before {
                            continue;
                        }
                        let tag = entries[targets[t].0].0;
                        // partly written by an earlier request, or in the request sent
                        let in_flight = first < group.start || (sent && first < group.end);
                        let message = if in_flight {
                            format!("{error} (the write may have been applied)")
                        } else {
                            format!("'{tag}': not sent: {error}")
                        };
                        *slot = Some(TagError {
                            comm: error.comm_kind(),
                            ..TagError::new(message, ErrorKind::Comm)
                        });
                    }
                    break;
                }
            }
        }
        for (t, (i, type_name)) in targets.into_iter().enumerate() {
            let (tag, value) = &entries[i];
            results[i] = Some(match errors[t].take() {
                Some(error) => failed(tag, Some(type_name), error),
                None => TagResult {
                    tag: (*tag).to_owned(),
                    value: Some(value.clone()),
                    data_type: Some(type_name),
                    error: None,
                },
            });
        }
        Ok(results.into_iter().flatten().collect())
    }

    /// The first record of SZL `id` / `index`, None if the CPU has none.
    fn szl(&mut self, id: u16, index: u16) -> Result<Option<Vec<u8>>> {
        let reference = self.next_reference();
        let reply = self.transact(&pdu::szl_request(reference, id, index))?;
        let records = self.parse(&reply, pdu::parse_szl_reply)?;
        Ok(records.ok().flatten().and_then(|r| r.into_iter().next()))
    }

    fn cpu_info(&mut self) -> Result<CpuInfo> {
        let pdu_size = self.negotiated.map(|n| n.pdu_size).ok_or_else(|| {
            Error::comm(CommKind::NotConnected, "not connected: call open() first")
        })?;
        let field = |r: &Option<Vec<u8>>, range: std::ops::Range<usize>| {
            r.as_ref()
                .and_then(|r| r.get(range.start..range.end.min(r.len())))
                .and_then(pdu::szl_text)
        };
        // SZL 0x0111: one identification record: index, MLFB (20 chars), BGTyp, Ausbg, Ausbe
        let module = self.szl(0x0111, 0x0001)?;
        let firmware = self.szl(0x0111, 0x0007)?.and_then(|r| match r.get(24..28) {
            Some(&[b'V', major, minor, patch]) => Some(format!("V{major}.{minor}.{patch}")),
            _ => None,
        });
        // SZL 0x011C: one component identification record: index, then the name
        let mut component =
            |index: u16| -> Result<Option<String>> { Ok(field(&self.szl(0x011C, index)?, 2..34)) };
        Ok(CpuInfo {
            order_number: field(&module, 2..22),
            firmware,
            station_name: component(0x0001)?,
            module_name: component(0x0002)?,
            serial_number: component(0x0005)?,
            module_type: component(0x0007)?,
            pdu_size,
        })
    }
}

impl Protocol for S7 {
    type Facts = S7Facts;

    fn facts(&self, _: Option<&S7Facts>) -> S7Facts {
        S7Facts {
            socket_timeout: self.options.socket_timeout,
            negotiated: self.negotiated,
        }
    }

    fn endpoint(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    fn open(&mut self) -> Result<bool> {
        self.connect()
    }

    fn close(&mut self) -> Result<()> {
        self.set_link(None);
        Ok(())
    }

    fn drop_link(&mut self) {
        self.set_link(None);
    }

    fn connected(&self) -> bool {
        self.stream.is_some()
    }

    fn attach_traffic(&mut self, traffic: Arc<Traffic>) {
        self.traffic = traffic;
    }

    fn read(&mut self, tags: &[&str]) -> Result<Vec<TagResult>> {
        self.read_tags(tags)
    }

    fn write(&mut self, items: &[(&str, Value)]) -> Result<Vec<TagResult>> {
        self.write_tags(items)
    }

    /// A Read SZL of the module identification. Any reply to it proves the link, an error reply too (a LOGO! or
    /// an S7-200 may not serve SZL); only no reply, or a malformed one, drops it.
    fn keep_alive(&mut self) -> Result<()> {
        let reference = self.next_reference();
        self.transact(&pdu::szl_request(reference, 0x0111, 0x0001))
            .map(drop)
    }
}

/// Splits `host` or `host:port`.
fn split_path(path: &str) -> Result<(String, u16)> {
    let path = path.trim();
    let bad = || {
        Error::request(format!(
            "Invalid S7 path {path:?}: expected host or host:port"
        ))
    };
    if path.is_empty() {
        return Err(bad());
    }
    match path.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() => {
            Ok((host.to_owned(), port.parse().map_err(|_| bad())?))
        }
        Some(_) => Err(bad()),
        None => Ok((path.to_owned(), DEFAULT_PORT)),
    }
}

// ------------------------------------------------------------------------------------------------ driver

/// A classic S7comm driver (ISO-on-TCP) for Siemens S7-300 / S7-400 CPUs and S7-1200 / S7-1500 CPUs with PUT/GET
/// access enabled.
///
/// Tag names are absolute addresses (`DB1.DBX0.0`, `DB1.DBW2:INT`, `MW10`, `I0.1`, `DB1.DBD4:REAL{10}`, `T5`;
/// see [the module](super)). Thread-safe, on a [session](crate::session) like the other drivers: reads queued
/// together go out as the fewest Read Var requests the negotiated PDU size allows. A driver from
/// [`new`](Self::new) reconnects in the background and sends a keep-alive (a Read SZL) when idle.
pub struct S7Driver {
    session: Session<S7>,
    opened: Arc<AtomicBool>,
    name: String,
}

impl S7Driver {
    /// A driver for `path` (`host` or `host:port`, port 102 by default); not connected until
    /// [`open`](Self::open). Reconnects and keeps alive ([`SessionOptions::default`]).
    pub fn new(path: &str, options: S7Options) -> Result<Self> {
        Self::with_session(path, options, SessionOptions::default())
    }

    /// A driver with explicit session options.
    pub fn with_session(path: &str, options: S7Options, session: SessionOptions) -> Result<Self> {
        let (host, port) = split_path(path)?;
        if options.rack > 7 || options.slot > 31 {
            return Err(Error::request(format!(
                "rack {} slot {}: the rack is 0 to 7 and the slot 0 to 31",
                options.rack, options.slot
            )));
        }
        if options.socket_timeout.is_zero() {
            return Err(Error::request("socket_timeout must be more than zero"));
        }
        let opened = Arc::new(AtomicBool::new(false));
        let name = format!(
            "{host}:{port}, rack {}, slot {}",
            options.rack, options.slot
        );
        let state = S7 {
            host,
            port,
            options,
            stream: None,
            tpdu: 1024,
            negotiated: None,
            reference: 0,
            opened: Arc::clone(&opened),
            traffic: Arc::default(),
        };
        Ok(S7Driver {
            session: Session::new(state, session),
            opened,
            name,
        })
    }

    /// The CPU's order number, firmware, names and serial number (Read SZL), and the negotiated PDU size.
    pub fn cpu_info(&self) -> Result<CpuInfo> {
        self.session.call(S7::cpu_info).wait()
    }

    /// The PDU size setup communication negotiated; None before the first open. Never waits for I/O.
    pub fn pdu_size(&self) -> Option<u16> {
        self.session.facts().negotiated.map(|n| n.pdu_size)
    }

    /// The reply timeout. Never waits for I/O.
    pub fn socket_timeout(&self) -> Duration {
        self.session.facts().socket_timeout
    }

    /// Sets the reply timeout (more than zero), of the open link too.
    pub fn set_socket_timeout(&self, timeout: Duration) -> Result<()> {
        if timeout.is_zero() {
            return Err(Error::request("socket_timeout must be more than zero"));
        }
        self.session
            .call(move |p| {
                p.options.socket_timeout = timeout;
                if let Some(stream) = &p.stream {
                    stream
                        .set_read_timeout(Some(timeout))
                        .and_then(|()| stream.set_write_timeout(Some(timeout)))
                        .map_err(|e| Error::comm(CommKind::Other, e.to_string()))?;
                }
                Ok(())
            })
            .wait()
    }
}

/// The shared driver calls ([`Driver`](crate::Driver)): `open` connects (TCP, the COTP connection to the CPU's TSAP,
/// setup communication) and is Ok(false) when the CPU refused the COTP connection (a wrong rack or slot, or no free
/// connection: a COTP disconnect, or the TCP connection reset or closed before the COTP reply); tag names are
/// absolute addresses (`{n}`, even `{1}`, makes the value a list), written as few Write Var requests as the PDU size
/// allows (a BOOL array bit by bit; a value longer than one request split over several, not atomic).
impl crate::Driver for S7Driver {
    fn session(&self) -> &dyn crate::driver::SessionCore {
        &self.session
    }

    fn connected(&self) -> bool {
        self.opened.load(Ordering::SeqCst)
    }
}

impl fmt::Display for S7Driver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "S7Driver({})", self.name)
    }
}
