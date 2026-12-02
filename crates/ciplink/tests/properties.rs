//! Property tests: what the S7comm-plus and Modbus codecs encode, they decode back unchanged.
#![allow(clippy::unwrap_used)]

use ciplink::modbus::wire as mb;
use ciplink::s7plus::wire::{self as s7, Blob, Cursor, Payload, Scalar, Struct, WireValue, dt};
use proptest::prelude::*;

// ------------------------------------------------------------------------------------------------ S7 VLQ

/// Any u64, weighted towards the edges of the 7-bit groups and the 9-byte form: 2^n - 2 ..= 2^n + 2, negated too.
fn edgy() -> impl Strategy<Value = u64> {
    prop_oneof![
        any::<u64>(),
        (0u32..64, -2i64..=2, any::<bool>()).prop_map(|(n, d, neg)| {
            let v = (1u64 << n).wrapping_add(d as u64);
            if neg { v.wrapping_neg() } else { v }
        }),
    ]
}

proptest! {
    #[test]
    fn vlq32_round_trips(v in edgy().prop_map(|v| v as u32)) {
        let mut out = Vec::new();
        s7::put_vlq32(&mut out, v);
        let mut c = Cursor::new(&out);
        prop_assert_eq!(c.vlq32().unwrap(), v);
        prop_assert_eq!(c.remaining(), 0);
    }

    #[test]
    fn svlq32_round_trips(v in edgy().prop_map(|v| v as i32)) {
        let mut out = Vec::new();
        s7::put_svlq32(&mut out, v);
        let mut c = Cursor::new(&out);
        prop_assert_eq!(c.svlq32().unwrap(), v);
        prop_assert_eq!(c.remaining(), 0);
    }

    #[test]
    fn vlq64_round_trips(v in edgy()) {
        let mut out = Vec::new();
        s7::put_vlq64(&mut out, v);
        let mut c = Cursor::new(&out);
        prop_assert_eq!(c.vlq64().unwrap(), v);
        prop_assert_eq!(c.remaining(), 0);
    }

    #[test]
    fn svlq64_round_trips(v in edgy().prop_map(|v| v as i64)) {
        let mut out = Vec::new();
        s7::put_svlq64(&mut out, v);
        let mut c = Cursor::new(&out);
        prop_assert_eq!(c.svlq64().unwrap(), v);
        prop_assert_eq!(c.remaining(), 0);
    }

    /// Decoding never reads past the bytes it is given, whatever they are.
    #[test]
    fn vlq_decoders_stay_in_bounds(bytes: Vec<u8>) {
        for decode in [
            |c: &mut Cursor<'_>| c.vlq32().map(|_| ()),
            |c: &mut Cursor<'_>| c.svlq32().map(|_| ()),
            |c: &mut Cursor<'_>| c.vlq64().map(|_| ()),
            |c: &mut Cursor<'_>| c.svlq64().map(|_| ()),
        ] {
            let mut c = Cursor::new(&bytes);
            let _ = decode(&mut c);
            prop_assert!(c.pos() <= bytes.len());
        }
    }
}

// ------------------------------------------------------------------------------------------------ S7 values

