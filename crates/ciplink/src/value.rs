use indexmap::IndexMap;
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt::{self as stdfmt, Write};

/// A tag or message value.
///
/// Reads return the variant of the tag's type (`DInt` for a DINT, `Array` for arrays and BOOL words, `Struct`
/// for UDTs). Writes accept any variant of the right class: any integer variant for an integer type (range
/// checked), integers or floats for REAL/LREAL, `Bool` (or the integers 0 and 1) for BOOL.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// BOOL
    Bool(bool),
    /// SINT
    SInt(i8),
    /// INT
    Int(i16),
    /// DINT
    DInt(i32),
    /// LINT
    LInt(i64),
    /// USINT
    USInt(u8),
    /// UINT
    UInt(u16),
    /// UDINT
    UDInt(u32),
    /// ULINT
    ULInt(u64),
    /// REAL
    Real(f32),
    /// LREAL
    LReal(f64),
    /// Any string type.
    String(String),
    /// Raw bytes.
    Bytes(Vec<u8>),
    /// Array elements, BOOL words as one `Bool` per bit.
    Array(Vec<Value>),
    /// Structure members in template order.
    Struct(IndexMap<String, Value>),
}

impl Value {
    /// The value of an integer variant, None for anything else (including `Bool`).
    pub fn as_i128(&self) -> Option<i128> {
        Some(match *self {
            Value::SInt(v) => v.into(),
            Value::Int(v) => v.into(),
            Value::DInt(v) => v.into(),
            Value::LInt(v) => v.into(),
            Value::USInt(v) => v.into(),
            Value::UInt(v) => v.into(),
            Value::UDInt(v) => v.into(),
            Value::ULInt(v) => v.into(),
            _ => return None,
        })
    }

    /// The value of a number variant as f64 (integers convert), None for anything else (including `Bool`).
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Value::Real(v) => Some(v.into()),
            Value::LReal(v) => Some(v),
            _ => self.as_i128().map(|v| v as f64),
        }
    }

    /// A BOOL value: `Bool` or the integers 0 and 1, like the Python driver accepts.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => match self.as_i128() {
                Some(0) => Some(false),
                Some(1) => Some(true),
                _ => None,
            },
        }
    }

    /// The value as Python would print it with `repr()`, used in error messages.
    pub fn py_repr(&self) -> String {
        let mut out = String::new();
        self.write_repr(&mut out);
        out
    }

    fn write_repr(&self, out: &mut String) {
        match self {
            Value::Bool(true) => out.push_str("True"),
            Value::Bool(false) => out.push_str("False"),
            Value::Real(v) => out.push_str(&py_float_repr(f64::from(*v))),
            Value::LReal(v) => out.push_str(&py_float_repr(*v)),
            Value::String(s) => out.push_str(&py_str_repr(s)),
            Value::Bytes(b) => out.push_str(&py_bytes_repr(b)),
            Value::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    item.write_repr(out);
                }
                out.push(']');
            }
            Value::Struct(map) => {
                out.push('{');
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&py_str_repr(k));
                    out.push_str(": ");
                    v.write_repr(out);
                }
                out.push('}');
            }
            other => {
                let _ = write!(out, "{}", other.as_i128().unwrap_or_default());
            }
        }
    }
}

