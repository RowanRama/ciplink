//! TPKT (RFC 1006), COTP class 0 (ISO 8073) and the S7comm PDUs the driver sends and reads: setup
//! communication, Read Var, Write Var and Read SZL. Notes and sources: `docs/dev/s7comm-driver.md`.

use std::fmt;

/// The S7comm protocol ID, first byte of every PDU.
pub const PROTOCOL_ID: u8 = 0x32;

/// ROSCTR (message type) values.
pub mod rosctr {
    /// A request.
    pub const JOB: u8 = 0x01;
    /// An acknowledgement without data (errors).
    pub const ACK: u8 = 0x02;
    /// An acknowledgement with data.
    pub const ACK_DATA: u8 = 0x03;
    /// User data (SZL and other CPU functions).
    pub const USERDATA: u8 = 0x07;
}

/// Job functions.
pub mod function {
    /// Setup communication.
    pub const SETUP: u8 = 0xF0;
    /// Read Var.
    pub const READ_VAR: u8 = 0x04;
    /// Write Var.
    pub const WRITE_VAR: u8 = 0x05;
}

/// Transport sizes of a request item (S7ANY).
pub mod transport {
    /// One bit.
    pub const BIT: u8 = 0x01;
    /// Bytes.
    pub const BYTE: u8 = 0x02;
    /// S7 counters (2 bytes each).
    pub const COUNTER: u8 = 0x1C;
    /// S7 timers (2 bytes each).
    pub const TIMER: u8 = 0x1D;
}

/// Transport sizes of a data item (read reply, write request).
pub mod data_transport {
    /// One bit, length in bits.
    pub const BIT: u8 = 0x03;
    /// Bytes, words, double words: length in bits.
    pub const BYTE: u8 = 0x04;
    /// Integers: length in bits.
    pub const INTEGER: u8 = 0x05;
    /// Reals: length in bytes.
    pub const REAL: u8 = 0x07;
    /// Octet string: length in bytes.
    pub const OCTET: u8 = 0x09;
}

/// The item return code of success.
pub const ITEM_OK: u8 = 0xFF;

/// Request PDU header bytes (job and userdata).
pub const JOB_HEADER: usize = 10;
/// Acknowledgement header bytes (with error class and code).
pub const ACK_HEADER: usize = 12;
/// Bytes of one S7ANY request item.
pub const ITEM_SPEC: usize = 12;

// ------------------------------------------------------------------------------------------------ TPKT / COTP

/// TPKT header bytes.
pub const TPKT_HEADER: usize = 4;
/// The DT TPDU header bytes after TPKT: length indicator, code, EOT / number.
pub const DT_HEADER: usize = 3;

/// A COTP connection request (CR, class 0) with TPDU size 1024 and the two TSAPs.
pub fn connect_request(local_tsap: u16, remote_tsap: u16) -> Vec<u8> {
    let [l0, l1] = local_tsap.to_be_bytes();
    let [r0, r1] = remote_tsap.to_be_bytes();
    vec![
        0x03, 0x00, 0x00, 0x16, // TPKT, 22 bytes
        0x11, 0xE0, 0x00, 0x00, 0x00, 0x01, 0x00, // LI 17, CR, dst ref 0, src ref 1, class 0
        0xC0, 0x01, 0x0A, // TPDU size 2^10
        0xC1, 0x02, l0, l1, // calling (source) TSAP
        0xC2, 0x02, r0, r1, // called (destination) TSAP
    ]
}

/// What the PLC answered to the connection request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confirm {
    /// CC: connected; the TPDU size it confirmed (1024 if it named none).
    Accepted {
        /// Bytes per TPDU, TPKT and DT header included.
        tpdu: usize,
    },
    /// DR: refused (usually a wrong rack, slot or TSAP).
    Refused,
}