/// A scalar of wire datatype `datatype` (any but Null and Struct).
fn scalar_of(datatype: u8) -> BoxedStrategy<Scalar> {
    match datatype {
        dt::BOOL => any::<bool>().prop_map(Scalar::Bool).boxed(),
        dt::USINT => any::<u8>().prop_map(Scalar::USInt).boxed(),
        dt::UINT => any::<u16>().prop_map(Scalar::UInt).boxed(),
        dt::UDINT => edgy().prop_map(|v| Scalar::UDInt(v as u32)).boxed(),
        dt::ULINT => edgy().prop_map(Scalar::ULInt).boxed(),
        dt::SINT => any::<i8>().prop_map(Scalar::SInt).boxed(),
        dt::INT => any::<i16>().prop_map(Scalar::Int).boxed(),
        dt::DINT => edgy().prop_map(|v| Scalar::DInt(v as i32)).boxed(),
        dt::LINT => edgy().prop_map(|v| Scalar::LInt(v as i64)).boxed(),
        dt::BYTE => any::<u8>().prop_map(Scalar::Byte).boxed(),
        dt::WORD => any::<u16>().prop_map(Scalar::Word).boxed(),
        dt::DWORD => any::<u32>().prop_map(Scalar::DWord).boxed(),
        dt::LWORD => any::<u64>().prop_map(Scalar::LWord).boxed(),
        // compared by bits below, so NaN payloads count too
        dt::REAL => any::<u32>()
            .prop_map(|b| Scalar::Real(f32::from_bits(b)))
            .boxed(),
        dt::LREAL => any::<u64>()
            .prop_map(|b| Scalar::LReal(f64::from_bits(b)))
            .boxed(),
        dt::TIMESTAMP => any::<u64>().prop_map(Scalar::Timestamp).boxed(),
        dt::TIMESPAN => edgy().prop_map(|v| Scalar::Timespan(v as i64)).boxed(),
        dt::RID => any::<u32>().prop_map(Scalar::Rid).boxed(),
        dt::AID => any::<u32>().prop_map(Scalar::Aid).boxed(),
        dt::BLOB => (
            any::<u32>(),
            any::<[u8; 9]>(),
            proptest::collection::vec(any::<u8>(), 0..40),
        )
            .prop_map(|(root, extra, data)| {
                Scalar::Blob(Blob {
                    root,
                    // the 9 extra bytes are sent exactly when the root ID is above 1
                    extra: (root > 1).then_some(extra),
                    data,
                })
            })
            .boxed(),
        dt::WSTRING => any::<String>().prop_map(Scalar::WString).boxed(),
        dt::VARIANT => any::<u32>().prop_map(Scalar::Variant).boxed(),
        dt::S7STRING => any::<u32>().prop_map(Scalar::S7String).boxed(),
        other => panic!("no strategy for datatype {other}"),
    }
}

const SIMPLE_TYPES: [u8; 23] = [
    dt::BOOL,
    dt::USINT,
    dt::UINT,
    dt::UDINT,
    dt::ULINT,
    dt::SINT,
    dt::INT,
    dt::DINT,
    dt::LINT,
    dt::BYTE,
    dt::WORD,
    dt::DWORD,
    dt::LWORD,
    dt::REAL,
    dt::LREAL,
    dt::TIMESTAMP,
    dt::TIMESPAN,
    dt::RID,
    dt::AID,
    dt::BLOB,
    dt::WSTRING,
    dt::VARIANT,
    dt::S7STRING,
];

/// A packed struct (its ID in a packed range), with or without the element size.
fn packed_struct() -> impl Strategy<Value = Struct> {
    (
        prop_oneof![0x0200_0001u32..=0x02FF_FFFE, 0x9000_0001u32..=0x9FFF_FFFE],
        any::<u64>(),
        any::<u32>(),
        any::<u32>(),
        proptest::collection::vec(any::<u8>(), 0..40),
    )
        .prop_map(|(id, timestamp, flags, size, data)| Struct::Packed {
            id,
            timestamp,
            flags,
            element_size: (flags & 0x400 != 0).then_some(size),
            data,
        })
}

