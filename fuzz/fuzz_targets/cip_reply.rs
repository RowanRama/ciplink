//! The CIP reply parsers (encapsulation, SendRRData / SendUnitData, Multiple Service Packet, identity) and the
//! Reader-based type decoders, on any bytes.
#![no_main]

use ciplink::identity::{ListIdentity, ModuleIdentity};
use ciplink::packets::{Reply, ReplyKind, parse_multi_service_reply, parse_tag_table_version};
use ciplink::reader::Reader;
use ciplink::types::{ArrayLen, Elementary, decode_array};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    for kind in [
        ReplyKind::Encapsulation,
        ReplyKind::SendRRData,
        ReplyKind::SendUnitData,
        ReplyKind::RegisterSession,
        ReplyKind::ListIdentity,
    ] {
        let mut reply = Reply::parse(kind, data);
        let _ = parse_tag_table_version(&mut reply);
    }
    let _ = ModuleIdentity::decode(&mut Reader::new(data));
    let _ = ListIdentity::decode(&mut Reader::new(data));
    // the first byte picks a service count or a type code, the rest is the reply data
    if let Some((&first, rest)) = data.split_first() {
        let _ = parse_multi_service_reply(rest, usize::from(first % 16));
        if let Some(elem) = Elementary::from_code(first) {
            let _ = elem.decode(&mut Reader::new(rest));
            let _ = decode_array(elem, &ArrayLen::Unbounded, &mut Reader::new(rest), None);
            let _ = decode_array(
                elem,
                &ArrayLen::Prefixed(Elementary::UInt),
                &mut Reader::new(rest),
                None,
            );
        }
    }
});
