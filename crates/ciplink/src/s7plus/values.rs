//! S7 values <-> ciplink [`Value`] (spec 11.5, 11.6, 11.8, 17.3): decode by the member's softdatatype, with a
//! generic fallback that never loses data; encode a write in the wire form a read returns.

use std::cell::Cell;
use std::fmt::Display;

use indexmap::IndexMap;

use super::browse::{Address, Member, SymbolTree};
use super::codec::{Payload, Scalar, Struct, WireValue, dt};
use super::types::{sdt, softdatatype_name};
use crate::{ErrorKind, TagError, Value};

/// RID of the DTL system type (its packed-struct ID).
pub(crate) const DTL_RID: u32 = 0x0200_0043;

// ------------------------------------------------------------------------------------------------ dates

/// Days since 1970-01-01 of a civil date (proleptic Gregorian).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil date of days since 1970-01-01.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// 1 = Sunday ... 7 = Saturday.
fn weekday(days: i64) -> u8 {
    ((days + 4).rem_euclid(7) + 1) as u8
}

const DAY_NS: u64 = 86_400_000_000_000;
pub(crate) const DATE_EPOCH_1990: i64 = 7305; // days from 1970-01-01 to 1990-01-01
/// The last DTL and LDT: both are signed 64-bit nanoseconds since 1970 inside the CPU.
const LAST_NS: &str = "2262-04-11T23:47:16.854775807";

/// The error of a value the PLC sent that its type cannot hold (a DTL of month 13): an error, not a plausible
/// but wrong date.
pub(crate) fn invalid(type_name: &str, why: impl Display) -> TagError {
    TagError::new(
        format!("invalid {type_name} from the PLC: {why}"),
        ErrorKind::BadValue,
    )
}

/// Whether `d` is a day of month `m` of year `y`.
fn is_date(y: i64, m: u32, d: u32) -> bool {
    (1..=12).contains(&m) && d > 0 && civil_from_days(days_from_civil(y, m, d)) == (y, m, d)
}

pub(crate) fn fmt_date(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// `HH:MM:SS` and the fraction with `digits` digits of `ns`.
pub(crate) fn fmt_time(ns_of_day: u64, digits: usize) -> String {
    let secs = ns_of_day / 1_000_000_000;
    let frac = ns_of_day % 1_000_000_000;
    let base = format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60);
    let frac = format!("{frac:09}");
    format!("{base}.{}", &frac[..digits])
}

fn fmt_datetime(ns_since_1970: i128, digits: usize) -> String {
    let days = ns_since_1970.div_euclid(i128::from(DAY_NS)) as i64;
    let ns = ns_since_1970.rem_euclid(i128::from(DAY_NS)) as u64;
    format!("{}T{}", fmt_date(days), fmt_time(ns, digits))
}

/// A TIME_OF_DAY (milliseconds since midnight); an error from a day or more.
pub(crate) fn tod_string(ms: u32) -> Result<String, TagError> {
    let ns = u64::from(ms) * 1_000_000;
    if ns >= DAY_NS {
        return Err(invalid("TIME_OF_DAY", format!("{ms} ms is past midnight")));
    }
    Ok(fmt_time(ns, 3))
}

/// An LTIME_OF_DAY (nanoseconds since midnight); an error from a day or more.
fn ltod_string(ns: u64) -> Result<String, TagError> {
    if ns >= DAY_NS {
        return Err(invalid("LTIME_OF_DAY", format!("{ns} ns is past midnight")));
    }
    Ok(fmt_time(ns, 9))
}

/// An LDT (nanoseconds since 1970); an error past the last one.
fn ldt_string(ns: u64) -> Result<String, TagError> {
    if i64::try_from(ns).is_err() {
        return Err(invalid("LDT", format!("after {LAST_NS}")));
    }
    Ok(fmt_datetime(i128::from(ns), 9))
}

/// Parses `HH:MM:SS[.fffffffff]` to ns of day.
pub(crate) fn parse_time(s: &str) -> Option<u64> {
    let (hms, frac) = match s.split_once('.') {
        Some((a, b)) => (a, b),
        None => (s, ""),
    };
    let parts: Vec<u64> = hms
        .split(':')
        .map(|p| p.parse::<u64>().ok())
        .collect::<Option<_>>()?;
    let [h, m, sec] = parts.as_slice() else {
        return None;
    };
    if *h > 23
        || *m > 59
        || *sec > 59
        || frac.len() > 9
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let frac_ns: u64 = if frac.is_empty() {
        0
    } else {
        format!("{frac:0<9}").parse().ok()?
    };
    Some(((h * 60 + m) * 60 + sec) * 1_000_000_000 + frac_ns)
}

/// Parses `YYYY-MM-DD` to days since 1970-01-01.
pub(crate) fn parse_date(s: &str) -> Option<i64> {
    let mut it = s.split('-');
    let y: i64 = it.next()?.parse().ok()?;
    let m: u32 = it.next()?.parse().ok()?;
    let d: u32 = it.next()?.parse().ok()?;
    if it.next().is_some() || !(1..=12).contains(&m) || d == 0 {
        return None;
    }
    let days = days_from_civil(y, m, d);
    (civil_from_days(days) == (y, m, d)).then_some(days)
}

/// Parses `YYYY-MM-DD[T| ]HH:MM:SS[.f]` (the time is optional) to ns since 1970-01-01.
fn parse_datetime(s: &str) -> Option<i128> {
    let s = s.trim();
    let (date, time) = match s.find(['T', ' ']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let days = parse_date(date)?;
    let ns = match time {
        Some(t) => parse_time(t)?,
        None => 0,
    };
    Some(i128::from(days) * i128::from(DAY_NS) + i128::from(ns))
}

pub(crate) fn bcd(b: u8) -> u32 {
    u32::from(b >> 4) * 10 + u32::from(b & 0x0F)
}

pub(crate) fn to_bcd(v: u32) -> u8 {
    (((v / 10) % 10) << 4 | (v % 10)) as u8
}

// ------------------------------------------------------------------------------------------------ decode

/// The spec name of a wire datatype (the `data_type` of a value decoded generically).
fn wire_name(datatype: u8) -> &'static str {
    match datatype {
        dt::NULL => "Null",
        dt::BOOL => "Bool",
        dt::USINT => "USInt",
        dt::UINT => "UInt",
        dt::UDINT => "UDInt",
        dt::ULINT => "ULInt",
        dt::SINT => "SInt",
        dt::INT => "Int",
        dt::DINT => "DInt",
        dt::LINT => "LInt",
        dt::BYTE => "Byte",
        dt::WORD => "Word",
        dt::DWORD => "DWord",
        dt::LWORD => "LWord",
        dt::REAL => "Real",
        dt::LREAL => "LReal",
        dt::TIMESTAMP => "Timestamp",
        dt::TIMESPAN => "Timespan",
        dt::RID => "RID",
        dt::AID => "AID",
        dt::BLOB => "Blob",
        dt::WSTRING => "WString",
        dt::VARIANT => "Variant",
        dt::STRUCT => "Struct",
        _ => "S7String",
    }
}

/// A wire scalar as a Value by its own type.
fn generic_scalar(s: &Scalar) -> Value {
    match s {
        Scalar::Null => Value::Bytes(Vec::new()),
        Scalar::Bool(v) => Value::Bool(*v),
        Scalar::USInt(v) | Scalar::Byte(v) => Value::USInt(*v),
        Scalar::UInt(v) | Scalar::Word(v) => Value::UInt(*v),
        Scalar::UDInt(v)
        | Scalar::DWord(v)
        | Scalar::Rid(v)
        | Scalar::Aid(v)
        | Scalar::Variant(v)
        | Scalar::S7String(v) => Value::UDInt(*v),
        Scalar::ULInt(v) | Scalar::LWord(v) | Scalar::Timestamp(v) => Value::ULInt(*v),
        Scalar::SInt(v) => Value::SInt(*v),
        Scalar::Int(v) => Value::Int(*v),
        Scalar::DInt(v) => Value::DInt(*v),
        Scalar::LInt(v) | Scalar::Timespan(v) => Value::LInt(*v),
        Scalar::Real(v) => Value::Real(*v),
        Scalar::LReal(v) => Value::LReal(*v),
        Scalar::Blob(b) => Value::Bytes(b.data.clone()),
        Scalar::WString(s) => Value::String(s.clone()),
        Scalar::Struct(s) => match s.as_ref() {
            Struct::Normal { elements, .. } => Value::Struct(
                elements
                    .iter()
                    .map(|(id, v)| (id.to_string(), generic(v)))
                    .collect(),
            ),
            Struct::Packed { data, .. } => Value::Bytes(data.clone()),
        },
    }
}

/// Any wire value as a Value by its own types.
pub(crate) fn generic(v: &WireValue) -> Value {
    match &v.payload {
        Payload::Scalar(s) => generic_scalar(s),
        Payload::Array(items) => Value::Array(items.iter().map(generic_scalar).collect()),
        Payload::Sparse(items) => Value::Struct(
            items
                .iter()
                .map(|(k, s)| (k.to_string(), generic_scalar(s)))
                .collect(),
        ),
    }
}

pub(crate) fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| char::from(b)).collect()
}

/// A STRING value: max length, current length, characters (spec 11.5).
fn s7_string(items: &[Scalar]) -> Option<String> {
    let bytes: Vec<u8> = items
        .iter()
        .map(|s| match s {
            Scalar::USInt(b) | Scalar::Byte(b) => Some(*b),
            _ => None,
        })
        .collect::<Option<_>>()?;
    let len = usize::from(*bytes.get(1)?);
    Some(latin1(
        bytes.get(2..2 + len.min(bytes.len().saturating_sub(2)))?,
    ))
}

/// A WSTRING value: max length, current length, UTF-16 code units.
fn s7_wstring(items: &[Scalar]) -> Option<String> {
    let units: Vec<u16> = items
        .iter()
        .map(|s| match s {
            Scalar::UInt(u) | Scalar::Word(u) => Some(*u),
            _ => None,
        })
        .collect::<Option<_>>()?;
    let len = usize::from(*units.get(1)?);
    let chars = units.get(2..2 + len.min(units.len().saturating_sub(2)))?;
    Some(String::from_utf16_lossy(chars))
}

pub(crate) fn s5time_ms(w: u16) -> i32 {
    let base = [10, 100, 1000, 10_000][usize::from((w >> 12) & 3)];
    let digits = bcd((w >> 8) as u8 & 0x0F) * 100 + bcd(w as u8);
    (digits * base) as i32
}

/// The S5TIME word of `ms` milliseconds (the finest time base that holds it), None outside 0 to 9990 s.
pub(crate) fn s5time_word(ms: i64) -> Option<u16> {
    let (base, unit) = [(0u16, 10i64), (1, 100), (2, 1000), (3, 10_000)]
        .into_iter()
        .find(|(_, unit)| ms >= 0 && ms <= 999 * unit)?;
    let n = (ms / unit) as u32;
    let digits = u16::from(to_bcd(n / 100)) << 8 | u16::from(to_bcd(n % 100));
    Some(base << 12 | digits)
}

/// The fields after the date of a DT or DTL: an error naming the first out of range. The weekday is not checked
/// (the CPU sets it; a client may send 0).
fn check_time(type_name: &str, hour: u32, minute: u32, second: u32) -> Result<(), TagError> {
    for (name, v, max) in [
        ("hour", hour, 23),
        ("minute", minute, 59),
        ("second", second, 59),
    ] {
        if v > max {
            return Err(invalid(type_name, format!("{name} {v}")));
        }
    }
    Ok(())
}