/// A value: a scalar, array, address array or sparse array of a simple type, a null, or a struct whose
/// elements are values themselves.
fn wire_value() -> impl Strategy<Value = WireValue> {
    let simple = proptest::sample::select(&SIMPLE_TYPES[..]).prop_flat_map(|datatype| {
        prop_oneof![
            scalar_of(datatype).prop_map(WireValue::scalar),
            (
                prop_oneof![Just(s7::FLAG_ARRAY), Just(s7::FLAG_ADDRESS_ARRAY)],
                proptest::collection::vec(scalar_of(datatype), 0..6)
            )
                .prop_map(move |(flags, items)| WireValue {
                    flags,
                    datatype,
                    payload: Payload::Array(items),
                }),
            proptest::collection::vec((1u32.., scalar_of(datatype)), 0..6).prop_map(move |items| {
                WireValue {
                    flags: s7::FLAG_SPARSE,
                    datatype,
                    payload: Payload::Sparse(items),
                }
            }),
        ]
    });
    let leaf = prop_oneof![
        Just(WireValue::scalar(Scalar::Null)),
        packed_struct().prop_map(|s| WireValue::scalar(Scalar::Struct(Box::new(s)))),
        simple,
    ];
    leaf.prop_recursive(3, 24, 4, |inner| {
        // a normal struct: any ID outside the packed ranges, non-zero element IDs (0 ends the elements)
        (
            any::<u32>().prop_filter("not a packed ID", |id| !s7::is_packed_id(*id)),
            proptest::collection::vec((1u32.., inner), 0..4),
        )
            .prop_map(|(id, elements)| {
                WireValue::scalar(Scalar::Struct(Box::new(Struct::Normal { id, elements })))
            })
    })
}

proptest! {
    #[test]
    fn wire_values_round_trip(value in wire_value()) {
        let bytes = value.to_bytes();
        let mut c = Cursor::new(&bytes);
        let decoded = WireValue::decode(&mut c).unwrap();
        prop_assert_eq!(c.remaining(), 0);
        // by bytes rather than ==, so NaN reals compare equal to themselves
        prop_assert_eq!(decoded.to_bytes(), bytes);
        prop_assert_eq!(format!("{decoded:?}"), format!("{value:?}"));
    }

    /// Any bytes decode to a value or an error, never a panic or a read past the end.
    #[test]
    fn wire_value_decoder_accepts_any_bytes(bytes: Vec<u8>) {
        let mut c = Cursor::new(&bytes);
        let _ = WireValue::decode(&mut c);
        prop_assert!(c.pos() <= bytes.len());
    }
}

// ------------------------------------------------------------------------------------------------ Modbus

