//! Connection paths, CIP routes, Logix tag request paths and SLC addresses, from any text.
#![no_main]

use ciplink::epath::{encode_epath, parse_cip_route, parse_connection_path, tag_request_path};
use ciplink::slc::pccc::parse_tag;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    for auto_slot in [false, true] {
        if let Ok((_, _, route)) = parse_connection_path(text, auto_slot) {
            let _ = encode_epath(&route, true, true, false);
        }
        if let Ok(route) = parse_cip_route(text, auto_slot) {
            let _ = encode_epath(&route, false, true, true);
        }
    }
    let _ = tag_request_path(text, None, false);
    let _ = tag_request_path(text, Some(7), true);
    let _ = parse_tag(text);
});
