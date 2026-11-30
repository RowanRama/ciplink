//! The Modbus framing (MBAP header, RTU length and CRC) and reply parsers, on any bytes.
#![no_main]

use ciplink::modbus::wire::{
    MBAP_HEADER, check_write_reply, parse_bits, parse_device_id, parse_mbap, parse_registers,
    reply_data, rtu_crc_ok, rtu_reply_len,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Some(header) = data.first_chunk::<MBAP_HEADER>() {
        let _ = parse_mbap(header);
    }
    // the length the link asks for is never shorter than what it has (or it would never finish)
    if let Ok(len) = rtu_reply_len(data) {
        assert!(len >= data.len().min(2), "{len} for {} bytes", data.len());
    }
    let _ = rtu_crc_ok(data);
    // the first two bytes pick a function and a count, the rest is the reply PDU
    if let [function, count, reply @ ..] = data {
        let count = u16::from(*count) * 8;
        let _ = reply_data(*function, reply);
        let _ = parse_registers(*function, reply, count);
        let _ = parse_bits(*function, reply, count);
        let _ = check_write_reply(reply, data);
        let _ = parse_device_id(reply);
    }
});