proptest! {
    #[test]
    fn mbap_frames_round_trip(
        transaction: u16,
        unit: u8,
        pdu in proptest::collection::vec(any::<u8>(), 1..=253),
    ) {
        let frame = mb::mbap_frame(transaction, unit, &pdu);
        let header: [u8; mb::MBAP_HEADER] = frame[..mb::MBAP_HEADER].try_into().unwrap();
        let parsed = mb::parse_mbap(&header).unwrap();
        prop_assert_eq!(parsed, mb::Mbap { transaction, unit, pdu_len: pdu.len() });
        prop_assert_eq!(&frame[mb::MBAP_HEADER..], &pdu[..]);
    }

    #[test]
    fn rtu_frames_carry_a_crc_that_catches_any_one_bit_flip(
        unit: u8,
        pdu in proptest::collection::vec(any::<u8>(), 1..=253),
        flip in any::<proptest::sample::Index>(),
    ) {
        let frame = mb::rtu_frame(unit, &pdu);
        prop_assert!(mb::rtu_crc_ok(&frame));
        prop_assert_eq!(&frame[1..frame.len() - 2], &pdu[..]);
        let mut bad = frame.clone();
        let bit = flip.index(bad.len() * 8);
        bad[bit / 8] ^= 1 << (bit % 8);
        prop_assert!(!mb::rtu_crc_ok(&bad));
    }

    /// Reading an RTU reply as the link does (read up to the length asked for, ask again) ends exactly at the
    /// end of the frame, for a register or bit read, a write echo, an exception or a device identification.
    #[test]
    fn rtu_reply_length_finds_the_end_of_every_reply(unit: u8, reply in rtu_reply_pdu()) {
        let frame = mb::rtu_frame(unit, &reply);
        let mut have = 0;
        loop {
            let want = mb::rtu_reply_len(&frame[..have]).unwrap();
            prop_assert!(want <= frame.len(), "asked for {} of a {}-byte frame", want, frame.len());
            if want == have {
                break;
            }
            prop_assert!(want > have);
            have = want;
        }
        prop_assert_eq!(have, frame.len());
    }

    #[test]
    fn register_replies_round_trip(function in 3u8..=4, regs in proptest::collection::vec(any::<u16>(), 1..=125)) {
        let mut reply = vec![function, (regs.len() * 2) as u8];
        for r in &regs {
            reply.extend_from_slice(&r.to_be_bytes());
        }
        prop_assert_eq!(mb::parse_registers(function, &reply, regs.len() as u16).unwrap(), regs);
    }

    /// The bits FC15 packs (LSB of the first byte first) are the bits an FC01 reply of those bytes holds.
    #[test]
    fn packed_bits_round_trip(bits in proptest::collection::vec(any::<bool>(), 1..=1968)) {
        let request = mb::write_coils(0, &bits);
        let packed = &request[5..];
        let mut reply = vec![1];
        reply.extend_from_slice(packed);
        prop_assert_eq!(mb::parse_bits(1, &reply, bits.len() as u16).unwrap(), bits);
    }

    #[test]
    fn write_echoes_are_accepted(address: u16, values in proptest::collection::vec(any::<u16>(), 1..=123)) {
        let request = mb::write_registers(address, &values);
        prop_assert!(mb::check_write_reply(&request, &request[..5]).is_ok());
        let single = mb::write_register(address, values[0]);
        prop_assert!(mb::check_write_reply(&single, &single).is_ok());
    }

    #[test]
    fn device_id_replies_round_trip(
        conformity: u8,
        next in proptest::option::of(any::<u8>()),
        objects in proptest::collection::vec((any::<u8>(), proptest::collection::vec(any::<u8>(), 0..20)), 0..8),
    ) {
        let mut reply = vec![0x2B, 0x0E, 1, conformity, if next.is_some() { 0xFF } else { 0 }];
        reply.push(next.unwrap_or(0));
        reply.push(objects.len() as u8);
        for (id, value) in &objects {
            reply.push(*id);
            reply.push(value.len() as u8);
            reply.extend_from_slice(value);
        }
        let page = mb::parse_device_id(&reply).unwrap();
        prop_assert_eq!(page, mb::DeviceIdPage { conformity, next, objects });
    }
}

/// A reply PDU of one of the shapes an RTU link has to frame.
fn rtu_reply_pdu() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        // FC01-04: byte count and data
        (1u8..=4, proptest::collection::vec(any::<u8>(), 0..=250)).prop_map(|(f, data)| {
            let mut pdu = vec![f, data.len() as u8];
            pdu.extend(data);
            pdu
        }),
        // FC05/06/15/16: address and value or quantity
        (
            prop_oneof![Just(5u8), Just(6), Just(15), Just(16)],
            any::<[u8; 4]>()
        )
            .prop_map(|(f, rest)| {
                let mut pdu = vec![f];
                pdu.extend(rest);
                pdu
            }),
        // FC22: address, and mask, or mask
        any::<[u8; 6]>().prop_map(|rest| {
            let mut pdu = vec![22];
            pdu.extend(rest);
            pdu
        }),
        // an exception
        (1u8..=127, any::<u8>()).prop_map(|(f, code)| vec![f | 0x80, code]),
        // FC43 / MEI 14 with objects, within the 253-byte PDU
        proptest::collection::vec(
            (any::<u8>(), proptest::collection::vec(any::<u8>(), 0..40)),
            0..5
        )
        .prop_map(|objects| {
            let mut pdu = vec![0x2B, 0x0E, 1, 0x81, 0, 0, objects.len() as u8];
            for (id, value) in objects {
                pdu.push(id);
                pdu.push(value.len() as u8);
                pdu.extend(value);
            }
            pdu
        }),
    ]
}
