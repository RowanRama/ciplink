//! Bytes of an address <-> [`Value`]: big endian, the forms of the S7comm-plus driver (BYTE / WORD / DWORD /
//! LWORD unsigned, TIME and S5TIME milliseconds, dates and times ISO 8601 strings).

use super::address::{Address, S7Type};
use crate::s7plus::values::{
    DATE_EPOCH_1990, bad_value, bcd, date_days, dt_bytes, dt_string, dtl_bytes, dtl_string,
    fmt_date, int_in, latin1, parse_time, real, s5time_ms, s5time_word, text, to_bcd, tod_string,
};
use crate::{TagError, Value};

/// The value of `address` from its bytes (exactly [`Address::byte_len`] of them). A DATE_AND_TIME, DTL or
/// TIME_OF_DAY the CPU holds that is not a valid one (a DTL of month 13, an all-zero DT) is an error (`BadValue`),
/// not a plausible but wrong date.
pub fn decode(address: &Address, bytes: &[u8]) -> Result<Value, TagError> {
    if let (S7Type::Bool, Some(first)) = (address.data_type, address.bit) {
        let bit = |i: usize| bytes.get(i / 8).is_some_and(|b| b >> (i % 8) & 1 != 0);
        let first = usize::from(first);
        return Ok(match address.count {
            // a single BOOL is read as one bit: its byte is 0 or 1
            1 => Value::Bool(bytes.first().is_some_and(|b| *b & 1 != 0)),
            n => Value::Array(
                (first..first + usize::from(n))
                    .map(|i| Value::Bool(bit(i)))
                    .collect(),
            ),
        });
    }
    let size = address.data_type.size();
    let mut values = bytes
        .chunks_exact(size)
        .map(|b| decode_one(address.data_type, b));
    match address.count {
        1 => values.next().unwrap_or(Ok(Value::Bytes(Vec::new()))),
        _ => values.collect::<Result<_, _>>().map(Value::Array),
    }
}

fn decode_one(t: S7Type, b: &[u8]) -> Result<Value, TagError> {
    let u16_at = |i: usize| u16::from_be_bytes([b[i], b[i + 1]]);
    let u32_at = || u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    let u64_at = || u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
    Ok(match t {
        S7Type::Bool => Value::Bool(b[0] & 1 != 0),
        S7Type::Byte | S7Type::USInt => Value::USInt(b[0]),
        S7Type::SInt => Value::SInt(b[0] as i8),
        S7Type::Word | S7Type::UInt => Value::UInt(u16_at(0)),
        S7Type::Int => Value::Int(u16_at(0) as i16),
        S7Type::DWord | S7Type::UDInt => Value::UDInt(u32_at()),
        S7Type::DInt | S7Type::Time => Value::DInt(u32_at() as i32),
        S7Type::LWord | S7Type::ULInt => Value::ULInt(u64_at()),
        S7Type::LInt => Value::LInt(u64_at() as i64),
        S7Type::Real => Value::Real(f32::from_bits(u32_at())),
        S7Type::LReal => Value::LReal(f64::from_bits(u64_at())),
        S7Type::Char => Value::String(latin1(&b[..1])),
        S7Type::WChar => Value::String(String::from_utf16_lossy(&[u16_at(0)])),
        S7Type::String(_) => {
            let len = usize::from(b[1]).min(b.len() - 2);
            Value::String(latin1(&b[2..2 + len]))
        }
        S7Type::WString(_) => {
            let len = usize::from(u16_at(2)).min((b.len() - 4) / 2);
            let units: Vec<u16> = (0..len).map(|i| u16_at(4 + 2 * i)).collect();
            Value::String(String::from_utf16_lossy(&units))
        }
        S7Type::Date => Value::String(fmt_date(DATE_EPOCH_1990 + i64::from(u16_at(0)))),
        S7Type::TimeOfDay => Value::String(tod_string(u32_at())?),
        S7Type::S5Time | S7Type::Timer => Value::DInt(s5time_ms(u16_at(0))),
        S7Type::Counter => Value::Int((bcd(b[0] & 0x0F) * 100 + bcd(b[1])) as i16),
        S7Type::DateAndTime => Value::String(dt_string(b)?),
        S7Type::Dtl => Value::String(dtl_string(b)?),
    })
}