/// The CC or DR of a whole TPKT frame; anything else is an error.
pub fn parse_confirm(frame: &[u8]) -> Result<Confirm, WireError> {
    let li = usize::from(*frame.get(4).ok_or(WireError("COTP header missing"))?);
    match frame.get(5).map(|b| b & 0xF0) {
        Some(0x80) => Ok(Confirm::Refused),
        Some(0xD0) => {
            let params = frame.get(11..(5 + li).min(frame.len())).unwrap_or_default();
            let mut tpdu = 1024;
            let mut i = 0;
            while let (Some(&code), Some(&len)) = (params.get(i), params.get(i + 1)) {
                if code == 0xC0
                    && len == 1
                    && let Some(&n) = params.get(i + 2)
                {
                    tpdu = (1usize << n.clamp(7, 13)).min(1024);
                }
                i += 2 + usize::from(len);
            }
            Ok(Confirm::Accepted { tpdu })
        }
        _ => Err(WireError("COTP answer is neither CC nor DR")),
    }
}

/// DT frames carrying `pdu`, at most `tpdu` bytes each (TPKT and DT header included), EOT on the last.
pub fn dt_frames(pdu: &[u8], tpdu: usize) -> Vec<u8> {
    let payload = tpdu.saturating_sub(TPKT_HEADER + DT_HEADER).max(1);
    let mut out = Vec::with_capacity(pdu.len() + 7);
    let mut chunks = pdu.chunks(payload).peekable();
    while let Some(chunk) = chunks.next() {
        let len = (chunk.len() + TPKT_HEADER + DT_HEADER) as u16;
        out.extend_from_slice(&[0x03, 0x00]);
        out.extend_from_slice(&len.to_be_bytes());
        let eot = if chunks.peek().is_none() { 0x80 } else { 0x00 };
        out.extend_from_slice(&[0x02, 0xF0, eot]);
        out.extend_from_slice(chunk);
    }
    out
}

/// The TPKT length of a 4-byte header: the whole frame's bytes. Err for a version other than 3 or a length
/// shorter than a COTP header.
pub fn tpkt_length(header: &[u8; 4]) -> Result<usize, WireError> {
    if header[0] != 0x03 {
        return Err(WireError("TPKT version is not 3"));
    }
    let len = usize::from(u16::from_be_bytes([header[2], header[3]]));
    if len < TPKT_HEADER + 3 {
        return Err(WireError("TPKT length too short"));
    }
    Ok(len)
}

/// The payload of a whole DT frame and whether it is the last of its PDU (EOT); any other TPDU is an error.
pub fn dt_payload(frame: &[u8]) -> Result<(&[u8], bool), WireError> {
    let li = usize::from(*frame.get(4).ok_or(WireError("COTP header missing"))?);
    match frame.get(5).map(|b| b & 0xF0) {
        Some(0xF0) if li >= 2 => {
            let eot = frame.get(6).is_some_and(|b| b & 0x80 != 0);
            let payload = frame
                .get(5 + li..)
                .ok_or(WireError("COTP header longer than the frame"))?;
            Ok((payload, eot))
        }
        Some(0x80) => Err(WireError("the PLC closed the connection (COTP DR)")),
        _ => Err(WireError("COTP TPDU is not DT")),
    }
}

// ------------------------------------------------------------------------------------------------ S7 PDUs

/// A reply that does not parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WireError(pub &'static str);

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for WireError {}

/// A PDU: header, parameter, data.
fn pdu(rosctr: u8, reference: u16, param: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(JOB_HEADER + param.len() + data.len());
    out.extend_from_slice(&[PROTOCOL_ID, rosctr, 0x00, 0x00]);
    out.extend_from_slice(&reference.to_be_bytes());
    out.extend_from_slice(&(param.len() as u16).to_be_bytes());
    out.extend_from_slice(&(data.len() as u16).to_be_bytes());
    out.extend_from_slice(param);
    out.extend_from_slice(data);
    out
}

/// Setup communication asking for `pdu_size` and `amq` parallel jobs each way.
pub fn setup_request(reference: u16, amq: u16, pdu_size: u16) -> Vec<u8> {
    let mut param = vec![function::SETUP, 0x00];
    param.extend_from_slice(&amq.to_be_bytes());
    param.extend_from_slice(&amq.to_be_bytes());
    param.extend_from_slice(&pdu_size.to_be_bytes());
    pdu(rosctr::JOB, reference, &param, &[])
}

/// A parsed reply PDU.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply<'a> {
    /// ROSCTR.
    pub rosctr: u8,
    /// The PDU reference (echoes the request's).
    pub reference: u16,
    /// Error class and code (ack and ack-data only; 0 for none).
    pub error: u16,
    /// Parameter bytes.
    pub param: &'a [u8],
    /// Data bytes.
    pub data: &'a [u8],
}