/// JSON (see `docs/dev/json-shapes.md`): BOOL is `true`/`false`; integers are numbers (full 64-bit range); REAL
/// and LREAL are numbers, non-finite ones `{"$float": "NaN" | "Infinity" | "-Infinity"}`; strings are strings; raw
/// bytes are `{"$bytes": "<lowercase hex>"}`; arrays are arrays; structures are objects in member order.
impl Serialize for Value {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Value::Bool(b) => s.serialize_bool(*b),
            Value::SInt(v) => s.serialize_i8(*v),
            Value::Int(v) => s.serialize_i16(*v),
            Value::DInt(v) => s.serialize_i32(*v),
            Value::LInt(v) => s.serialize_i64(*v),
            Value::USInt(v) => s.serialize_u8(*v),
            Value::UInt(v) => s.serialize_u16(*v),
            Value::UDInt(v) => s.serialize_u32(*v),
            Value::ULInt(v) => s.serialize_u64(*v),
            Value::Real(v) if v.is_finite() => s.serialize_f32(*v),
            Value::LReal(v) if v.is_finite() => s.serialize_f64(*v),
            Value::Real(v) => non_finite(f64::from(*v), s),
            Value::LReal(v) => non_finite(*v, s),
            Value::String(text) => s.serialize_str(text),
            Value::Bytes(b) => crate::json::bytes(b, s),
            Value::Array(items) => s.collect_seq(items),
            Value::Struct(members) => s.collect_map(members),
        }
    }
}

fn non_finite<S: Serializer>(x: f64, s: S) -> Result<S::Ok, S::Error> {
    let name = if x.is_nan() {
        "NaN"
    } else if x > 0.0 {
        "Infinity"
    } else {
        "-Infinity"
    };
    let mut map = s.serialize_map(Some(1))?;
    map.serialize_entry("$float", name)?;
    map.end()
}

/// Parses the JSON [`Value`] writes take: integers are `LInt` (`ULInt` above `i64::MAX`), other numbers `LReal`,
/// objects `Struct` (except the `$bytes` and `$float` forms); `null` is an error. The driver range checks the
/// value against the tag's type.
impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(ValueVisitor)
    }
}

struct ValueVisitor;

impl<'de> Visitor<'de> for ValueVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut stdfmt::Formatter<'_>) -> stdfmt::Result {
        f.write_str("a value")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(Value::LInt(v))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(i64::try_from(v).map_or(Value::ULInt(v), Value::LInt))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(Value::LReal(v))
    }

    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Err(E::custom("null is not a value"))
    }

    fn visit_none<E: de::Error>(self) -> Result<Value, E> {
        Err(E::custom("null is not a value"))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(4096));
        while let Some(item) = seq.next_element()? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut members: IndexMap<String, Value> = IndexMap::new();
        while let Some((k, v)) = map.next_entry()? {
            members.insert(k, v);
        }
        if members.len() == 1 {
            match members.first() {
                Some((k, Value::String(hex))) if k == "$bytes" => {
                    return crate::json::parse_hex(hex)
                        .map(Value::Bytes)
                        .ok_or_else(|| de::Error::custom(format!("bad $bytes hex {hex:?}")));
                }
                Some((k, Value::String(name))) if k == "$float" => {
                    return Ok(Value::LReal(match name.as_str() {
                        "NaN" => f64::NAN,
                        "Infinity" => f64::INFINITY,
                        "-Infinity" => f64::NEG_INFINITY,
                        _ => return Err(de::Error::custom(format!("bad $float {name:?}"))),
                    }));
                }
                _ => {}
            }
        }
        Ok(Value::Struct(members))
    }
}

/// Python's `repr()` of a float.
pub(crate) fn py_float_repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if x == 0.0 {
        return if x.is_sign_negative() {
            "-0.0".into()
        } else {
            "0.0".into()
        };
    }
    // shortest round-trip digits and decimal exponent, then Python's 'r' formatting rules
    let sci = format!("{:e}", x.abs());
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let sign = if x < 0.0 { "-" } else { "" };
    if !(-4..16).contains(&exp) {
        let (first, rest) = digits.split_at(1);
        let rest = if rest.is_empty() {
            String::new()
        } else {
            format!(".{rest}")
        };
        let esign = if exp < 0 { '-' } else { '+' };
        return format!("{sign}{first}{rest}e{esign}{:02}", exp.abs());
    }
    let point = exp + 1; // digits before the decimal point
    let body = if point <= 0 {
        format!("0.{}{}", "0".repeat((-point) as usize), digits)
    } else if point as usize >= digits.len() {
        format!("{}{}.0", digits, "0".repeat(point as usize - digits.len()))
    } else {
        let (a, b) = digits.split_at(point as usize);
        format!("{a}.{b}")
    };
    format!("{sign}{body}")
}