/// The bytes of a write of `value` to `address` (BOOLs: one byte, 0 or 1, per bit; a STRING / WSTRING: its
/// header and characters, array elements padded to their declared size). `name` is the tag for the error message.
pub fn encode(name: &str, address: &Address, value: &Value) -> Result<Vec<u8>, TagError> {
    if address.count == 1 {
        return encode_one(name, address.data_type, value);
    }
    let Value::Array(items) = value else {
        return Err(bad_value(
            name,
            value,
            &format!("expected a list of {} values", address.count),
        ));
    };
    if items.len() != usize::from(address.count) {
        return Err(bad_value(
            name,
            value,
            &format!("expected {} values, got {}", address.count, items.len()),
        ));
    }
    // a STRING / WSTRING is shorter than its declared size: pad it so element k starts at k * size
    let size = address.data_type.size();
    let mut out = Vec::with_capacity(address.byte_len());
    for (k, item) in items.iter().enumerate() {
        out.resize(k * size, 0);
        out.extend(encode_one(name, address.data_type, item)?);
    }
    Ok(out)
}

fn encode_one(name: &str, t: S7Type, value: &Value) -> Result<Vec<u8>, TagError> {
    let bad = |why: &str| bad_value(name, value, why);
    let float = || value.as_f64().ok_or_else(|| bad("expected a number"));
    Ok(match t {
        S7Type::Bool => vec![u8::from(
            value.as_bool().ok_or_else(|| bad("expected a BOOL"))?,
        )],
        S7Type::Byte | S7Type::USInt => vec![int_in::<u8>(name, value)?],
        S7Type::SInt => int_in::<i8>(name, value)?.to_be_bytes().to_vec(),
        S7Type::Word | S7Type::UInt => int_in::<u16>(name, value)?.to_be_bytes().to_vec(),
        S7Type::Int => int_in::<i16>(name, value)?.to_be_bytes().to_vec(),
        S7Type::DWord | S7Type::UDInt => int_in::<u32>(name, value)?.to_be_bytes().to_vec(),
        S7Type::DInt | S7Type::Time => int_in::<i32>(name, value)?.to_be_bytes().to_vec(),
        S7Type::LWord | S7Type::ULInt => int_in::<u64>(name, value)?.to_be_bytes().to_vec(),
        S7Type::LInt => int_in::<i64>(name, value)?.to_be_bytes().to_vec(),
        S7Type::Real => real(name, value)?.to_be_bytes().to_vec(),
        S7Type::LReal => float()?.to_be_bytes().to_vec(),
        S7Type::Char => {
            let s = text(name, value)?;
            match s.chars().collect::<Vec<_>>().as_slice() {
                [c] if u32::from(*c) < 256 => vec![*c as u8],
                _ => return Err(bad("expected one Latin-1 character")),
            }
        }
        S7Type::WChar => {
            let units: Vec<u16> = text(name, value)?.encode_utf16().collect();
            match units.as_slice() {
                [u] => u.to_be_bytes().to_vec(),
                _ => return Err(bad("expected one UTF-16 character")),
            }
        }
        S7Type::String(max) => {
            let s = text(name, value)?;
            let bytes: Vec<u8> = s
                .chars()
                .map(|c| u8::try_from(u32::from(c)).ok())
                .collect::<Option<_>>()
                .ok_or_else(|| bad("STRING holds Latin-1 characters only"))?;
            if bytes.len() > usize::from(max) {
                return Err(bad(&format!("longer than {max} characters")));
            }
            let mut out = vec![max, bytes.len() as u8];
            out.extend(bytes);
            out
        }
        S7Type::WString(max) => {
            let units: Vec<u16> = text(name, value)?.encode_utf16().collect();
            if units.len() > usize::from(max) {
                return Err(bad(&format!("longer than {max} characters")));
            }
            let mut out = max.to_be_bytes().to_vec();
            out.extend((units.len() as u16).to_be_bytes());
            out.extend(units.iter().flat_map(|u| u.to_be_bytes()));
            out
        }
        S7Type::Date => date_days(name, value)?.to_be_bytes().to_vec(),
        S7Type::TimeOfDay => {
            let ns = parse_time(text(name, value)?).ok_or_else(|| bad("expected HH:MM:SS.mmm"))?;
            ((ns / 1_000_000) as u32).to_be_bytes().to_vec()
        }
        S7Type::S5Time | S7Type::Timer => s5time_word(int_in(name, value)?)
            .ok_or_else(|| bad("S5TIME holds 0 to 9990 s"))?
            .to_be_bytes()
            .to_vec(),
        S7Type::Counter => {
            let n: u16 = int_in(name, value)?;
            if n > 999 {
                return Err(bad("a counter holds 0 to 999"));
            }
            vec![to_bcd(u32::from(n / 100)), to_bcd(u32::from(n % 100))]
        }
        S7Type::DateAndTime => dt_bytes(name, value)?,
        S7Type::Dtl => dtl_bytes(name, value)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorKind;

    fn a(s: &str) -> Address {
        Address::parse(s).expect("address")
    }

    fn decode(address: &Address, bytes: &[u8]) -> Value {
        super::decode(address, bytes).expect("a valid value")
    }

    fn round_trip(address: &str, bytes: &[u8], value: Value) {
        let a = a(address);
        assert_eq!(a.byte_len(), bytes.len(), "{address}");
        assert_eq!(decode(&a, bytes), value, "{address}");
        if a.data_type != S7Type::Bool {
            assert_eq!(encode("t", &a, &value).expect("encode"), bytes, "{address}");
        }
    }

    #[test]
    fn scalars_round_trip() {
        round_trip("MB0", &[0xFE], Value::USInt(254));
        round_trip("MB0:SINT", &[0xFE], Value::SInt(-2));
        round_trip("MW0", &[0x12, 0x34], Value::UInt(0x1234));
        round_trip("MW0:INT", &[0xFF, 0xFE], Value::Int(-2));
        round_trip("MD0:DINT", &[0xFF, 0xFF, 0xFF, 0xFE], Value::DInt(-2));
        round_trip("MD0:REAL", &1.5f32.to_be_bytes(), Value::Real(1.5));
        round_trip("MB0:LREAL", &(-2.25f64).to_be_bytes(), Value::LReal(-2.25));
        round_trip("MB0:LINT", &(-3i64).to_be_bytes(), Value::LInt(-3));
        round_trip("MB0:CHAR", b"A", Value::String("A".into()));
        round_trip("MW0:WCHAR", &[0x00, 0xE9], Value::String("é".into()));
        round_trip(
            "MW0:DATE",
            &[0x00, 0x01],
            Value::String("1990-01-02".into()),
        );
        round_trip(
            "MD0:TOD",
            &3_600_500u32.to_be_bytes(),
            Value::String("01:00:00.500".into()),
        );
        round_trip("MD0:TIME", &(-1500i32).to_be_bytes(), Value::DInt(-1500));
        round_trip("MW0:S5TIME", &[0x21, 0x23], Value::DInt(123_000));
        round_trip("C0", &[0x01, 0x23], Value::Int(123));
        round_trip("T0", &[0x00, 0x50], Value::DInt(500));
        round_trip(
            "MB0:DT",
            &[0x24, 0x03, 0x15, 0x13, 0x45, 0x30, 0x12, 0x36],
            Value::String("2024-03-15T13:45:30.123".into()),
        );
        round_trip(
            "MW0:INT{3}",
            &[0, 1, 0, 2, 0xFF, 0xFF],
            Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(-1)]),
        );
    }

    #[test]
    fn strings_shorter_than_their_bytes_and_bools() {
        // a read returns the whole declared length, a write sends the characters only
        let hi = Value::String("hi".into());
        assert_eq!(
            decode(&a("MB0:STRING[4]"), &[4, 2, b'h', b'i', b'x', b'x']),
            hi
        );
        assert_eq!(
            encode("t", &a("MB0:STRING[4]"), &hi).expect("string"),
            [4, 2, b'h', b'i']
        );
        let x = Value::String("x".into());
        assert_eq!(
            decode(&a("MB0:WSTRING[2]"), &[0, 2, 0, 1, 0, b'x', 0, 0]),
            x
        );
        assert_eq!(
            encode("t", &a("MB0:WSTRING[2]"), &x).expect("wstring"),
            [0, 2, 0, 1, 0, b'x']
        );
        assert_eq!(decode(&a("M0.3"), &[1]), Value::Bool(true));
        assert_eq!(decode(&a("M0.3"), &[0]), Value::Bool(false));
        assert_eq!(
            decode(&a("M0.6{4}"), &[0b0100_0000, 0b0000_0010]),
            Value::Array(vec![
                Value::Bool(true),
                Value::Bool(false),
                Value::Bool(false),
                Value::Bool(true)
            ])
        );
        assert_eq!(
            encode("t", &a("M0.0"), &Value::Bool(true)).expect("bool"),
            [1]
        );
        // array elements start at their declared offsets
        let ab = Value::Array(vec![Value::String("a".into()), Value::String("b".into())]);
        assert_eq!(
            encode("t", &a("MB0:STRING[3]{2}"), &ab).expect("strings"),
            [3, 1, b'a', 0, 0, 3, 1, b'b']
        );
        assert_eq!(
            encode("t", &a("MB0:DATE"), &Value::String("2168-12-31".into())).expect("date"),
            [0xFF, 0x62]
        );
        // the last DATE an S7-1500 accepts: all 16 bits
        assert_eq!(
            encode("t", &a("MB0:DATE"), &Value::String("2169-06-06".into())).expect("date"),
            [0xFF, 0xFF]
        );
        assert_eq!(
            decode(&a("MW0:DATE"), &[0xFF, 0xFF]),
            Value::String("2169-06-06".into())
        );
    }

    #[test]
    fn invalid_dates_and_times_from_the_cpu_are_errors() {
        for (address, bytes, why) in [
            (
                "MB0:DTL",
                &[0x07, 0xEA, 13, 7, 2, 12, 34, 56, 0, 0, 0, 0][..],
                "invalid DTL from the PLC: month 13",
            ),
            ("MB0:DTL", &[0; 12][..], "invalid DTL from the PLC: year 0"),
            (
                "MB0:DT",
                &[0; 8][..],
                "invalid DATE_AND_TIME from the PLC: month 0",
            ),
            ("MB0:DT", &[0x99; 8][..], "month 99"),
            (
                "MD0:TOD",
                &[0xFF; 4][..],
                "invalid TIME_OF_DAY from the PLC",
            ),
        ] {
            let e = super::decode(&a(address), bytes).expect_err(address);
            assert_eq!(e.kind, ErrorKind::BadValue, "{address}");
            assert!(e.message.contains(why), "{address}: {}", e.message);
        }
        // one invalid element fails the list
        let e = super::decode(
            &a("MB0:DT{2}"),
            &[
                0x24, 0x03, 0x15, 0x13, 0x45, 0x30, 0x12, 0x36, 0, 0, 0, 0, 0, 0, 0, 0,
            ],
        )
        .expect_err("list");
        assert!(e.message.contains("month 0"), "{}", e.message);
        assert_eq!(
            decode(&a("MD0:TOD"), &86_399_999u32.to_be_bytes()),
            Value::String("23:59:59.999".into())
        );
    }

    #[test]
    fn bad_values() {
        for (address, value) in [
            ("MB0", Value::Int(256)),
            ("MW0:INT", Value::String("x".into())),
            ("MB0:STRING[2]", Value::String("abc".into())),
            ("MB0:STRING[8]", Value::String("€".into())),
            ("MW0:INT{2}", Value::Int(1)),
            ("MW0:INT{2}", Value::Array(vec![Value::Int(1)])),
            ("C0", Value::Int(1000)),
            ("MW0:DATE", Value::String("1989-12-31".into())),
            ("MW0:DATE", Value::String("2169-06-07".into())),
            ("MD0:REAL", Value::LReal(1e39)),
            ("MD0:REAL", Value::LReal(-1e39)),
            (
                "MB0:DTL",
                Value::String("2262-04-11T23:47:16.854775808".into()),
            ),
            ("MB0:DTL", Value::String("2554-07-21T23:34:33".into())),
        ] {
            let e = encode("t", &a(address), &value).expect_err(address);
            assert_eq!(e.kind, ErrorKind::BadValue, "{address}");
        }
        // NaN and infinity are written as asked
        for v in [f64::NAN, f64::INFINITY, f64::from(f32::MAX)] {
            encode("t", &a("MD0:REAL"), &Value::LReal(v)).expect("REAL");
        }
        encode(
            "t",
            &a("MB0:DTL"),
            &Value::String("2262-04-11T23:47:16.854775807".into()),
        )
        .expect("the last DTL");
    }
}