/// Splits a reply PDU into its parts.
pub fn parse_reply(pdu: &[u8]) -> Result<Reply<'_>, WireError> {
    if pdu.first() != Some(&PROTOCOL_ID) || pdu.len() < JOB_HEADER {
        return Err(WireError("not an S7comm PDU"));
    }
    let rosctr = pdu[1];
    let header = match rosctr {
        rosctr::ACK | rosctr::ACK_DATA => ACK_HEADER,
        rosctr::USERDATA | rosctr::JOB => JOB_HEADER,
        _ => return Err(WireError("unknown S7comm message type")),
    };
    if pdu.len() < header {
        return Err(WireError("S7comm header truncated"));
    }
    let word = |i: usize| u16::from_be_bytes([pdu[i], pdu[i + 1]]);
    let plen = usize::from(word(6));
    let dlen = usize::from(word(8));
    let error = if header == ACK_HEADER { word(10) } else { 0 };
    if pdu.len() != header + plen + dlen {
        return Err(WireError("S7comm PDU length does not match its header"));
    }
    Ok(Reply {
        rosctr,
        reference: word(4),
        error,
        param: &pdu[header..header + plen],
        data: &pdu[header + plen..],
    })
}

/// What setup communication negotiated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Negotiated {
    /// Parallel jobs the client may send.
    pub amq_calling: u16,
    /// Parallel jobs the PLC may send.
    pub amq_called: u16,
    /// PDU size both sides use.
    pub pdu_size: u16,
}

/// The setup parameter of an ack-data reply.
pub fn parse_setup(param: &[u8]) -> Result<Negotiated, WireError> {
    match param {
        [function::SETUP, _, a0, a1, b0, b1, p0, p1, ..] => Ok(Negotiated {
            amq_calling: u16::from_be_bytes([*a0, *a1]),
            amq_called: u16::from_be_bytes([*b0, *b1]),
            pdu_size: u16::from_be_bytes([*p0, *p1]),
        }),
        _ => Err(WireError("setup communication reply malformed")),
    }
}

/// One S7ANY item: an area, DB, transport size, count and the start address (`byte * 8 + bit`, or the timer /
/// counter number).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Item {
    /// Area code.
    pub area: u8,
    /// DB number (0 outside DBs).
    pub db: u16,
    /// Request transport size ([`transport`]).
    pub transport: u8,
    /// Elements: bytes, 1 bit, or timers / counters.
    pub count: u16,
    /// The 24-bit address field.
    pub address: u32,
}

impl Item {
    /// Bytes of its data on the wire.
    pub fn bytes(&self) -> usize {
        match self.transport {
            transport::BIT => 1,
            transport::TIMER | transport::COUNTER => usize::from(self.count) * 2,
            _ => usize::from(self.count),
        }
    }

    fn spec(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&[0x12, 0x0A, 0x10, self.transport]);
        out.extend_from_slice(&self.count.to_be_bytes());
        out.extend_from_slice(&self.db.to_be_bytes());
        out.push(self.area);
        out.extend_from_slice(&self.address.to_be_bytes()[1..]);
    }

    /// The data transport size and length field of its data item.
    fn data_header(&self, len: usize) -> (u8, u16) {
        match self.transport {
            transport::BIT => (data_transport::BIT, 1),
            transport::TIMER | transport::COUNTER => (data_transport::OCTET, len as u16),
            _ => (data_transport::BYTE, (len * 8) as u16),
        }
    }
}

/// Read Var of `items`.
pub fn read_request(reference: u16, items: &[Item]) -> Vec<u8> {
    let mut param = vec![function::READ_VAR, items.len() as u8];
    for item in items {
        item.spec(&mut param);
    }
    pdu(rosctr::JOB, reference, &param, &[])
}

/// Write Var of `items` with their data.
pub fn write_request(reference: u16, items: &[(Item, Vec<u8>)]) -> Vec<u8> {
    let mut param = vec![function::WRITE_VAR, items.len() as u8];
    let mut data = Vec::new();
    for (i, (item, bytes)) in items.iter().enumerate() {
        item.spec(&mut param);
        let (ts, len) = item.data_header(bytes.len());
        data.extend_from_slice(&[0x00, ts]);
        data.extend_from_slice(&len.to_be_bytes());
        data.extend_from_slice(bytes);
        if bytes.len() % 2 == 1 && i + 1 < items.len() {
            data.push(0x00);
        }
    }
    pdu(rosctr::JOB, reference, &param, &data)
}