/// A DATE_AND_TIME (8 BCD bytes, the year 1990 to 2089); an error for bytes that are not BCD or a field out of
/// range (an all-zero DT, common in uninitialised memory, has month 0).
pub(crate) fn dt_string(b: &[u8]) -> Result<String, TagError> {
    let invalid = |why: String| invalid("DATE_AND_TIME", why);
    if b.len() != 8 {
        return Err(invalid(format!("{} bytes", b.len())));
    }
    // the last byte: the last millisecond digit, then the weekday
    if let Some(i) = (0..8).find(|&i| b[i] >> 4 > 9 || (i < 7 && b[i] & 0x0F > 9)) {
        return Err(invalid(format!("byte {i} is 0x{:02X}, not BCD", b[i])));
    }
    let yy = bcd(b[0]) as i64;
    let year = if yy >= 90 { 1900 + yy } else { 2000 + yy };
    let (month, day) = (bcd(b[1]), bcd(b[2]));
    if !(1..=12).contains(&month) {
        return Err(invalid(format!("month {month}")));
    }
    if !is_date(year, month, day) {
        return Err(invalid(format!("day {day} of {year}-{month:02}")));
    }
    check_time("DATE_AND_TIME", bcd(b[3]), bcd(b[4]), bcd(b[5]))?;
    let days = days_from_civil(year, month, day);
    let ms = bcd(b[6]) * 10 + u32::from(b[7] >> 4);
    let ns = ((u64::from(bcd(b[3])) * 60 + u64::from(bcd(b[4]))) * 60 + u64::from(bcd(b[5])))
        * 1_000_000_000
        + u64::from(ms) * 1_000_000;
    Ok(format!("{}T{}", fmt_date(days), fmt_time(ns, 3)))
}

/// A DTL (12 bytes); an error for a field out of range or a time outside 1970-01-01 to 2262-04-11T23:47:16.854775807.
pub(crate) fn dtl_string(b: &[u8]) -> Result<String, TagError> {
    let invalid = |why: String| invalid("DTL", why);
    if b.len() < 12 {
        return Err(invalid(format!("{} bytes", b.len())));
    }
    let year = i64::from(u16::from_be_bytes([b[0], b[1]]));
    let (month, day) = (u32::from(b[2]), u32::from(b[3]));
    let ns = u32::from_be_bytes([b[8], b[9], b[10], b[11]]);
    if !(1970..=2262).contains(&year) {
        return Err(invalid(format!("year {year}")));
    }
    if !(1..=12).contains(&month) {
        return Err(invalid(format!("month {month}")));
    }
    if !is_date(year, month, day) {
        return Err(invalid(format!("day {day} of {year}-{month:02}")));
    }
    check_time("DTL", u32::from(b[5]), u32::from(b[6]), u32::from(b[7]))?;
    if ns > 999_999_999 {
        return Err(invalid(format!("nanosecond {ns}")));
    }
    let tod = ((u64::from(b[5]) * 60 + u64::from(b[6])) * 60 + u64::from(b[7])) * 1_000_000_000
        + u64::from(ns);
    let days = days_from_civil(year, month, day);
    if i128::from(days) * i128::from(DAY_NS) + i128::from(tod) > i128::from(i64::MAX) {
        return Err(invalid(format!("after {LAST_NS}")));
    }
    Ok(format!("{}T{}", fmt_date(days), fmt_time(tod, 9)))
}

/// Where a decode notes the first value the PLC sent that its type cannot hold: the read fails with it instead of
/// falling back to the generic form.
type Invalid = Cell<Option<TagError>>;

/// The date or time text as a value; None after noting why it is invalid.
fn checked(bad: &Invalid, text: Result<String, TagError>) -> Option<Value> {
    match text {
        Ok(s) => Some(Value::String(s)),
        Err(e) => {
            let first = bad.take().unwrap_or(e);
            bad.set(Some(first));
            None
        }
    }
}

/// One scalar of softdatatype `sdt`; None if the wire type is not the expected one (or the value is invalid,
/// noted in `bad`).
fn decode_scalar(code: u8, s: &Scalar, bad: &Invalid) -> Option<Value> {
    Some(match (code, s) {
        (sdt::BOOL | sdt::BBOOL, Scalar::Bool(v)) => Value::Bool(*v),
        (sdt::BYTE, Scalar::Byte(v) | Scalar::USInt(v)) => Value::USInt(*v),
        (sdt::CHAR, Scalar::USInt(v) | Scalar::Byte(v)) => Value::String(latin1(&[*v])),
        (sdt::WORD, Scalar::Word(v)) => Value::UInt(*v),
        (sdt::INT, Scalar::Int(v)) => Value::Int(*v),
        (sdt::DWORD, Scalar::DWord(v)) => Value::UDInt(*v),
        (sdt::DINT, Scalar::DInt(v)) => Value::DInt(*v),
        (sdt::REAL, Scalar::Real(v)) => Value::Real(*v),
        (sdt::DATE, Scalar::UInt(v)) => Value::String(fmt_date(DATE_EPOCH_1990 + i64::from(*v))),
        (sdt::TIME_OF_DAY, Scalar::UDInt(v)) => return checked(bad, tod_string(*v)),
        (sdt::TIME, Scalar::DInt(v)) => Value::DInt(*v),
        (sdt::S5TIME, Scalar::Word(v)) => Value::DInt(s5time_ms(*v)),
        (sdt::LREAL, Scalar::LReal(v)) => Value::LReal(*v),
        (sdt::ULINT, Scalar::ULInt(v)) => Value::ULInt(*v),
        (sdt::LINT, Scalar::LInt(v)) => Value::LInt(*v),
        (sdt::LWORD, Scalar::LWord(v)) => Value::ULInt(*v),
        (sdt::USINT, Scalar::USInt(v)) => Value::USInt(*v),
        (sdt::UINT, Scalar::UInt(v)) => Value::UInt(*v),
        (sdt::UDINT, Scalar::UDInt(v)) => Value::UDInt(*v),
        (sdt::SINT, Scalar::SInt(v)) => Value::SInt(*v),
        (sdt::WCHAR, Scalar::UInt(v) | Scalar::Word(v)) => {
            Value::String(String::from_utf16_lossy(&[*v]))
        }
        (sdt::LTIME, Scalar::Timespan(v)) => Value::LInt(*v),
        (sdt::LTOD, Scalar::ULInt(v)) => return checked(bad, ltod_string(*v)),
        (sdt::LDT, Scalar::Timestamp(v)) => return checked(bad, ldt_string(*v)),
        (sdt::HW_ANY..=sdt::HW_ID_LAST, Scalar::Word(v) | Scalar::UInt(v)) => Value::UInt(*v),
        (sdt::DB_ANY, Scalar::UInt(v) | Scalar::Word(v)) => Value::UInt(*v),
        _ => return None,
    })
}

/// The slot of element `i` (flat, last dimension fastest) of a BOOL array with these counts: each run of the last
/// dimension of a multi-dimensional BOOL array starts at a multiple of 8 slots (spec 11.6).
pub(crate) fn bool_slot(counts: &[u32], i: usize) -> Option<usize> {
    let inner = *counts.last()? as usize;
    if counts.len() == 1 {
        return Some(i);
    }
    if inner == 0 {
        return None;
    }
    let padded = inner.div_ceil(8).checked_mul(8)?;
    (i / inner).checked_mul(padded)?.checked_add(i % inner)
}

/// A whole BOOL array as read, as Bools: the wire holds one Bool per slot, or bytes of 8 slots each (slot p = bit
/// p % 8 of byte p / 8).
fn unpack_bools(items: &[Scalar], counts: &[u32], count: usize) -> Option<Vec<Value>> {
    let per_slot = matches!(items.first(), Some(Scalar::Bool(_)));
    (0..count)
        .map(|i| {
            let p = bool_slot(counts, i)?;
            let on = if per_slot {
                match items.get(p)? {
                    Scalar::Bool(b) => *b,
                    _ => return None,
                }
            } else {
                match items.get(p / 8)? {
                    Scalar::Byte(b) | Scalar::USInt(b) => b >> (p % 8) & 1 != 0,
                    _ => return None,
                }
            };
            Some(Value::Bool(on))
        })
        .collect()
}

/// The generic form of a value and its wire type's name (`"UInt"`, `"USInt[]"`).
fn generic_typed(v: &WireValue) -> (Value, String) {
    let shape = if matches!(v.payload, Payload::Scalar(_)) {
        ""
    } else {
        "[]"
    };
    (generic(v), format!("{}{shape}", wire_name(v.datatype)))
}

/// Decodes a read value for its address; falls back to the generic form (and the wire type's name) when the
/// value does not have the form its type is read in. A value its type cannot hold (a DTL of month 13, a
/// TIME_OF_DAY past midnight, anywhere in a structure or array) is the tag's error: `BadValue`.
pub(crate) fn read_value(
    tree: &SymbolTree,
    address: &Address,
    v: &WireValue,
) -> Result<(Value, String), TagError> {
    let leaf = &address.leaf;
    let whole_array = leaf.layout.is_array() && !address.element;
    let bad = Invalid::default();
    let decoded = if whole_array {
        decode_array(tree, leaf, v, &bad)
    } else {
        decode_one(tree, leaf, v, &bad)
    };
    if let Some(e) = bad.take() {
        return Err(e);
    }
    Ok(match decoded {
        Some(value) => (value, tree.data_type(address)),
        None => generic_typed(v),
    })
}

/// The bytes read for the whole array of structures `a` of a standard DB, as the packed value a CPU sends for one.
pub(crate) fn standard_array(a: &Address, v: &WireValue) -> WireValue {
    match (
        v.as_scalar(),
        a.leaf.layout.relation,
        a.leaf.layout.struct_size,
    ) {
        (Some(Scalar::Blob(b)), Some(id), Some((size, _))) => {
            WireValue::scalar(Scalar::Struct(Box::new(Struct::Packed {
                id,
                timestamp: 0,
                flags: 0x403,
                element_size: Some(size),
                data: b.data.clone(),
            })))
        }
        _ => v.clone(),
    }
}

fn decode_array(tree: &SymbolTree, leaf: &Member, v: &WireValue, bad: &Invalid) -> Option<Value> {
    // a whole array of structs: one packed struct holding the elements back to back (codec.rs)
    if let Some(Scalar::Struct(s)) = v.as_scalar()
        && let Struct::Packed {
            id,
            timestamp,
            flags,
            element_size: Some(size),
            data,
        } = s.as_ref()
    {
        let size = usize::try_from(*size).ok().filter(|&n| n > 0)?;
        if !leaf.layout.is_struct_array() || data.len() % size != 0 {
            return None;
        }
        return data
            .chunks(size)
            .map(|chunk| {
                let element = Struct::Packed {
                    id: *id,
                    timestamp: *timestamp,
                    flags: *flags,
                    element_size: None,
                    data: chunk.to_vec(),
                };
                decode_one(
                    tree,
                    leaf,
                    &WireValue::scalar(Scalar::Struct(Box::new(element))),
                    bad,
                )
            })
            .collect::<Option<Vec<_>>>()
            .map(Value::Array);
    }
    let items = v.as_array()?;
    if leaf.is_bool() {
        return unpack_bools(
            items,
            &leaf.layout.counts,
            usize::try_from(leaf.layout.total()).ok()?,
        )
        .map(Value::Array);
    }
    if leaf.layout.is_struct_array() {
        let values = items
            .iter()
            .map(|s| decode_one(tree, leaf, &WireValue::scalar(s.clone()), bad))
            .collect::<Option<Vec<_>>>()?;
        return Some(Value::Array(values));
    }
    // a whole STRING / WSTRING / DATE_AND_TIME array: one flat array of the elements' bytes (UTF-16 units) back to
    // back, each padded to an even size in a standard block (a STRING[9] takes 11 or 12): the element size is what
    // the count leaves
    if let Some(min) = match leaf.softdatatype {
        sdt::STRING | sdt::WSTRING => leaf.layout.string_length.map(|n| usize::from(n) + 2),
        sdt::DATE_AND_TIME => Some(8),
        _ => None,
    } {
        let count = usize::try_from(leaf.layout.total()).ok()?;
        if count == 0 {
            return items.is_empty().then(|| Value::Array(Vec::new()));
        }
        let size = items.len() / count;
        if items.len() % count != 0 || !(min..=min + 1).contains(&size) {
            return None;
        }
        return items
            .chunks(size)
            .map(|chunk| {
                decode_one(
                    tree,
                    leaf,
                    &WireValue::array(v.datatype, chunk.to_vec()),
                    bad,
                )
            })
            .collect::<Option<Vec<_>>>()
            .map(Value::Array);
    }
    items
        .iter()
        .map(|s| decode_scalar(leaf.softdatatype, s, bad))
        .collect::<Option<Vec<_>>>()
        .map(Value::Array)
}