/// Python's `repr()` of a str.
pub(crate) fn py_str_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Python's `repr()` of bytes.
pub(crate) fn py_bytes_repr(b: &[u8]) -> String {
    let quote = if b.contains(&b'\'') && !b.contains(&b'"') {
        b'"'
    } else {
        b'\''
    };
    let mut out = String::with_capacity(b.len() + 3);
    out.push('b');
    out.push(quote as char);
    for &c in b {
        match c {
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c as char);
            }
            0x20..=0x7e => out.push(c as char),
            c => {
                let _ = write!(out, "\\x{c:02x}");
            }
        }
    }
    out.push(quote as char);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_repr_matches_python() {
        let cases = [
            (1.5, "1.5"),
            (1e39, "1e+39"),
            (-1e39, "-1e+39"),
            (1.0, "1.0"),
            (0.5, "0.5"),
            (1e16, "1e+16"),
            (1e15, "1000000000000000.0"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (123456789.0, "123456789.0"),
            (3.4028234663852886e38, "3.4028234663852886e+38"),
            (0.1, "0.1"),
            (1.401298464324817e-45, "1.401298464324817e-45"),
        ];
        for (x, want) in cases {
            assert_eq!(py_float_repr(x), want);
        }
    }

    #[test]
    fn str_and_bytes_repr_match_python() {
        assert_eq!(py_str_repr("it's"), "\"it's\"");
        assert_eq!(py_str_repr("a\nb"), "'a\\nb'");
        assert_eq!(py_bytes_repr(b"\x00ab'"), "b\"\\x00ab'\"");
        assert_eq!(py_bytes_repr(b"\xff"), "b'\\xff'");
    }

    #[test]
    fn json_round_trip() {
        let v = Value::Struct(IndexMap::from([
            ("a".to_owned(), Value::DInt(-1)),
            ("b".to_owned(), Value::Real(1.5)),
            ("c".to_owned(), Value::LReal(f64::NAN)),
            ("d".to_owned(), Value::Bytes(vec![0, 0xab])),
            (
                "e".to_owned(),
                Value::Array(vec![Value::Bool(true), Value::ULInt(u64::MAX)]),
            ),
            ("f".to_owned(), Value::String("x".into())),
        ]));
        let text = serde_json::to_string(&v).unwrap_or_default();
        assert_eq!(
            text,
            r#"{"a":-1,"b":1.5,"c":{"$float":"NaN"},"d":{"$bytes":"00ab"},"e":[true,18446744073709551615],"f":"x"}"#
        );
        let back: Value = serde_json::from_str(&text).unwrap_or(Value::Bool(false));
        let Value::Struct(m) = back else {
            panic!("{back:?}")
        };
        assert_eq!(m["a"], Value::LInt(-1));
        assert_eq!(m["b"], Value::LReal(1.5));
        assert!(matches!(m["c"], Value::LReal(x) if x.is_nan()));
        assert_eq!(m["d"], Value::Bytes(vec![0, 0xab]));
        assert_eq!(
            m["e"],
            Value::Array(vec![Value::Bool(true), Value::ULInt(u64::MAX)])
        );
        assert!(serde_json::from_str::<Value>("null").is_err());
        assert!(serde_json::from_str::<Value>(r#"{"$bytes":"abc"}"#).is_err());
    }

    #[test]
    fn bool_class_accepts_only_bool_or_zero_and_one() {
        assert_eq!(Value::LInt(1).as_bool(), Some(true));
        assert_eq!(Value::LInt(2).as_bool(), None);
        assert_eq!(Value::Real(1.0).as_bool(), None);
        assert_eq!(Value::Bool(true).as_i128(), None);
    }
}