/// Bytes of a Read Var request of `n` items.
pub fn read_request_len(n: usize) -> usize {
    JOB_HEADER + 2 + ITEM_SPEC * n
}

/// Bytes one item adds to a Read Var reply (its fill byte counted).
pub fn read_reply_item_len(bytes: usize) -> usize {
    4 + bytes + bytes % 2
}

/// Bytes one item adds to a Write Var request (spec, data header, data, fill byte).
pub fn write_item_len(bytes: usize) -> usize {
    ITEM_SPEC + 4 + bytes + bytes % 2
}

/// The Read Var reply of `expected` items: per item its data or its return code. The data's length is checked
/// against the item's.
pub fn parse_read_reply(
    reply: &Reply<'_>,
    expected: usize,
) -> Result<Vec<Result<Vec<u8>, u8>>, WireError> {
    if reply.param.len() < 2 || reply.param[0] != function::READ_VAR {
        return Err(WireError("Read Var reply parameter malformed"));
    }
    if usize::from(reply.param[1]) != expected {
        return Err(WireError(
            "Read Var reply item count does not match the request",
        ));
    }
    let data = reply.data;
    let mut at = 0;
    let mut out = Vec::with_capacity(expected);
    for i in 0..expected {
        let header = data
            .get(at..at + 4)
            .ok_or(WireError("Read Var reply truncated"))?;
        let (code, ts, len) = (
            header[0],
            header[1],
            u16::from_be_bytes([header[2], header[3]]),
        );
        let bytes = match ts {
            data_transport::BIT | data_transport::BYTE | data_transport::INTEGER => {
                usize::from(len).div_ceil(8)
            }
            _ => usize::from(len),
        };
        at += 4;
        let value = data
            .get(at..at + bytes)
            .ok_or(WireError("Read Var reply truncated"))?;
        at += bytes;
        if bytes % 2 == 1 && i + 1 < expected {
            at += 1;
        }
        out.push(if code == ITEM_OK {
            Ok(value.to_vec())
        } else {
            Err(code)
        });
    }
    Ok(out)
}

/// The Write Var reply of `expected` items: their return codes.
pub fn parse_write_reply(reply: &Reply<'_>, expected: usize) -> Result<Vec<u8>, WireError> {
    if reply.param.len() < 2 || reply.param[0] != function::WRITE_VAR {
        return Err(WireError("Write Var reply parameter malformed"));
    }
    if usize::from(reply.param[1]) != expected || reply.data.len() < expected {
        return Err(WireError(
            "Write Var reply item count does not match the request",
        ));
    }
    Ok(reply.data[..expected].to_vec())
}

/// Read SZL `id` with `index` (userdata, CPU functions group, subfunction 1).
pub fn szl_request(reference: u16, id: u16, index: u16) -> Vec<u8> {
    let param = [0x00, 0x01, 0x12, 0x04, 0x11, 0x44, 0x01, 0x00];
    let mut data = vec![ITEM_OK, data_transport::OCTET, 0x00, 0x04];
    data.extend_from_slice(&id.to_be_bytes());
    data.extend_from_slice(&index.to_be_bytes());
    pdu(rosctr::USERDATA, reference, &param, &data)
}

/// The records of a Read SZL reply (all of its first data unit), None if the PLC answered with an error (no such
/// list or index).
pub fn parse_szl_reply(reply: &Reply<'_>) -> Result<Option<Vec<Vec<u8>>>, WireError> {
    // param: head 00 01 12, length, method 12 (response), type/group 84, subfunction 01, sequence, data unit
    // reference, last data unit, error code
    let param = reply.param;
    if reply.rosctr != rosctr::USERDATA || param.len() < 8 || param[..3] != [0x00, 0x01, 0x12] {
        return Err(WireError("Read SZL reply parameter malformed"));
    }
    let error = param
        .get(10..12)
        .map_or(0, |e| u16::from_be_bytes([e[0], e[1]]));
    let data = reply.data;
    if error != 0 || data.first() != Some(&ITEM_OK) {
        return Ok(None);
    }
    // FF 09 length, SZL id, index, record length, record count, records
    let body = data.get(4..).ok_or(WireError("Read SZL reply truncated"))?;
    let [_, _, _, _, l0, l1, n0, n1, records @ ..] = body else {
        return Err(WireError("Read SZL reply truncated"));
    };
    let len = usize::from(u16::from_be_bytes([*l0, *l1]));
    let count = usize::from(u16::from_be_bytes([*n0, *n1]));
    if len == 0 {
        return Ok(Some(Vec::new()));
    }
    // a reply split over data units carries fewer records than its count: keep the whole ones it has
    Ok(Some(
        records
            .chunks_exact(len)
            .take(count)
            .map(<[u8]>::to_vec)
            .collect(),
    ))
}