/// One value (a scalar, a string, a struct, or one element of an array).
fn decode_one(tree: &SymbolTree, leaf: &Member, v: &WireValue, bad: &Invalid) -> Option<Value> {
    match (&v.payload, leaf.softdatatype) {
        (Payload::Array(items), sdt::STRING) => s7_string(items).map(Value::String),
        (Payload::Array(items), sdt::WSTRING) => s7_wstring(items).map(Value::String),
        (Payload::Array(items), sdt::DATE_AND_TIME) => {
            let bytes: Vec<u8> = items
                .iter()
                .map(|s| match s {
                    Scalar::USInt(b) | Scalar::Byte(b) => Some(*b),
                    _ => None,
                })
                .collect::<Option<_>>()?;
            (bytes.len() == 8).then_some(())?;
            checked(bad, dt_string(&bytes))
        }
        (Payload::Array(items), sdt::ANY) => items
            .iter()
            .map(|s| match s {
                Scalar::USInt(b) | Scalar::Byte(b) => Some(*b),
                _ => None,
            })
            .collect::<Option<Vec<u8>>>()
            .map(Value::Bytes),
        (Payload::Scalar(Scalar::Struct(s)), _) => match s.as_ref() {
            Struct::Packed {
                id, flags, data, ..
            } => {
                if *id == DTL_RID {
                    return checked(bad, dtl_string(data.get(..12)?));
                }
                let rid = leaf.layout.relation.unwrap_or(*id);
                let classic = flags & 1 != 0;
                Some(
                    decode_packed(tree, rid, data, classic, 0, bad)
                        .map_or_else(|| Value::Bytes(data.clone()), Value::Struct),
                )
            }
            Struct::Normal { .. } => None,
        },
        (Payload::Scalar(s), code) => decode_scalar(code, s, bad),
        _ => None,
    }
}

/// The scalar a member of `sdt` occupies in a memory image, at `off` (big endian).
fn memory_scalar(code: u8, data: &[u8], off: usize) -> Option<Scalar> {
    let b = |n: usize| data.get(off..off.checked_add(n)?);
    let two = || -> Option<[u8; 2]> { b(2)?.try_into().ok() };
    let four = || -> Option<[u8; 4]> { b(4)?.try_into().ok() };
    let eight = || -> Option<[u8; 8]> { b(8)?.try_into().ok() };
    Some(match code {
        sdt::BYTE => Scalar::Byte(*b(1)?.first()?),
        sdt::CHAR | sdt::USINT => Scalar::USInt(*b(1)?.first()?),
        sdt::SINT => Scalar::SInt(*b(1)?.first()? as i8),
        sdt::WORD | sdt::S5TIME | sdt::WCHAR | sdt::HW_ANY..=sdt::HW_ID_LAST => {
            Scalar::Word(u16::from_be_bytes(two()?))
        }
        sdt::INT => Scalar::Int(i16::from_be_bytes(two()?)),
        sdt::DATE | sdt::UINT | sdt::DB_ANY => Scalar::UInt(u16::from_be_bytes(two()?)),
        sdt::DWORD => Scalar::DWord(u32::from_be_bytes(four()?)),
        sdt::DINT | sdt::TIME => Scalar::DInt(i32::from_be_bytes(four()?)),
        sdt::REAL => Scalar::Real(f32::from_be_bytes(four()?)),
        sdt::TIME_OF_DAY | sdt::UDINT => Scalar::UDInt(u32::from_be_bytes(four()?)),
        sdt::LREAL => Scalar::LReal(f64::from_be_bytes(eight()?)),
        sdt::ULINT | sdt::LTOD => Scalar::ULInt(u64::from_be_bytes(eight()?)),
        sdt::LINT => Scalar::LInt(i64::from_be_bytes(eight()?)),
        sdt::LWORD => Scalar::LWord(u64::from_be_bytes(eight()?)),
        sdt::LTIME => Scalar::Timespan(i64::from_be_bytes(eight()?)),
        sdt::LDT => Scalar::Timestamp(u64::from_be_bytes(eight()?)),
        _ => return None,
    })
}

/// Bytes one elementary value of `code` takes in a memory image (the sizes `memory_scalar` reads).
fn scalar_size(code: u8) -> Option<usize> {
    Some(match code {
        sdt::BYTE | sdt::CHAR | sdt::USINT | sdt::SINT => 1,
        sdt::WORD
        | sdt::S5TIME
        | sdt::WCHAR
        | sdt::HW_ANY..=sdt::HW_ID_LAST
        | sdt::INT
        | sdt::DATE
        | sdt::UINT
        | sdt::DB_ANY => 2,
        sdt::DWORD | sdt::DINT | sdt::TIME | sdt::REAL | sdt::TIME_OF_DAY | sdt::UDINT => 4,
        sdt::LREAL
        | sdt::ULINT
        | sdt::LTOD
        | sdt::LINT
        | sdt::LWORD
        | sdt::LTIME
        | sdt::LDT
        | sdt::DATE_AND_TIME => 8,
        _ => return None,
    })
}

/// One elementary value (not a BOOL) of `code` at `off` in a memory image.
fn packed_scalar(code: u8, data: &[u8], off: usize, bad: &Invalid) -> Option<Value> {
    if code == sdt::DATE_AND_TIME {
        return checked(bad, dt_string(data.get(off..off.checked_add(8)?)?));
    }
    decode_scalar(code, &memory_scalar(code, data, off)?, bad)
}

/// A STRING (max length, length, characters) or WSTRING (the same in UTF-16 units) at `off` in a memory image.
fn packed_string(code: u8, data: &[u8], off: usize) -> Option<Value> {
    if code == sdt::WSTRING {
        let unit = |i: usize| -> Option<u16> {
            let at = off.checked_add(2 * i)?;
            Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?))
        };
        let len = usize::from(unit(1)?);
        let units = (0..len)
            .map(|i| unit(2 + i))
            .collect::<Option<Vec<u16>>>()?;
        Some(Value::String(String::from_utf16_lossy(&units)))
    } else {
        let len = usize::from(*data.get(off.checked_add(1)?)?);
        Some(Value::String(latin1(data.get(off + 2..off + 2 + len)?)))
    }
}

/// One member of a packed struct (spec 11.8).
fn packed_member(
    tree: &SymbolTree,
    m: &Member,
    data: &[u8],
    classic: bool,
    depth: usize,
    bad: &Invalid,
) -> Option<Value> {
    let off = if classic {
        m.layout.classic
    } else {
        m.layout.optimized
    } as usize;
    match m.layout.kind {
        1 => {
            if m.is_bool() {
                let byte = *data.get(off)?;
                return Some(Value::Bool(if m.softdatatype == sdt::BBOOL && !classic {
                    byte != 0
                } else {
                    byte >> m.bit() & 1 != 0
                }));
            }
            packed_scalar(m.softdatatype, data, off, bad)
        }
        // arrays of an elementary type or of strings: the elements back to back from the offset, flat (last
        // dimension fastest) as a whole-array read returns them (spec 11.8)
        3 | 4 => {
            let count = usize::try_from(m.layout.total()).ok()?;
            let at = |i: usize, size: usize| off.checked_add(i.checked_mul(size)?);
            if m.is_bool() {
                // a byte per slot in the optimized layout, a bit per slot in the classic one (bool_slot)
                return (0..count)
                    .map(|i| {
                        let p = bool_slot(&m.layout.counts, i)?;
                        let on = if classic {
                            *data.get(off.checked_add(p / 8)?)? >> (p % 8) & 1 != 0
                        } else {
                            *data.get(off.checked_add(p)?)? != 0
                        };
                        Some(Value::Bool(on))
                    })
                    .collect::<Option<Vec<_>>>()
                    .map(Value::Array);
            }
            let size = match m.softdatatype {
                sdt::STRING | sdt::WSTRING => {
                    let n = usize::from(m.layout.string_length?) + 2;
                    if m.softdatatype == sdt::WSTRING {
                        2 * n
                    } else if classic {
                        n.next_multiple_of(2)
                    } else {
                        n
                    }
                }
                code => scalar_size(code)?,
            };
            (0..count)
                .map(|i| match m.softdatatype {
                    sdt::STRING | sdt::WSTRING => packed_string(m.softdatatype, data, at(i, size)?),
                    code => packed_scalar(code, data, at(i, size)?, bad),
                })
                .collect::<Option<Vec<_>>>()
                .map(Value::Array)
        }
        2 => packed_string(m.softdatatype, data, off),
        5 => {
            let rid = m.layout.relation?;
            let sub = data.get(off..)?;
            if rid == DTL_RID {
                return checked(bad, dtl_string(sub.get(..12)?));
            }
            decode_packed(tree, rid, sub, classic, depth + 1, bad).map(Value::Struct)
        }
        6 | 7 => {
            let rid = m.layout.relation?;
            let (classic_size, optimized_size) = m.layout.struct_size?;
            let size = if classic {
                classic_size
            } else {
                optimized_size
            } as usize;
            // a size of 0 from the wire would decode the same bytes for every element
            if size == 0 {
                return None;
            }
            let count = usize::try_from(m.layout.total()).ok()?;
            (0..count)
                .map(|i| {
                    let start = off.checked_add(i.checked_mul(size)?)?;
                    let sub = data.get(start..start.saturating_add(size).min(data.len()))?;
                    if rid == DTL_RID {
                        return checked(bad, dtl_string(sub.get(..12)?));
                    }
                    decode_packed(tree, rid, sub, classic, depth + 1, bad).map(Value::Struct)
                })
                .collect::<Option<Vec<_>>>()
                .map(Value::Array)
        }
        _ => None,
    }
}

/// A packed struct's members by name, from the struct's own type. A member that cannot be decoded (a type the
/// browse has no type information for, a softdatatype the driver does not know) is its raw bytes, up to the next
/// member's offset, so the other members still decode. None if the type is unknown or a member starts past the
/// data (the data does not fit the type).
fn decode_packed(
    tree: &SymbolTree,
    rid: u32,
    data: &[u8],
    classic: bool,
    depth: usize,
    bad: &Invalid,
) -> Option<IndexMap<String, Value>> {
    if depth > 16 {
        return None;
    }
    let t = tree.types.get(&rid)?;
    let offset = |m: &Member| {
        (if classic {
            m.layout.classic
        } else {
            m.layout.optimized
        }) as usize
    };
    t.members
        .iter()
        .map(|m| {
            let start = offset(m);
            if start >= data.len() {
                return None;
            }
            // the member's bytes end where the next member starts (the last: where the struct's data ends)
            let end = t
                .members
                .iter()
                .map(offset)
                .filter(|&o| o > start)
                .min()
                .map_or(data.len(), |o| o.min(data.len()));
            let value = packed_member(tree, m, &data[..end], classic, depth, bad).unwrap_or_else(|| {
                log::debug!(
                    "S7comm-plus: {} of type 0x{rid:08X} (softdatatype {}, type 0x{:08X}) not decoded: raw bytes",
                    m.name,
                    m.softdatatype,
                    m.layout.relation.unwrap_or(0)
                );
                Value::Bytes(data[start..end].to_vec())
            });
            Some((m.name.clone(), value))
        })
        .collect()
}

