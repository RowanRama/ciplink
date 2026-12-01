//! The classic S7comm frame and reply decoders (TPKT, COTP CC / DT, S7 header, setup, Read Var, Write Var, Read
//! SZL) and the value decoder, on any bytes.
#![no_main]

use ciplink::s7::Address;
use ciplink::s7::wire::{
    decode, dt_payload, parse_confirm, parse_read_reply, parse_reply, parse_setup, parse_szl_reply,
    parse_write_reply, tpkt_length,
};
use libfuzzer_sys::fuzz_target;

/// Addresses whose decoder takes the fuzz input as their bytes.
const ADDRESSES: &[&str] = &[
    "MB0:STRING[8]",
    "MB0:WSTRING[4]",
    "MB0:DT",
    "MB0:DTL",
    "MW0:DATE",
    "MD0:TOD",
    "T0",
    "C0",
    "M0.3{12}",
];

fuzz_target!(|data: &[u8]| {
    if let Some(header) = data.first_chunk::<4>() {
        let _ = tpkt_length(header);
    }
    let _ = parse_confirm(data);
    if let Ok((payload, _)) = dt_payload(data) {
        assert!(payload.len() <= data.len());
    }
    if let Ok(reply) = parse_reply(data) {
        let _ = parse_setup(reply.param);
        // the first data byte picks how many items the reply should hold
        let expected = usize::from(data.last().copied().unwrap_or(0) % 32);
        if let Ok(items) = parse_read_reply(&reply, expected) {
            assert_eq!(items.len(), expected);
        }
        let _ = parse_write_reply(&reply, expected);
        let _ = parse_szl_reply(&reply);
    }
    for text in ADDRESSES {
        let Ok(address) = Address::parse(text) else {
            continue;
        };
        let len = address.byte_len();
        if data.len() >= len {
            let _ = decode(&address, &data[..len]);
        }
    }
    // the address parser on any text
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = Address::parse(text);
    }
});