/// The text of a record's character field: up to the first NUL, trailing spaces trimmed.
pub fn szl_text(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let text: String = bytes[..end].iter().map(|&b| char::from(b)).collect();
    let text = text.trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// The message of an item return code.
pub fn item_message(code: u8) -> &'static str {
    match code {
        0x01 => "hardware fault",
        0x03 => "object access not allowed",
        0x05 => "address out of range",
        0x06 => "data type not supported",
        0x07 => "data type inconsistent",
        0x0A => "object does not exist",
        _ => "unknown item error",
    }
}

/// The message of an error class and code in an acknowledgement header.
pub fn header_message(error: u16) -> String {
    let class = match error >> 8 {
        0x81 => "application relationship error",
        0x82 => "object definition error",
        0x83 => "no resources available",
        0x84 => "error on service processing",
        0x85 => "error on supplies",
        0x87 => "access error",
        _ => "error",
    };
    let hint = match error {
        0x8104 => {
            " (function not available: on an S7-1200 / S7-1500 enable PUT/GET access in the CPU's protection settings)"
        }
        0x8500 => " (the request does not fit the negotiated PDU size)",
        _ => "",
    };
    format!("S7 {class} 0x{error:04X}{hint}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.chars().filter(char::is_ascii_hexdigit).collect();
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
            .collect()
    }

    #[test]
    fn connect_request_for_rack_0_slot_2() {
        assert_eq!(
            connect_request(0x0100, 0x0102),
            hex("0300 0016 11e0 0000 0001 00c0 010a c102 0100 c202 0102")
        );
    }

    #[test]
    fn confirm_and_refusal() {
        let cc = hex("0300 0016 11d0 0001 0005 00c0 0109 c102 0100 c202 0102");
        assert_eq!(parse_confirm(&cc), Ok(Confirm::Accepted { tpdu: 512 }));
        assert_eq!(
            parse_confirm(&hex("0300 000b 06d0 0001 0005 00")),
            Ok(Confirm::Accepted { tpdu: 1024 })
        );
        assert_eq!(
            parse_confirm(&hex("0300 000b 0680 0001 0005 00")),
            Ok(Confirm::Refused)
        );
        assert!(parse_confirm(&hex("0300 0007 02f0 80")).is_err());
    }

    #[test]
    fn setup_frames_and_reply() {
        assert_eq!(
            setup_request(1, 1, 960),
            hex("3201 0000 0001 0008 0000 f000 0001 0001 03c0")
        );
        let reply = hex("3203 0000 0001 0008 0000 0000 f000 0001 0001 00f0");
        let r = parse_reply(&reply).expect("reply");
        assert_eq!((r.rosctr, r.reference, r.error), (rosctr::ACK_DATA, 1, 0));
        assert_eq!(
            parse_setup(r.param),
            Ok(Negotiated {
                amq_calling: 1,
                amq_called: 1,
                pdu_size: 240
            })
        );
    }

    #[test]
    fn read_request_and_reply_with_a_fill_byte() {
        let items = [
            Item {
                area: 0x84,
                db: 1,
                transport: transport::BIT,
                count: 1,
                address: 3,
            },
            Item {
                area: 0x83,
                db: 0,
                transport: transport::BYTE,
                count: 2,
                address: 80,
            },
        ];
        assert_eq!(
            read_request(7, &items),
            hex("3201 0000 0007 001a 0000 0402
                 120a 1001 0001 0001 84 000003
                 120a 1002 0002 0000 83 000050")
        );
        let reply = hex("3203 0000 0007 0002 000c 0000 0402 ff03 0001 01 00 ff04 0010 1234");
        let r = parse_reply(&reply).expect("reply");
        assert_eq!(
            parse_read_reply(&r, 2),
            Ok(vec![Ok(vec![1]), Ok(vec![0x12, 0x34])])
        );
        let failed = hex("3203 0000 0007 0002 000a 0000 0402 0a00 0000 ff04 0010 1234");
        let r = parse_reply(&failed).expect("reply");
        assert_eq!(
            parse_read_reply(&r, 2),
            Ok(vec![Err(0x0A), Ok(vec![0x12, 0x34])])
        );
        assert!(parse_read_reply(&r, 3).is_err());
    }

    #[test]
    fn write_request_pads_odd_items_but_the_last() {
        let bit = Item {
            area: 0x82,
            db: 0,
            transport: transport::BIT,
            count: 1,
            address: 9,
        };
        let word = Item {
            transport: transport::BYTE,
            count: 2,
            address: 16,
            ..bit
        };
        let pdu = write_request(2, &[(bit, vec![1]), (word, vec![0xAB, 0xCD])]);
        assert_eq!(
            pdu,
            hex("3201 0000 0002 001a 000c 0502
                 120a 1001 0001 0000 82 000009
                 120a 1002 0002 0000 82 000010
                 0003 0001 01 00 0004 0010 abcd")
        );
        assert_eq!(
            pdu.len(),
            JOB_HEADER + 2 + write_item_len(1) + write_item_len(2)
        );
        let reply = hex("3203 0000 0002 0002 0002 0000 0502 ff05");
        let r = parse_reply(&reply).expect("reply");
        assert_eq!(parse_write_reply(&r, 2), Ok(vec![0xFF, 0x05]));
    }

    #[test]
    fn header_errors_and_bad_lengths() {
        let reply = hex("3202 0000 0003 0000 0000 8104");
        let r = parse_reply(&reply).expect("ack");
        assert_eq!(r.error, 0x8104);
        assert!(header_message(r.error).contains("PUT/GET"));
        assert!(parse_reply(&hex("3203 0000 0003 0002 0000 0000 04")).is_err());
        assert!(parse_reply(&hex("3209 0000 0003 0000 0000")).is_err());
    }

    #[test]
    fn dt_frames_split_and_join() {
        let data: Vec<u8> = (0..20u8).collect();
        let frames = dt_frames(&data, 16);
        // 9 payload bytes per 16-byte frame: three frames, EOT on the last only
        assert_eq!(frames.len(), 20 + 3 * 7);
        assert_eq!(dt_payload(&frames[..16]), Ok((&data[..9], false)));
        assert_eq!(dt_payload(&frames[32..]), Ok((&data[18..], true)));
        assert_eq!(tpkt_length(&[3, 0, 0, 16]), Ok(16));
        assert!(tpkt_length(&[4, 0, 0, 16]).is_err());
        assert!(dt_payload(&hex("0300 000b 0680 0001 0005 00")).is_err());
    }

    #[test]
    fn szl_request_and_reply() {
        assert_eq!(
            szl_request(5, 0x0111, 0x0001),
            hex("3207 0000 0005 0008 0008 0001 1204 1144 0100 ff09 0004 0111 0001")
        );
        let mut reply = hex(
            "3207 0000 0005 000c 0028 0001 1208 1284 0101 0000 0000 ff09 0024 0111 0001 001c 0001",
        );
        let mut record = vec![0x00, 0x01];
        record.extend_from_slice(b"6ES7 000-0AA00-0AB0 ");
        record.extend_from_slice(&[0, 0, 0, 1, 0, 1]);
        reply.extend_from_slice(&record);
        let r = parse_reply(&reply).expect("reply");
        let records = parse_szl_reply(&r).expect("szl").expect("records");
        assert_eq!(records, vec![record.clone()]);
        assert_eq!(
            szl_text(&record[2..22]).as_deref(),
            Some("6ES7 000-0AA00-0AB0")
        );
        let missing = hex("3207 0000 0005 000c 0004 0001 1208 1284 0101 0000 d401 0a00 0000");
        let r = parse_reply(&missing).expect("reply");
        assert_eq!(parse_szl_reply(&r), Ok(None));
    }
}