// ------------------------------------------------------------------------------------------------ encode

pub(crate) fn bad_value(name: &str, value: &Value, why: &str) -> TagError {
    TagError::new(
        format!("Cannot write {} to {name}: {why}", value.py_repr()),
        ErrorKind::BadValue,
    )
}

pub(crate) fn int_in<T: TryFrom<i128>>(name: &str, value: &Value) -> Result<T, TagError> {
    value
        .as_i128()
        .and_then(|v| T::try_from(v).ok())
        .ok_or_else(|| bad_value(name, value, "not an integer in range"))
}

pub(crate) fn text<'a>(name: &str, value: &'a Value) -> Result<&'a str, TagError> {
    match value {
        Value::String(s) => Ok(s),
        _ => Err(bad_value(name, value, "expected a string")),
    }
}

/// A REAL: a finite number beyond its range is refused rather than stored as infinity (NaN and infinity are
/// written as they are).
pub(crate) fn real(name: &str, value: &Value) -> Result<f32, TagError> {
    let v = value
        .as_f64()
        .ok_or_else(|| bad_value(name, value, "expected a number"))?;
    let f = v as f32;
    if v.is_finite() && f.is_infinite() {
        return Err(bad_value(name, value, "out of the REAL range"));
    }
    Ok(f)
}

/// A DATE (days since 1990-01-01, 16 bits: 1990-01-01 to 2169-06-06, the range an S7-1500 accepts).
pub(crate) fn date_days(name: &str, value: &Value) -> Result<u16, TagError> {
    let bad = |why: &str| bad_value(name, value, why);
    let days = parse_date(text(name, value)?).ok_or_else(|| bad("expected YYYY-MM-DD"))?;
    u16::try_from(days - DATE_EPOCH_1990).map_err(|_| bad("DATE holds 1990-01-01 to 2169-06-06"))
}

/// Nanoseconds since 1970 of a DTL or LDT write, within the range of both.
fn ns_1970(name: &str, value: &Value, type_name: &str) -> Result<i128, TagError> {
    let bad = |why: &str| bad_value(name, value, why);
    let ns = parse_datetime(text(name, value)?)
        .ok_or_else(|| bad("expected an ISO 8601 date and time"))?;
    if !(0..=i128::from(i64::MAX)).contains(&ns) {
        return Err(bad(&format!("{type_name} holds 1970-01-01 to {LAST_NS}")));
    }
    Ok(ns)
}

/// One scalar of softdatatype `sdt` as the PLC returns it (spec 17.3).
fn encode_scalar(name: &str, code: u8, value: &Value) -> Result<Scalar, TagError> {
    let bad = |why: &str| bad_value(name, value, why);
    Ok(match code {
        sdt::BOOL | sdt::BBOOL => {
            Scalar::Bool(value.as_bool().ok_or_else(|| bad("expected a BOOL"))?)
        }
        sdt::BYTE => Scalar::Byte(int_in(name, value)?),
        sdt::CHAR => {
            let s = text(name, value)?;
            let mut chars = s.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if (c as u32) < 256 => Scalar::USInt(c as u32 as u8),
                _ => return Err(bad("expected one ISO-8859-1 character")),
            }
        }
        sdt::WORD => Scalar::Word(int_in(name, value)?),
        sdt::INT => Scalar::Int(int_in(name, value)?),
        sdt::DWORD => Scalar::DWord(int_in(name, value)?),
        sdt::DINT | sdt::TIME => Scalar::DInt(int_in(name, value)?),
        sdt::REAL => Scalar::Real(real(name, value)?),
        sdt::LREAL => Scalar::LReal(value.as_f64().ok_or_else(|| bad("expected a number"))?),
        sdt::ULINT => Scalar::ULInt(int_in(name, value)?),
        sdt::LINT => Scalar::LInt(int_in(name, value)?),
        sdt::LWORD => Scalar::LWord(int_in(name, value)?),
        sdt::USINT => Scalar::USInt(int_in(name, value)?),
        sdt::UINT | sdt::DB_ANY => Scalar::UInt(int_in(name, value)?),
        sdt::UDINT => Scalar::UDInt(int_in(name, value)?),
        sdt::SINT => Scalar::SInt(int_in(name, value)?),
        sdt::HW_ANY..=sdt::HW_ID_LAST => Scalar::Word(int_in(name, value)?),
        sdt::LTIME => Scalar::Timespan(int_in(name, value)?),
        sdt::WCHAR => {
            let s = text(name, value)?;
            let units: Vec<u16> = s.encode_utf16().collect();
            match units.as_slice() {
                [u] => Scalar::UInt(*u),
                _ => return Err(bad("expected one UTF-16 character")),
            }
        }
        sdt::S5TIME => Scalar::Word(
            s5time_word(int_in(name, value)?).ok_or_else(|| bad("S5TIME holds 0 to 9990 s"))?,
        ),
        sdt::DATE => Scalar::UInt(date_days(name, value)?),
        sdt::TIME_OF_DAY => {
            let ns = parse_time(text(name, value)?).ok_or_else(|| bad("expected HH:MM:SS.mmm"))?;
            Scalar::UDInt((ns / 1_000_000) as u32)
        }
        sdt::LTOD => Scalar::ULInt(
            parse_time(text(name, value)?).ok_or_else(|| bad("expected HH:MM:SS.nnnnnnnnn"))?,
        ),
        sdt::LDT => Scalar::Timestamp(ns_1970(name, value, "LDT")? as u64),
        _ => {
            return Err(TagError::new(
                format!(
                    "Writing {} ({name}) is not supported",
                    softdatatype_name(code)
                ),
                ErrorKind::BadRequest,
            ));
        }
    })
}

pub(crate) fn dt_bytes(name: &str, value: &Value) -> Result<Vec<u8>, TagError> {
    let bad = |why: &str| bad_value(name, value, why);
    let ns = parse_datetime(text(name, value)?)
        .ok_or_else(|| bad("expected an ISO 8601 date and time"))?;
    let days = ns.div_euclid(i128::from(DAY_NS)) as i64;
    let tod = ns.rem_euclid(i128::from(DAY_NS)) as u64;
    let (y, m, d) = civil_from_days(days);
    if !(1990..=2089).contains(&y) {
        return Err(bad("DATE_AND_TIME holds 1990 to 2089"));
    }
    let secs = tod / 1_000_000_000;
    let ms = (tod % 1_000_000_000 / 1_000_000) as u32;
    Ok(vec![
        to_bcd((y % 100) as u32),
        to_bcd(m),
        to_bcd(d),
        to_bcd((secs / 3600) as u32),
        to_bcd((secs / 60 % 60) as u32),
        to_bcd((secs % 60) as u32),
        to_bcd(ms / 10),
        ((ms % 10) as u8) << 4 | weekday(days),
    ])
}

pub(crate) fn dtl_bytes(name: &str, value: &Value) -> Result<Vec<u8>, TagError> {
    let ns = ns_1970(name, value, "DTL")?;
    let days = ns.div_euclid(i128::from(DAY_NS)) as i64;
    let tod = ns.rem_euclid(i128::from(DAY_NS)) as u64;
    let (y, m, d) = civil_from_days(days);
    let year = y as u16; // 1970 to 2262
    let secs = tod / 1_000_000_000;
    let mut out = year.to_be_bytes().to_vec();
    out.extend_from_slice(&[
        m as u8,
        d as u8,
        weekday(days),
        (secs / 3600) as u8,
        (secs / 60 % 60) as u8,
        (secs % 60) as u8,
    ]);
    out.extend_from_slice(&((tod % 1_000_000_000) as u32).to_be_bytes());
    Ok(out)
}

fn byte_array(bytes: Vec<u8>) -> WireValue {
    WireValue::array(dt::USINT, bytes.into_iter().map(Scalar::USInt).collect())
}

/// Encodes a value for one string, date or scalar (no arrays).
fn encode_one(
    tree: &SymbolTree,
    name: &str,
    leaf: &Member,
    value: &Value,
) -> Result<WireValue, TagError> {
    let bad = |why: &str| bad_value(name, value, why);
    match leaf.softdatatype {
        sdt::STRING | sdt::WSTRING => {
            let max = usize::from(leaf.layout.string_length.ok_or_else(|| {
                TagError::new(
                    format!("{name}: maximum string length unknown"),
                    ErrorKind::BadRequest,
                )
            })?);
            let s = text(name, value)?;
            if leaf.softdatatype == sdt::STRING {
                let mut bytes = Vec::with_capacity(max + 2);
                for c in s.chars() {
                    bytes.push(
                        u8::try_from(c as u32).map_err(|_| bad("STRING holds ISO-8859-1 only"))?,
                    );
                }
                if bytes.len() > max {
                    return Err(bad(&format!("longer than STRING[{max}]")));
                }
                let mut out = vec![max as u8, bytes.len() as u8];
                out.extend(bytes);
                out.resize(max + 2, 0);
                Ok(byte_array(out))
            } else {
                let units: Vec<u16> = s.encode_utf16().collect();
                if units.len() > max {
                    return Err(bad(&format!("longer than WSTRING[{max}]")));
                }
                let mut out = vec![max as u16, units.len() as u16];
                out.extend(units);
                out.resize(max + 2, 0);
                Ok(WireValue::array(
                    dt::UINT,
                    out.into_iter().map(Scalar::UInt).collect(),
                ))
            }
        }
        sdt::DATE_AND_TIME => Ok(byte_array(dt_bytes(name, value)?)),
        sdt::DTL => {
            let timestamp = tree
                .types
                .get(&DTL_RID)
                .map(|t| t.timestamp)
                .ok_or_else(|| {
                    TagError::new("DTL type information missing", ErrorKind::BadRequest)
                })?;
            Ok(WireValue::scalar(Scalar::Struct(Box::new(
                Struct::Packed {
                    id: DTL_RID,
                    timestamp,
                    flags: 2,
                    element_size: None,
                    data: dtl_bytes(name, value)?,
                },
            ))))
        }
        code if leaf.layout.is_struct()
            || leaf.layout.is_struct_array()
            || matches!(code, sdt::STRUCT | sdt::FB_INSTANCE | sdt::IEC_TIMER) =>
        {
            Err(TagError::new(
                format!("{name} is a structure: write its members"),
                ErrorKind::BadRequest,
            ))
        }
        code => Ok(WireValue::scalar(encode_scalar(name, code, value)?)),
    }
}

/// The type of the whole STRUCT or UDT `a` names (also one element of an array of them), which [`encode_struct`]
/// writes. Not the system types: a DTL goes through [`encode`], a timer is written by its members.
pub(crate) fn struct_to_write(a: &Address) -> Option<u32> {
    let l = &a.leaf.layout;
    let whole = l.is_struct() && !l.is_fb_instance() || l.is_struct_array() && a.element;
    l.relation
        .filter(|_| whole && a.leaf.softdatatype == sdt::STRUCT)
}

/// Encodes a whole STRUCT or UDT of type `rid` into `now`, the packed value just read from the same address: a
/// write takes the type, the timestamp, the flags and the size of a read (spec 17.3). `value` holds every member.
pub(crate) fn encode_struct(
    tree: &SymbolTree,
    name: &str,
    rid: u32,
    value: &Value,
    mut now: WireValue,
) -> Result<WireValue, TagError> {
    let Payload::Scalar(Scalar::Struct(s)) = &mut now.payload else {
        return Err(not_packable(name));
    };
    let Struct::Packed {
        flags,
        element_size: None,
        data,
        ..
    } = s.as_mut()
    else {
        return Err(not_packable(name));
    };
    let classic = *flags & 1 != 0;
    pack_struct(tree, name, rid, value, data, classic, 0)?;
    Ok(now)
}

fn not_packable(name: &str) -> TagError {
    TagError::new(
        format!("{name} cannot be written as part of a whole structure: write the members"),
        ErrorKind::BadRequest,
    )
}

