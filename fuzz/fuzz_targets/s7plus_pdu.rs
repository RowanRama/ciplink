//! The S7comm-plus framing, COTP / TPKT, PDU headers, every response and request body, and the value codec,
//! on any bytes.
#![no_main]

use ciplink::s7plus::wire::{
    Cursor, ItemAddress, WireValue, dt_payload, parse_any_response, parse_confirm, parse_request,
    parse_request_header, parse_system_event, read_pdu, read_tpkt,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = read_pdu(&mut &data[..], 64 * 1024);
    let _ = read_tpkt(&mut &data[..]);
    let _ = parse_confirm(data);
    let _ = dt_payload(data);
    let _ = parse_any_response(data);
    if let Ok(header) = parse_request_header(data) {
        let _ = parse_request(&header);
    }
    let _ = parse_system_event(data);
    let _ = ItemAddress::decode(&mut Cursor::new(data));
    let mut c = Cursor::new(data);
    while c.remaining() > 0 && WireValue::decode(&mut c).is_ok() {}
});
