//! Property tests of the classic S7 address parser and codec: an address printed parses back to itself, any
//! text parses or fails without a panic, and a value encoded decodes back.
#![allow(clippy::unwrap_used)]

use ciplink::Value;
use ciplink::s7::wire::{decode, encode};
use ciplink::s7::{Address, Area, S7Type};
use proptest::prelude::*;

fn area() -> impl Strategy<Value = Area> {
    prop_oneof![
        Just(Area::Input),
        Just(Area::Output),
        Just(Area::Marker),
        (1u16..=u16::MAX).prop_map(Area::DataBlock),
    ]
}

fn byte_type() -> impl Strategy<Value = S7Type> {
    prop_oneof![
        proptest::sample::select(vec![
            S7Type::Byte,
            S7Type::Word,
            S7Type::DWord,
            S7Type::LWord,
            S7Type::SInt,
            S7Type::USInt,
            S7Type::Int,
            S7Type::UInt,
            S7Type::DInt,
            S7Type::UDInt,
            S7Type::LInt,
            S7Type::ULInt,
            S7Type::Real,
            S7Type::LReal,
            S7Type::Char,
            S7Type::WChar,
            S7Type::Date,
            S7Type::Time,
            S7Type::TimeOfDay,
            S7Type::S5Time,
            S7Type::DateAndTime,
            S7Type::Dtl,
        ]),
        (1u8..=254).prop_map(S7Type::String),
        (1u16..=16382).prop_map(S7Type::WString),
    ]
}

/// `a` moved down (and its count cut) until its last value fits the address field, as a parsed address must.
fn fit(mut a: Address) -> Address {
    let timer_or_counter = matches!(a.area, Area::Timer | Area::Counter);
    let limit = if timer_or_counter {
        0x1_0000
    } else {
        0x20_0000
    };
    let len = |a: &Address| {
        if timer_or_counter {
            usize::from(a.count)
        } else {
            a.byte_len()
        }
    };
    while len(&a) > limit {
        a.count /= 2;
    }
    a.start = a.start.min((limit - len(&a)) as u32);
    a
}

fn address() -> impl Strategy<Value = Address> {
    let count = prop_oneof![Just(1u16), 1u16..=u16::MAX];
    let any_address = prop_oneof![
        (area(), 0u32..=0x1F_FFFF, 0u8..8, count.clone()).prop_map(|(area, start, bit, count)| {
            Address {
                area,
                start,
                bit: Some(bit),
                data_type: S7Type::Bool,
                count,
            }
        }),
        (area(), 0u32..=0x1F_FFFF, byte_type(), count.clone()).prop_map(
            |(area, start, data_type, count)| Address {
                area,
                start,
                bit: None,
                data_type,
                count,
            }
        ),
        (any::<bool>(), 0u32..=0xFFFF, count).prop_map(|(timer, start, count)| Address {
            area: if timer { Area::Timer } else { Area::Counter },
            start,
            bit: None,
            data_type: if timer {
                S7Type::Timer
            } else {
                S7Type::Counter
            },
            count,
        }),
    ];
    any_address.prop_map(fit)
}

proptest! {
    #[test]
    fn a_printed_address_parses_back(a in address()) {
        let text = a.to_string();
        prop_assert_eq!(Address::parse(&text).unwrap(), a, "{}", text);
        // case and a leading % do not matter
        prop_assert_eq!(Address::parse(&format!("%{}", text.to_lowercase())).unwrap(), a);
    }

    #[test]
    fn any_text_parses_or_fails(text in "[%A-Za-z0-9.:{}\\[\\]_ -]{0,24}") {
        if let Ok(a) = Address::parse(&text) {
            prop_assert_eq!(Address::parse(&a.to_string()).unwrap(), a);
        }
    }

    #[test]
    fn integers_round_trip(v in any::<i16>(), w in any::<u32>(), x in any::<i64>()) {
        for (address, value) in [
            ("MW0:INT", Value::Int(v)),
            ("MD0", Value::UDInt(w)),
            ("MB0:LINT", Value::LInt(x)),
        ] {
            let a = Address::parse(address).unwrap();
            let bytes = encode("t", &a, &value).unwrap();
            prop_assert_eq!(decode(&a, &bytes), value);
        }
    }

    #[test]
    fn strings_round_trip(s in "[ -~]{0,20}") {
        let a = Address::parse("DB1.DBB0:STRING[20]").unwrap();
        let mut bytes = encode("t", &a, &Value::String(s.clone())).unwrap();
        bytes.resize(a.byte_len(), 0);
        prop_assert_eq!(decode(&a, &bytes), Value::String(s));
    }

    #[test]
    fn decoding_any_bytes_does_not_panic(a in address(), bytes in proptest::collection::vec(any::<u8>(), 0..64)) {
        let mut a = a;
        a.count = a.count.min(4);
        let mut bytes = bytes;
        bytes.resize(a.byte_len(), 0);
        let _ = decode(&a, &bytes);
    }
}