fn pack_struct(
    tree: &SymbolTree,
    name: &str,
    rid: u32,
    value: &Value,
    data: &mut [u8],
    classic: bool,
    depth: usize,
) -> Result<(), TagError> {
    let t = tree
        .types
        .get(&rid)
        .filter(|_| depth <= 16)
        .ok_or_else(|| not_packable(name))?;
    let Value::Struct(given) = value else {
        return Err(bad_value(name, value, "expected a structure"));
    };
    let bad =
        |why: String| TagError::new(format!("Cannot write {name}: {why}"), ErrorKind::BadValue);
    if let Some(m) = t.members.iter().find(|m| !given.contains_key(&m.name)) {
        return Err(bad(format!("member {} is missing", m.name)));
    }
    if let Some(k) = given
        .keys()
        .find(|k| t.members.iter().all(|m| m.name != **k))
    {
        return Err(bad(format!("no member {k}")));
    }
    t.members.iter().try_for_each(|m| {
        let path = format!("{name}.{}", m.name);
        pack_member(tree, &path, m, &given[&m.name], data, classic, depth)
    })
}

/// Puts one member into a packed struct: the reverse of [`packed_member`].
fn pack_member(
    tree: &SymbolTree,
    name: &str,
    m: &Member,
    value: &Value,
    data: &mut [u8],
    classic: bool,
    depth: usize,
) -> Result<(), TagError> {
    let l = &m.layout;
    let off = if classic { l.classic } else { l.optimized } as usize;
    let data = data.get_mut(off..).ok_or_else(|| not_packable(name))?;
    if !l.is_array() {
        return match l.kind {
            1 if m.is_bool() => {
                let bit = (m.softdatatype != sdt::BBOOL || classic).then(|| usize::from(m.bit()));
                pack_bool(name, value, data, bit)
            }
            _ => pack_one(tree, name, m, value, data, classic, depth),
        };
    }
    let Value::Array(items) = value else {
        return Err(bad_value(name, value, "expected a list"));
    };
    if items.len() as u64 != l.total() {
        let why = format!("expected {} elements", l.total());
        return Err(bad_value(name, value, &why));
    }
    for (i, item) in items.iter().enumerate() {
        let name = format!("{name}[element {i}]");
        if m.is_bool() {
            // a byte per slot in the optimized layout, a bit per slot in the classic one
            let slot = bool_slot(&l.counts, i).ok_or_else(|| not_packable(&name))?;
            let (byte, bit) = if classic {
                (slot / 8, Some(slot % 8))
            } else {
                (slot, None)
            };
            let at = data.get_mut(byte..).ok_or_else(|| not_packable(&name))?;
            pack_bool(&name, item, at, bit)?;
            continue;
        }
        let size = match (m.softdatatype, l.struct_size) {
            (_, Some((c, o))) => Some(if classic { c } else { o } as usize),
            (sdt::STRING, _) => l.string_length.map(|n| {
                let n = usize::from(n) + 2;
                if classic { n.next_multiple_of(2) } else { n }
            }),
            (sdt::WSTRING, _) => l.string_length.map(|n| 2 * (usize::from(n) + 2)),
            (code, _) => scalar_size(code),
        };
        let at = size
            .filter(|&n| n > 0)
            .and_then(|n| i.checked_mul(n))
            .and_then(|start| data.get_mut(start..))
            .ok_or_else(|| not_packable(&name))?;
        pack_one(tree, &name, m, item, at, classic, depth)?;
    }
    Ok(())
}

/// A BOOL at the start of `data`: a whole byte, or one bit of it.
fn pack_bool(
    name: &str,
    value: &Value,
    data: &mut [u8],
    bit: Option<usize>,
) -> Result<(), TagError> {
    let on = value
        .as_bool()
        .ok_or_else(|| bad_value(name, value, "expected a BOOL"))?;
    let byte = data.first_mut().ok_or_else(|| not_packable(name))?;
    *byte = match bit {
        None => u8::from(on),
        Some(bit) => *byte & !(1 << bit) | u8::from(on) << bit,
    };
    Ok(())
}

/// One value that is not a BOOL (a member, or an element of an array member) at the start of `data`.
fn pack_one(
    tree: &SymbolTree,
    name: &str,
    m: &Member,
    value: &Value,
    data: &mut [u8],
    classic: bool,
    depth: usize,
) -> Result<(), TagError> {
    let bytes = match (m.softdatatype, m.layout.relation) {
        (sdt::DTL, _) | (_, Some(DTL_RID)) => dtl_bytes(name, value)?,
        (_, Some(rid)) => {
            return pack_struct(tree, name, rid, value, data, classic, depth + 1);
        }
        _ => {
            let wire = encode_one(tree, name, m, value)?;
            let mut out = Vec::new();
            let scalars = match &wire.payload {
                Payload::Scalar(s) => std::slice::from_ref(s),
                Payload::Array(items) => items.as_slice(),
                _ => return Err(not_packable(name)),
            };
            for s in scalars {
                out.extend(memory_bytes(s).ok_or_else(|| not_packable(name))?);
            }
            out
        }
    };
    data.get_mut(..bytes.len())
        .ok_or_else(|| not_packable(name))?
        .copy_from_slice(&bytes);
    Ok(())
}

/// The bytes of one scalar in a memory image (big endian).
fn memory_bytes(s: &Scalar) -> Option<Vec<u8>> {
    Some(match s {
        Scalar::USInt(v) | Scalar::Byte(v) => vec![*v],
        Scalar::SInt(v) => v.to_be_bytes().to_vec(),
        Scalar::UInt(v) | Scalar::Word(v) => v.to_be_bytes().to_vec(),
        Scalar::Int(v) => v.to_be_bytes().to_vec(),
        Scalar::UDInt(v) | Scalar::DWord(v) => v.to_be_bytes().to_vec(),
        Scalar::DInt(v) => v.to_be_bytes().to_vec(),
        Scalar::Real(v) => v.to_be_bytes().to_vec(),
        Scalar::LReal(v) => v.to_be_bytes().to_vec(),
        Scalar::ULInt(v) | Scalar::LWord(v) | Scalar::Timestamp(v) => v.to_be_bytes().to_vec(),
        Scalar::LInt(v) | Scalar::Timespan(v) => v.to_be_bytes().to_vec(),
        _ => return None,
    })
}

/// Encodes a write value for its address (spec 17.3), but not a whole STRUCT or UDT ([`encode_struct`]). Whole
/// BOOL arrays are refused (`BadRequest`); a value that does not fit is `BadValue`.
pub(crate) fn encode(
    tree: &SymbolTree,
    name: &str,
    address: &Address,
    value: &Value,
) -> Result<WireValue, TagError> {
    let leaf = &address.leaf;
    if !leaf.layout.is_array() || address.element {
        if address.element && leaf.layout.is_struct_array() && leaf.softdatatype != sdt::DTL {
            return Err(TagError::new(
                format!("{name} is a structure: write its members"),
                ErrorKind::BadRequest,
            ));
        }
        return encode_one(tree, name, leaf, value);
    }
    if leaf.is_bool() {
        return Err(TagError::new(
            format!("{name} is a BOOL array: write the elements"),
            ErrorKind::BadRequest,
        ));
    }
    if leaf.layout.is_struct_array()
        || matches!(
            leaf.softdatatype,
            sdt::DATE_AND_TIME | sdt::STRING | sdt::WSTRING | sdt::DTL
        )
    {
        return Err(TagError::new(
            format!("{name}: write the elements"),
            ErrorKind::BadRequest,
        ));
    }
    let Value::Array(items) = value else {
        return Err(bad_value(name, value, "expected a list"));
    };
    let total = leaf.layout.total();
    if items.len() as u64 != total {
        return Err(bad_value(
            name,
            value,
            &format!("expected {total} elements"),
        ));
    }
    let scalars = items
        .iter()
        .map(|v| encode_scalar(name, leaf.softdatatype, v))
        .collect::<Result<Vec<_>, _>>()?;
    let datatype = scalars.first().map_or(dt::NULL, Scalar::datatype);
    Ok(WireValue::array(datatype, scalars))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::s7plus::browse::tests::sample_tree;
    use crate::s7plus::codec::Cursor;

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.chars().filter(char::is_ascii_hexdigit).collect();
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
            .collect()
    }

    fn wire(h: &str) -> WireValue {
        WireValue::decode(&mut Cursor::new(&hex(h))).expect("wire")
    }

    fn read(tree: &SymbolTree, name: &str, h: &str) -> (Value, String) {
        let a = tree.resolve(name).expect("resolve");
        read_value(tree, &a, &wire(h)).expect("a valid value")
    }

    #[test]
    fn the_read_example_values_decode() {
        let tree = sample_tree();
        assert_eq!(
            read(&tree, "Line1.Conveyor.Speed", "000e3fc00000"),
            (Value::Real(1.5), "REAL".into())
        );
        assert_eq!(
            read(&tree, "Line1.Conveyor.Running", "000101"),
            (Value::Bool(true), "BOOL".into())
        );
        assert_eq!(
            read(&tree, "Line1.Count", "0008fd54"),
            (Value::DInt(-300), "DINT".into())
        );
        assert_eq!(
            read(&tree, "Line1.Total", "0005cbad07"),
            (Value::ULInt(1_234_567), "ULINT".into())
        );
        assert_eq!(
            read(&tree, "Line1.Recipe", "10020c0a044d697831000000000000"),
            (Value::String("Mix1".into()), "STRING".into())
        );
        assert_eq!(
            read(&tree, "Line1.Label", "1003060004 0002 004f 004b 0000 0000"),
            (Value::String("OK".into()), "WSTRING".into())
        );
        assert_eq!(
            read(
                &tree,
                "Line1.Stamp",
                "00170200004310ff4ad6dfd5774c020c07ea0b120410222e05f5e100"
            ),
            (
                Value::String("2026-11-18T16:34:46.100000000".into()),
                "DTL".into()
            )
        );
        assert_eq!(
            read(&tree, "StartButton", "000100"),
            (Value::Bool(false), "BOOL".into())
        );
    }

    #[test]
    fn whole_arrays_and_bool_arrays() {
        let tree = sample_tree();
        let mut h = String::from("1003 32");
        for i in 0..50u16 {
            h.push_str(&format!("{i:04x}"));
        }
        let (v, t) = read(&tree, "Line1.Items", &h);
        assert_eq!(t, "UINT[50]");
        let Value::Array(items) = v else {
            panic!("array")
        };
        assert_eq!(items[3], Value::UInt(3));
        let mut h = String::from("100a20 10");
        h.push_str(&"00".repeat(31));
        let (v, t) = read(&tree, "Line1.Flags", &h);
        assert_eq!(t, "BOOL[256]");
        let Value::Array(bits) = v else {
            panic!("array")
        };
        assert_eq!(bits.len(), 256);
        assert_eq!(bits.iter().position(|b| *b == Value::Bool(true)), Some(4));
        let (v, t) = read(&tree, "Line1.Items[4]", "00030007");
        assert_eq!((v, t.as_str()), (Value::UInt(7), "UINT"));
    }

    #[test]
    fn unexpected_wire_types_decode_generically() {
        let tree = sample_tree();
        let (v, t) = read(&tree, "Line1.Count", "000e3fc00000");
        assert_eq!((v, t.as_str()), (Value::Real(1.5), "Real"));
        let (v, t) = read(&tree, "Line1.Count", "100302 0001 0002");
        assert_eq!(v, Value::Array(vec![Value::UInt(1), Value::UInt(2)]));
        assert_eq!(t, "UInt[]");
    }

    fn member(sdt: u8) -> Member {
        Member {
            name: "X".into(),
            lid: 1,
            crc: 0,
            softdatatype: sdt,
            flags: 0x8000,
            bit_info: 0,
            layout: crate::s7plus::browse::Layout {
                kind: 8,
                ..Default::default()
            },
        }
    }

    fn roundtrip(sdt: u8, value: Value, wire_hex: Option<&str>) {
        let tree = sample_tree();
        let leaf = member(sdt);
        let w = encode_one(&tree, "X", &leaf, &value).expect("encode");
        if let Some(h) = wire_hex {
            assert_eq!(w.to_bytes(), hex(h), "{sdt} encode");
        }
        assert_eq!(
            decode_one(&tree, &leaf, &w, &Invalid::default()),
            Some(value),
            "{sdt} decode"
        );
    }

    #[test]
    fn each_type_roundtrips_through_its_wire_form() {
        roundtrip(1, Value::Bool(true), Some("000101"));
        roundtrip(40, Value::Bool(false), Some("000100"));
        roundtrip(2, Value::USInt(0x10), Some("000a10"));
        roundtrip(4, Value::UInt(0xBEEF), Some("000bbeef"));
        roundtrip(5, Value::Int(-2), Some("0007fffe"));
        roundtrip(6, Value::UDInt(0xDEAD_BEEF), Some("000cdeadbeef"));
        roundtrip(7, Value::DInt(-300), Some("0008fd54"));
        roundtrip(8, Value::Real(2.25), Some("000e40100000"));
        roundtrip(11, Value::DInt(5000), Some("0008a708"));
        roundtrip(48, Value::LReal(-1.0), Some("000fbff0000000000000"));
        roundtrip(49, Value::ULInt(1_234_567), Some("0005cbad07"));
        roundtrip(50, Value::LInt(-1), Some("00097f"));
        roundtrip(51, Value::ULInt(1), Some("000d0000000000000001"));
        roundtrip(52, Value::USInt(200), Some("0002c8"));
        roundtrip(53, Value::UInt(7), Some("00030007"));
        roundtrip(54, Value::UDInt(300), Some("0004822c"));
        roundtrip(55, Value::SInt(-5), Some("0006fb"));
        roundtrip(64, Value::LInt(-5_000_000_000), None);
        roundtrip(208, Value::UInt(5), Some("00030005"));
        roundtrip(3, Value::String("A".into()), Some("000241"));
        roundtrip(61, Value::String("\u{3a9}".into()), Some("000303a9"));
        roundtrip(9, Value::String("2026-11-18".into()), None);
        roundtrip(10, Value::String("16:34:46.100".into()), None);
        roundtrip(65, Value::String("16:34:46.100000001".into()), None);
        roundtrip(
            66,
            Value::String("2026-11-18T16:34:46.100000000".into()),
            None,
        );
        roundtrip(12, Value::DInt(2500), Some("000b0250"));
        roundtrip(12, Value::DInt(9_990_000), Some("000b3999"));
    }

    #[test]
    fn strings_and_date_and_time_and_dtl() {
        let tree = sample_tree();
        let recipe = tree.resolve("Line1.Recipe").expect("recipe");
        let w = encode(
            &tree,
            "Line1.Recipe",
            &recipe,
            &Value::String("Mix2".into()),
        )
        .expect("encode");
        assert_eq!(w.to_bytes(), hex("10020c0a044d697832000000000000"));
        assert!(matches!(
            encode(&tree, "Line1.Recipe", &recipe, &Value::String("x".repeat(11))),
            Err(e) if e.kind == ErrorKind::BadValue
        ));
        let label = tree.resolve("Line1.Label").expect("label");
        let w = encode(&tree, "Line1.Label", &label, &Value::String("OK".into())).expect("encode");
        assert_eq!(w.to_bytes(), hex("1003060004 0002 004f 004b 0000 0000"));
        let stamp = tree.resolve("Line1.Stamp").expect("stamp");
        let w = encode(
            &tree,
            "Line1.Stamp",
            &stamp,
            &Value::String("2026-11-18T16:34:46.1".into()),
        )
        .expect("dtl");
        assert_eq!(
            w.to_bytes(),
            hex("00170200004310ff4ad6dfd5774c020c07ea0b120410222e05f5e100")
        );
        let dt = member(14);
        let w = encode_one(
            &tree,
            "X",
            &dt,
            &Value::String("2026-11-18T16:34:46.123".into()),
        )
        .expect("dt");
        // BCD 26 11 18 16 34 46, ms 12 / 3, Wednesday = 4
        assert_eq!(w.to_bytes(), hex("1002 08 26 11 18 16 34 46 12 34"));
        assert_eq!(
            decode_one(&tree, &dt, &w, &Invalid::default()),
            Some(Value::String("2026-11-18T16:34:46.123".into()))
        );
    }

    #[test]
    fn writes_refuse_structs_bool_arrays_and_bad_values() {
        let tree = sample_tree();
        let refuse = |name: &str, value: Value, kind: ErrorKind| {
            let a = tree.resolve(name).expect(name);
            assert_eq!(
                encode(&tree, name, &a, &value).expect_err(name).kind,
                kind,
                "{name}"
            );
        };
        refuse("Line1.Conveyor", Value::Bool(true), ErrorKind::BadRequest);
        refuse("Line1.Flags", Value::Array(vec![]), ErrorKind::BadRequest);
        refuse("Line1.Parts[1]", Value::Bool(true), ErrorKind::BadRequest);
        refuse("Line1.Count", Value::LInt(1 << 40), ErrorKind::BadValue);
        refuse("Line1.Count", Value::Real(1.0), ErrorKind::BadValue);
        refuse(
            "Line1.Conveyor.Running",
            Value::DInt(2),
            ErrorKind::BadValue,
        );
        refuse(
            "Line1.Items",
            Value::Array(vec![Value::UInt(1)]),
            ErrorKind::BadValue,
        );
        refuse(
            "Line1.Stamp",
            Value::String("yesterday".into()),
            ErrorKind::BadValue,
        );
        let flag = tree.resolve("Line1.Flags[3]").expect("flag");
        let w = encode(&tree, "Line1.Flags[3]", &flag, &Value::Bool(true)).expect("element");
        assert_eq!(w.to_bytes(), hex("000101"));
        let items = tree.resolve("Line1.Items").expect("items");
        let values = Value::Array((0..50).map(Value::DInt).collect());
        let w = encode(&tree, "Line1.Items", &items, &values).expect("array");
        assert_eq!(&w.to_bytes()[..5], &hex("1003 32 0000"));
    }

    #[test]
    fn string_array_elements_are_written_with_their_declared_length() {
        let tree = sample_tree();
        let a = tree.resolve("Line1.Names[1]").expect("names");
        let w = encode(&tree, "Line1.Names[1]", &a, &Value::String("ab".into())).expect("element");
        let Payload::Array(units) = &w.payload else {
            panic!("a UInt array")
        };
        assert_eq!(units.len(), 26, "24 characters + max and length");
        assert_eq!(
            &units[..4],
            &[
                Scalar::UInt(24),
                Scalar::UInt(2),
                Scalar::UInt(u16::from(b'a')),
                Scalar::UInt(u16::from(b'b'))
            ]
        );
        let long = Value::String("x".repeat(25));
        assert_eq!(
            encode(&tree, "Line1.Names[1]", &a, &long)
                .expect_err("too long")
                .kind,
            ErrorKind::BadValue
        );
        // a string without a known maximum length is refused instead of guessed
        let mut unknown = a.clone();
        unknown.leaf.layout.string_length = None;
        assert_eq!(
            encode(&tree, "X", &unknown, &Value::String("ab".into()))
                .expect_err("unknown")
                .kind,
            ErrorKind::BadRequest
        );
    }

    #[test]
    fn packed_structs_decode_by_their_type() {
        // an IEC_TIMER-like type: ST, PT, ET TIME at 0, 4, 8; RU / IN / Q bits 0 / 1 / 2 of byte 12
        let timer = crate::s7plus::browse::tests::type_object(
            0x0200_001F,
            "",
            7,
            vec![
                crate::s7plus::browse::tests::element("ST", 1, 11, 1, 0, &[0, 0]),
                crate::s7plus::browse::tests::element("PT", 2, 11, 1, 0, &[4, 4]),
                crate::s7plus::browse::tests::element("ET", 3, 11, 1, 0, &[8, 8]),
                crate::s7plus::browse::tests::element("RU", 4, 1, 1, 0, &[12, 12]),
                crate::s7plus::browse::tests::element("IN", 5, 1, 1, 1, &[12, 12]),
                crate::s7plus::browse::tests::element("Q", 6, 1, 1, 2, &[12, 12]),
            ],
        );
        let mut tree = sample_tree();
        for t in crate::s7plus::browse::type_infos(&[timer]) {
            tree.types.insert(t.rid, t);
        }
        let data = hex("00000001 000003e8 000001f4 06");
        let v =
            decode_packed(&tree, 0x0200_001F, &data, false, 0, &Invalid::default()).expect("timer");
        assert_eq!(v["PT"], Value::DInt(1000));
        assert_eq!(v["ET"], Value::DInt(500));
        assert_eq!(v["RU"], Value::Bool(false));
        assert_eq!(v["IN"], Value::Bool(true));
        assert_eq!(v["Q"], Value::Bool(true));
        // a struct of the sample tree read whole
        let (v, t) = read(
            &tree,
            "Line1.Conveyor",
            "0017 92010005 000000000000000b 02 06 01 00 3fc00000",
        );
        assert_eq!(t, "Line1_Conveyor_Struct");
        let Value::Struct(m) = v else {
            panic!("struct")
        };
        assert_eq!(m["Running"], Value::Bool(true));
        assert_eq!(m["Speed"], Value::Real(1.5));
        // too short: bytes, never a panic
        let (v, _) = read(
            &tree,
            "Line1.Conveyor",
            "0017 92010005 000000000000000b 02 01 01",
        );
        assert_eq!(v, Value::Bytes(vec![1]));
    }

    #[test]
    fn structs_with_elementary_arrays_decode_member_by_member() {
        use crate::s7plus::browse::tests::{element, type_object};
        // Count INT; Levels ARRAY[1..3] OF REAL; Grid ARRAY[0..1, 0..2] OF INT, at the same offsets in both layouts
        let mut grid = vec![0, 14, 14, 0, 6];
        grid.extend([0, 0, 0, 0, 0, 0, 3, 2, 0, 0, 0, 0]); // innermost dimension first
        let udt = type_object(
            0x9100_0002,
            "",
            13,
            vec![
                element("Count", 1, sdt::INT, 1, 0, &[0, 0]),
                element("Levels", 2, sdt::REAL, 3, 0, &[0, 2, 2, 1, 3]),
                element("Grid", 3, sdt::INT, 4, 0, &grid),
            ],
        );
        let mut tree = sample_tree();
        for t in crate::s7plus::browse::type_infos(&[udt]) {
            tree.types.insert(t.rid, t);
        }
        let data = hex("0007 3f800000 40000000 40400000 0001 0002 0003 0004 0005 0006");
        for classic in [false, true] {
            let v = decode_packed(&tree, 0x9100_0002, &data, classic, 0, &Invalid::default())
                .expect("udt");
            assert_eq!(v["Count"], Value::Int(7));
            assert_eq!(
                v["Levels"],
                Value::Array(vec![Value::Real(1.0), Value::Real(2.0), Value::Real(3.0)])
            );
            assert_eq!(v["Grid"], Value::Array((1..=6).map(Value::Int).collect()));
        }
        // too short for the last array: that member is its bytes, never a panic
        let v = decode_packed(
            &tree,
            0x9100_0002,
            &data[..25],
            false,
            0,
            &Invalid::default(),
        )
        .expect("udt");
        assert_eq!(v["Count"], Value::Int(7));
        assert_eq!(v["Grid"], Value::Bytes(data[14..25].to_vec()));
        // a member past the end: the data does not fit the type
        assert!(
            decode_packed(
                &tree,
                0x9100_0002,
                &data[..10],
                false,
                0,
                &Invalid::default()
            )
            .is_none()
        );
    }

    #[test]
    fn a_member_that_cannot_be_decoded_is_its_bytes_and_the_others_decode() {
        use crate::s7plus::browse::tests::{element, type_object};
        // Head INT; Inner a STRUCT of type 0x9101_0002 { A INT; B DINT }; Tail INT
        let inner = type_object(
            0x9101_0002,
            "",
            13,
            vec![
                element("A", 1, sdt::INT, 1, 0, &[0, 0]),
                element("B", 2, sdt::DINT, 1, 0, &[2, 2]),
            ],
        );
        let outer = type_object(
            0x9100_0002,
            "",
            13,
            vec![
                element("Head", 1, sdt::INT, 1, 0, &[0, 0]),
                // offset info type 5: two u16, optimized and classic offset, relation ID
                element("Inner", 2, sdt::STRUCT, 5, 0, &[0, 2, 2, 0x9101_0002]),
                element("Tail", 3, sdt::INT, 1, 0, &[8, 8]),
            ],
        );
        let data = hex("0001 0005 00000007 0009");
        let mut tree = sample_tree();
        for t in crate::s7plus::browse::type_infos(&[inner, outer.clone()]) {
            tree.types.insert(t.rid, t);
        }
        let v =
            decode_packed(&tree, 0x9100_0002, &data, false, 0, &Invalid::default()).expect("udt");
        let Value::Struct(inner) = &v["Inner"] else {
            panic!("a nested structure: {v:?}")
        };
        assert_eq!(inner["B"], Value::DInt(7));
        assert_eq!(v["Tail"], Value::Int(9));
        // the same with no type information for the STRUCT: its bytes, the rest still decoded
        let mut tree = sample_tree();
        for t in crate::s7plus::browse::type_infos(&[outer]) {
            tree.types.insert(t.rid, t);
        }
        let v =
            decode_packed(&tree, 0x9100_0002, &data, false, 0, &Invalid::default()).expect("udt");
        assert_eq!(v["Head"], Value::Int(1));
        assert_eq!(v["Inner"], Value::Bytes(hex("0005 00000007")));
        assert_eq!(v["Tail"], Value::Int(9));
    }

    /// Two types as a CPU 1516 (V3.1, PLCSIM Advanced V7) sent them, in an optimized and a standard DB.
    fn bench_types() -> SymbolTree {
        use crate::s7plus::browse::tests::{element, type_object};
        // B3 ARRAY[0..2] OF BOOL; Next BYTE; B9 ARRAY[0..1, 0..8] OF BOOL; Tail INT
        let mut b9 = vec![0, 11, 4, 0, 18];
        b9.extend([0, 0, 0, 0, 0, 0, 9, 2, 0, 0, 0, 0]);
        let bools = type_object(
            0x9100_0010,
            "",
            14,
            vec![
                element("B3", 1, sdt::BOOL, 3, 0, &[0, 2, 0, 0, 3]),
                element("Next", 2, sdt::BYTE, 1, 0, &[2, 10]),
                element("B9", 3, sdt::BOOL, 4, 0, &b9),
                element("Tail", 4, sdt::INT, 1, 0, &[8, 0]),
            ],
        );
        // S9 ARRAY[0..1] OF STRING[9]; W ARRAY[0..1] OF WSTRING[5]; C ARRAY[0..2] OF CHAR; Tail INT
        let strings = type_object(
            0x9100_0011,
            "",
            15,
            vec![
                element("S9", 1, sdt::STRING, 3, 0, &[9 | 11 << 16, 30, 0, 0, 2]),
                element("W", 2, sdt::WSTRING, 3, 0, &[5 | 7 << 16, 0, 24, 0, 2]),
                element("C", 3, sdt::CHAR, 3, 0, &[0, 52, 52, 0, 3]),
                element("Tail", 4, sdt::INT, 1, 0, &[56, 28]),
            ],
        );
        let mut tree = sample_tree();
        for t in crate::s7plus::browse::type_infos(&[bools, strings]) {
            tree.types.insert(t.rid, t);
        }
        tree
    }

    #[test]
    fn bool_and_string_arrays_in_structs_decode_in_both_layouts() {
        let tree = bench_types();
        let (t, f) = (Value::Bool(true), Value::Bool(false));
        let b9 = Value::Array(vec![
            t.clone(),
            f.clone(),
            f.clone(),
            f.clone(),
            f.clone(),
            f.clone(),
            f.clone(),
            f.clone(),
            t.clone(),
            f.clone(),
            t.clone(),
            f.clone(),
            f.clone(),
            f.clone(),
            f.clone(),
            f.clone(),
            f.clone(),
            t.clone(),
        ]);
        // optimized: a byte per BOOL, each row of B9 padded to 16; members not in declaration order
        let opt = hex("0042 000101 0000000000 5a \
             01000000000000000100000000000000 00010000000000000100000000000000");
        // classic: a bit per BOOL, each row of B9 padded to 16 bits
        let classic = hex("06 00 5a 00 0101 0201 0042");
        for (data, is_classic) in [(opt, false), (classic, true)] {
            let v = decode_packed(
                &tree,
                0x9100_0010,
                &data,
                is_classic,
                0,
                &Invalid::default(),
            )
            .expect("bools");
            assert_eq!(
                v["B3"],
                Value::Array(vec![f.clone(), t.clone(), t.clone()]),
                "{is_classic}"
            );
            assert_eq!(v["Next"], Value::USInt(0x5A));
            assert_eq!(v["B9"], b9, "{is_classic}");
            assert_eq!(v["Tail"], Value::Int(66));
        }
        // STRING[9] elements 11 bytes apart (optimized) or 12 (classic, even); WSTRING[5] 14 in both
        let opt = hex(
            "0005000200680069000000000000 000500050077006f0072006c0064 002c \
             0903616263000000000000 09096465666768696a6b6c 78797a",
        );
        let classic = hex("090361626300000000000000 09096465666768696a6b6c 00 \
             0005000200680069000000000000 000500050077006f0072006c0064 78797a 00 002c");
        let text =
            |v: &[&str]| Value::Array(v.iter().map(|s| Value::String((*s).into())).collect());
        for (data, is_classic) in [(opt, false), (classic, true)] {
            let v = decode_packed(
                &tree,
                0x9100_0011,
                &data,
                is_classic,
                0,
                &Invalid::default(),
            )
            .expect("strings");
            assert_eq!(v["S9"], text(&["abc", "defghijkl"]), "{is_classic}");
            assert_eq!(v["W"], text(&["hi", "world"]), "{is_classic}");
            assert_eq!(v["C"], text(&["x", "y", "z"]));
            assert_eq!(v["Tail"], Value::Int(44));
        }
    }

    #[test]
    fn whole_multi_dimensional_bool_arrays_drop_the_row_padding() {
        // Line1.Bits ARRAY[0..2, 0..4] OF BOOL: one Bool per padded slot (optimized) or bytes (classic)
        let tree = sample_tree();
        let mut slots = [0u8; 24];
        for p in [0, 9, 12, 20] {
            slots[p] = 1; // [0,0], [1,1], [1,4], [2,4]
        }
        let mut h = String::from("1001 18");
        h.extend(slots.iter().map(|b| format!("{b:02x}")));
        let want: Vec<Value> = (0..15)
            .map(|i| Value::Bool(matches!(i, 0 | 6 | 9 | 14)))
            .collect();
        let (v, t) = read(&tree, "Line1.Bits", &h);
        assert_eq!((v, t.as_str()), (Value::Array(want.clone()), "BOOL[3,5]"));
        let (v, _) = read(&tree, "Line1.Bits", "100a 03 01 12 10");
        assert_eq!(v, Value::Array(want));
    }

    #[test]
    fn arrays_of_structs_decode_from_one_packed_struct() {
        let tree = sample_tree();
        // Parts: ARRAY[0..2] of {Weight REAL, Count DINT}, 8 bytes each, as a real CPU sends it
        let (v, t) = read(
            &tree,
            "Line1.Parts",
            "1017 91000001 000000000000000c 8802 08 18 3fc0000000000001 4000000000000002 4040000000000003",
        );
        assert_eq!(t, "0x91000001[3]");
        let Value::Array(parts) = v else {
            panic!("array: {v:?}")
        };
        assert_eq!(parts.len(), 3);
        let Value::Struct(last) = &parts[2] else {
            panic!("struct")
        };
        assert_eq!(last["Weight"], Value::Real(3.0));
        assert_eq!(last["Count"], Value::DInt(3));
        // one element: the same form with one element's bytes
        let (v, _) = read(
            &tree,
            "Line1.Parts[1]",
            "1017 91000001 000000000000000c 8802 08 08 4000000000000002",
        );
        let Value::Struct(part) = v else {
            panic!("struct: {v:?}")
        };
        assert_eq!(part["Count"], Value::DInt(2));
        // a size that does not divide the data: generic bytes, never a panic
        let (v, _) = read(
            &tree,
            "Line1.Parts",
            "1017 91000001 000000000000000c 8802 02 03 010203",
        );
        assert_eq!(v, Value::Bytes(vec![1, 2, 3]));
    }

    /// `Line1.Names` (ARRAY[0..2] OF WSTRING[24]) made an array of `n` elements of `sdt` (STRING[`len`]).
    fn array_of(tree: &SymbolTree, sdt: u8, len: Option<u16>, n: u32) -> Address {
        let mut a = tree.resolve("Line1.Names").expect("names");
        a.leaf.softdatatype = sdt;
        a.leaf.layout.string_length = len;
        a.leaf.layout.counts = vec![n];
        a
    }

    #[test]
    fn whole_string_and_date_and_time_arrays_decode_element_by_element() {
        let tree = sample_tree();
        let text =
            |v: &[&str]| Value::Array(v.iter().map(|s| Value::String((*s).into())).collect());
        // ARRAY[0..1] OF STRING[9]: 11 bytes an element in an optimized block, 12 in a standard one (as a CPU 1516
        // sends them)
        let s9 = array_of(&tree, sdt::STRING, Some(9), 2);
        for h in [
            "1002 16 0903616263000000000000 09096465666768696a6b6c",
            "1002 18 090361626300000000000000 09096465666768696a6b6c00",
        ] {
            assert_eq!(
                read_value(&tree, &s9, &wire(h)).expect("strings"),
                (text(&["abc", "defghijkl"]), "STRING[2]".into())
            );
        }
        // 13 bytes an element fits neither: the generic form
        let h = format!("1002 1a {}", "00".repeat(26));
        assert_eq!(
            read_value(&tree, &s9, &wire(&h)).expect("generic").1,
            "USInt[]"
        );
        // the WSTRING[24] array itself: 26 units an element
        let names = tree.resolve("Line1.Names").expect("names");
        let mut h = String::from("1003 4e");
        for word in ["hi", "", "wide"] {
            let units: Vec<u16> = word.encode_utf16().collect();
            h.push_str(&format!("{:04x}{:04x}", 24, units.len()));
            for i in 0..24 {
                h.push_str(&format!("{:04x}", units.get(i).copied().unwrap_or(0)));
            }
        }
        assert_eq!(
            read_value(&tree, &names, &wire(&h)).expect("wstrings"),
            (text(&["hi", "", "wide"]), "WSTRING[3]".into())
        );
        // ARRAY[0..1] OF DATE_AND_TIME
        let dt = array_of(&tree, sdt::DATE_AND_TIME, None, 2);
        let (v, t) = read_value(
            &tree,
            &dt,
            &wire("1002 10 2611181634461234 9001010000000002"),
        )
        .expect("dates");
        assert_eq!(
            (v, t.as_str()),
            (
                text(&["2026-11-18T16:34:46.123", "1990-01-01T00:00:00.000"]),
                "DATE_AND_TIME[2]"
            )
        );
        // Line1.Stamps: ARRAY[0..2] OF DTL, one packed struct of 12-byte elements
        let stamp = "07ea0b120410222e05f5e100";
        let h = format!(
            "1017 02000043 000000000000000c 8802 0c 24 {}",
            stamp.repeat(3)
        );
        let (v, t) = read(&tree, "Line1.Stamps", &h);
        assert_eq!(t, "DTL[3]");
        assert_eq!(v, text(&["2026-11-18T16:34:46.100000000"; 3]));
    }

    #[test]
    fn invalid_dates_and_times_from_the_plc_are_errors() {
        let tree = sample_tree();
        let fails = |name: &str, a: &Address, h: &str, why: &str| {
            let e = read_value(&tree, a, &wire(h)).expect_err(name);
            assert_eq!(e.kind, ErrorKind::BadValue, "{name}");
            assert!(e.message.contains(why), "{name}: {}", e.message);
        };
        let stamp = tree.resolve("Line1.Stamp").expect("stamp");
        let dtl = |b: &str| format!("0017 02000043 10ff4ad6dfd5774c 02 0c {b}");
        fails(
            "DTL month 13",
            &stamp,
            &dtl("07ea0d120410222e05f5e100"),
            "invalid DTL from the PLC: month 13",
        );
        // in an array, and in a struct (DTL members of a UDT)
        let good = "07ea0b120410222e05f5e100";
        let h = format!(
            "1017 02000043 000000000000000c 8802 0c 24 {good}{good}07ea0b120418222e05f5e100"
        );
        fails(
            "Stamps",
            &tree.resolve("Line1.Stamps").expect("stamps"),
            &h,
            "hour 24",
        );
        let when = crate::s7plus::browse::tests::type_object(
            0x9100_0007,
            "",
            7,
            vec![
                crate::s7plus::browse::tests::element("N", 1, sdt::INT, 1, 0, &[0, 0]),
                crate::s7plus::browse::tests::element("When", 2, 67, 5, 0, &[0, 2, 2, DTL_RID]),
            ],
        );
        let mut tree2 = sample_tree();
        for t in crate::s7plus::browse::type_infos(&[when]) {
            tree2.types.insert(t.rid, t);
        }
        let bad = Invalid::default();
        let data = hex("0005 07ea0b1e0410222e05f5e100"); // November 30
        assert!(decode_packed(&tree2, 0x9100_0007, &data, false, 0, &bad).is_some());
        assert!(bad.take().is_none());
        let data = hex("0005 07ea0b1f0410222e05f5e100"); // November 31: noted, so the tag fails (read_value)
        decode_packed(&tree2, 0x9100_0007, &data, false, 0, &bad);
        assert!(
            bad.take()
                .expect("noted")
                .message
                .contains("day 31 of 2026-11")
        );
        // DT: all zero (uninitialised S7-300 memory) and not BCD
        let dt = array_of(&tree, sdt::DATE_AND_TIME, None, 1);
        fails(
            "DT zero",
            &dt,
            "1002 08 0000000000000000",
            "invalid DATE_AND_TIME from the PLC: month 0",
        );
        fails(
            "DT BCD",
            &dt,
            "1002 08 26111816344A1234",
            "byte 5 is 0x4A, not BCD",
        );
        // TIME_OF_DAY, LTIME_OF_DAY and LDT past their range
        for (code, s, why) in [
            (
                sdt::TIME_OF_DAY,
                Scalar::UDInt(u32::MAX),
                "4294967295 ms is past midnight",
            ),
            (
                sdt::LTOD,
                Scalar::ULInt(DAY_NS),
                "86400000000000 ns is past midnight",
            ),
            (
                sdt::LDT,
                Scalar::Timestamp(1 << 63),
                "after 2262-04-11T23:47:16.854775807",
            ),
        ] {
            let bad = Invalid::default();
            let v = WireValue::scalar(s);
            assert_eq!(decode_one(&tree, &member(code), &v, &bad), None);
            let e = bad.take().expect("noted");
            assert!(e.message.contains(why), "{code}: {}", e.message);
        }
        // a whole read is that tag's error
        let e = read_value(&tree, &stamp, &wire(&dtl("07ea0d120410222e05f5e100")))
            .expect_err("month 13");
        assert!(e.message.contains("month 13"), "{}", e.message);
    }

    #[test]
    fn date_and_time_fields_are_checked_and_valid_ones_unchanged() {
        // DTL: year, month, day, weekday, hour, minute, second, nanosecond
        let dtl = |y: u16, f: [u8; 6], ns: u32| {
            let mut b = y.to_be_bytes().to_vec();
            b.extend([f[0], f[1], 0, f[2], f[3], f[4]]);
            b.extend(ns.to_be_bytes());
            dtl_string(&b)
        };
        let ok = |r: Result<String, TagError>| r.expect("valid");
        let why = |r: Result<String, TagError>| r.expect_err("invalid").message;
        assert_eq!(
            ok(dtl(2026, [11, 18, 16, 34, 46, 0], 100_000_000)),
            "2026-11-18T16:34:46.100000000"
        );
        assert_eq!(
            ok(dtl(2262, [4, 11, 23, 47, 16, 0], 854_775_807)),
            "2262-04-11T23:47:16.854775807"
        );
        assert_eq!(
            ok(dtl(1970, [1, 1, 0, 0, 0, 0], 0)),
            "1970-01-01T00:00:00.000000000"
        );
        assert_eq!(
            ok(dtl(2024, [2, 29, 0, 0, 0, 0], 0)),
            "2024-02-29T00:00:00.000000000"
        );
        for (r, w) in [
            (
                dtl(2262, [4, 11, 23, 47, 16, 0], 854_775_808),
                "after 2262-04-11",
            ),
            (dtl(2262, [12, 1, 0, 0, 0, 0], 0), "after 2262-04-11"),
            (dtl(2263, [1, 1, 0, 0, 0, 0], 0), "year 2263"),
            (dtl(1969, [12, 31, 0, 0, 0, 0], 0), "year 1969"),
            (dtl(0, [0, 0, 0, 0, 0, 0], 0), "year 0"),
            (dtl(2026, [13, 7, 12, 34, 56, 0], 0), "month 13"),
            (dtl(2025, [2, 29, 0, 0, 0, 0], 0), "day 29 of 2025-02"),
            (dtl(2026, [1, 1, 24, 0, 0, 0], 0), "hour 24"),
            (dtl(2026, [1, 1, 0, 60, 0, 0], 0), "minute 60"),
            (dtl(2026, [1, 1, 0, 0, 61, 0], 0), "second 61"),
            (
                dtl(2026, [1, 1, 0, 0, 0, 0], 1_500_000_000),
                "nanosecond 1500000000",
            ),
            (dtl_string(&[0xFF; 12]), "year 65535"),
        ] {
            let message = why(r);
            assert!(message.contains(w), "{w}: {message}");
        }
        assert_eq!(
            ok(dt_string(&hex("2611181634461234"))),
            "2026-11-18T16:34:46.123"
        );
        assert_eq!(
            ok(dt_string(&hex("8912312359599997"))),
            "2089-12-31T23:59:59.999"
        );
        assert!(why(dt_string(&hex("9902300000000002"))).contains("day 30 of 1999-02"));
        assert!(why(dt_string(&[0x99; 8])).contains("month 99"));
        assert!(why(dt_string(&hex("2611182400000002"))).contains("hour 24"));
        assert_eq!(ok(tod_string(86_399_999)), "23:59:59.999");
        assert!(tod_string(86_400_000).is_err());
        assert_eq!(ok(ltod_string(DAY_NS - 1)), "23:59:59.999999999");
        assert_eq!(
            ok(ldt_string(i64::MAX as u64)),
            "2262-04-11T23:47:16.854775807"
        );
    }

    #[test]
    fn writes_out_of_the_type_range_are_bad_values() {
        let tree = sample_tree();
        let write = |name: &str, value: Value| {
            let a = tree.resolve(name).expect(name);
            encode(&tree, name, &a, &value)
        };
        let refused = |name: &str, value: Value, why: &str| {
            let e = write(name, value).expect_err(name);
            assert_eq!(e.kind, ErrorKind::BadValue, "{name}");
            assert!(e.message.contains(why), "{name}: {}", e.message);
        };
        // REAL: a finite value past the range is refused; NaN and infinity are written as asked
        refused(
            "Line1.Conveyor.Speed",
            Value::LReal(1e39),
            "out of the REAL range",
        );
        refused(
            "Line1.Conveyor.Speed",
            Value::LReal(-1e39),
            "out of the REAL range",
        );
        for v in [f64::from(f32::MAX), f64::NAN, f64::INFINITY, 1e-46] {
            write("Line1.Conveyor.Speed", Value::LReal(v)).expect("REAL");
        }
        // DTL and LDT end where signed 64-bit nanoseconds since 1970 do
        let last = "2262-04-11T23:47:16.854775807";
        let w = write("Line1.Stamp", Value::String(last.into())).expect("last DTL");
        let a = tree.resolve("Line1.Stamp").expect("stamp");
        assert_eq!(
            read_value(&tree, &a, &w).expect("reads back").0,
            Value::String(last.into())
        );
        refused(
            "Line1.Stamp",
            Value::String("2262-04-11T23:47:16.854775808".into()),
            "DTL holds 1970-01-01 to 2262-04-11T23:47:16.854775807",
        );
        refused(
            "Line1.Stamp",
            Value::String("2554-07-21T23:34:33".into()),
            "DTL holds",
        );
        let ldt = member(sdt::LDT);
        let w = encode_one(&tree, "X", &ldt, &Value::String(last.into())).expect("last LDT");
        assert_eq!(
            w.payload,
            Payload::Scalar(Scalar::Timestamp(i64::MAX as u64))
        );
        for late in ["2262-04-11T23:47:16.854775808", "2554-07-21T23:34:33"] {
            let e = encode_one(&tree, "X", &ldt, &Value::String(late.into())).expect_err(late);
            assert!(e.message.contains("LDT holds"), "{}", e.message);
        }
        // DATE: 16 bits of days since 1990, so 2169-06-06 is the last (an S7-1500 accepts it)
        let date = member(sdt::DATE);
        let w = encode_one(&tree, "X", &date, &Value::String("2169-06-06".into())).expect("last");
        assert_eq!(w.to_bytes(), hex("0003 ffff"));
        for day in ["2169-06-07", "1989-12-31"] {
            let e = encode_one(&tree, "X", &date, &Value::String(day.into())).expect_err(day);
            assert!(e.message.contains("2169-06-06"), "{}", e.message);
        }
    }

    #[test]
    fn a_struct_array_with_an_element_size_of_zero_is_not_decoded() {
        use crate::s7plus::browse::tests::{element, type_object};
        // ARRAY[0..3999999999] OF a UDT whose element size the wire gives as 0: no loop over the same bytes
        let udt = type_object(
            0x9100_0008,
            "",
            8,
            vec![element(
                "Parts",
                1,
                17,
                6,
                0,
                &[0, 0, 0, 0, 4_000_000_000, 0, 0, 0x9100_0001],
            )],
        );
        let mut tree = sample_tree();
        for t in crate::s7plus::browse::type_infos(&[udt]) {
            tree.types.insert(t.rid, t);
        }
        let data = hex("3fc00000 00000001");
        for classic in [false, true] {
            let v = decode_packed(&tree, 0x9100_0008, &data, classic, 0, &Invalid::default())
                .expect("udt");
            assert_eq!(v["Parts"], Value::Bytes(data.clone()));
        }
    }

    #[test]
    fn date_helpers() {
        assert_eq!(days_from_civil(1990, 1, 1), DATE_EPOCH_1990);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(weekday(days_from_civil(2026, 11, 18)), 4);
        assert_eq!(parse_date("2026-02-30"), None);
        assert_eq!(parse_time("24:00:00"), None);
        assert_eq!(parse_time("01:02:03.5"), Some(3_723_500_000_000));
        assert_eq!(s5time_ms(0x0250), 2500);
        assert_eq!(s5time_ms(0x1250), 25_000);
    }
}
