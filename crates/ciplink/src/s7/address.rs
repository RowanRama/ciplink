//! Classic S7 addresses: `DB1.DBX0.0`, `DB1.DBW2:INT`, `MW10`, `I0.1`, `Q1.0`, `DB2.DBB0:STRING[20]`,
//! `DB1.DBD4:REAL{10}`, `T5`, `C3`.

use std::fmt;

use crate::{ErrorKind, TagError};

/// Largest byte address: the S7ANY address field is 24 bits of `byte * 8 + bit`.
pub const MAX_BYTE: u32 = 0x1F_FFFF;

/// A memory area.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Area {
    /// Process image inputs, `I` (German `E`).
    Input,
    /// Process image outputs, `Q` (German `A`).
    Output,
    /// Bit memory (merker / flags), `M`.
    Marker,
    /// A data block, `DBn`.
    DataBlock(u16),
    /// S7 timers, `Tn`.
    Timer,
    /// S7 counters, `Cn` (German `Zn`).
    Counter,
}

impl Area {
    /// The area code of an S7ANY item.
    pub fn code(self) -> u8 {
        match self {
            Area::Input => 0x81,
            Area::Output => 0x82,
            Area::Marker => 0x83,
            Area::DataBlock(_) => 0x84,
            Area::Counter => 0x1C,
            Area::Timer => 0x1D,
        }
    }

    /// The DB number of an S7ANY item (0 outside data blocks).
    pub fn db(self) -> u16 {
        match self {
            Area::DataBlock(n) => n,
            _ => 0,
        }
    }
}

/// A data type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum S7Type {
    /// One bit.
    Bool,
    /// 8 bits, read as an unsigned integer.
    Byte,
    /// 16 bits, read as an unsigned integer.
    Word,
    /// 32 bits, read as an unsigned integer.
    DWord,
    /// 64 bits, read as an unsigned integer (S7-1500).
    LWord,
    /// 8-bit signed.
    SInt,
    /// 8-bit unsigned.
    USInt,
    /// 16-bit signed.
    Int,
    /// 16-bit unsigned.
    UInt,
    /// 32-bit signed.
    DInt,
    /// 32-bit unsigned.
    UDInt,
    /// 64-bit signed (S7-1500).
    LInt,
    /// 64-bit unsigned (S7-1500).
    ULInt,
    /// 32-bit float.
    Real,
    /// 64-bit float.
    LReal,
    /// One single-byte character.
    Char,
    /// One UTF-16 character.
    WChar,
    /// S7 STRING of this many characters at most (1 to 254): max length, length, characters.
    String(u8),
    /// S7 WSTRING of this many characters at most (1 to 16382): max length, length, UTF-16 units.
    WString(u16),
    /// Days since 1990-01-01, 16 bits.
    Date,
    /// Signed milliseconds, 32 bits.
    Time,
    /// Milliseconds since midnight, 32 bits.
    TimeOfDay,
    /// BCD time value with a time base, 16 bits.
    S5Time,
    /// DATE_AND_TIME: 8 BCD bytes, 1990 to 2089.
    DateAndTime,
    /// DTL: 12 bytes (S7-1200 / S7-1500).
    Dtl,
    /// An S7 timer (area T): its S5TIME value.
    Timer,
    /// An S7 counter (area C): its BCD value.
    Counter,
}

impl S7Type {
    /// Bytes of one value (a BOOL takes one byte on the wire).
    pub fn size(self) -> usize {
        match self {
            S7Type::Bool | S7Type::Byte | S7Type::SInt | S7Type::USInt | S7Type::Char => 1,
            S7Type::Word
            | S7Type::Int
            | S7Type::UInt
            | S7Type::WChar
            | S7Type::Date
            | S7Type::S5Time
            | S7Type::Timer
            | S7Type::Counter => 2,
            S7Type::DWord
            | S7Type::DInt
            | S7Type::UDInt
            | S7Type::Real
            | S7Type::Time
            | S7Type::TimeOfDay => 4,
            S7Type::LWord | S7Type::LInt | S7Type::ULInt | S7Type::LReal | S7Type::DateAndTime => 8,
            S7Type::Dtl => 12,
            S7Type::String(n) => usize::from(n) + 2,
            S7Type::WString(n) => usize::from(n) * 2 + 4,
        }
    }

    /// The S7 name, e.g. `"WORD"`, `"STRING[20]"`.
    pub fn name(self) -> String {
        let s = match self {
            S7Type::Bool => "BOOL",
            S7Type::Byte => "BYTE",
            S7Type::Word => "WORD",
            S7Type::DWord => "DWORD",
            S7Type::LWord => "LWORD",
            S7Type::SInt => "SINT",
            S7Type::USInt => "USINT",
            S7Type::Int => "INT",
            S7Type::UInt => "UINT",
            S7Type::DInt => "DINT",
            S7Type::UDInt => "UDINT",
            S7Type::LInt => "LINT",
            S7Type::ULInt => "ULINT",
            S7Type::Real => "REAL",
            S7Type::LReal => "LREAL",
            S7Type::Char => "CHAR",
            S7Type::WChar => "WCHAR",
            S7Type::String(n) => return format!("STRING[{n}]"),
            S7Type::WString(n) => return format!("WSTRING[{n}]"),
            S7Type::Date => "DATE",
            S7Type::Time => "TIME",
            S7Type::TimeOfDay => "TIME_OF_DAY",
            S7Type::S5Time => "S5TIME",
            S7Type::DateAndTime => "DATE_AND_TIME",
            S7Type::Dtl => "DTL",
            S7Type::Timer => "TIMER",
            S7Type::Counter => "COUNTER",
        };
        s.to_owned()
    }

    /// A type name (any case; `TOD`, `DT` and `STRING` / `WSTRING` without a length, 254, accepted). The area
    /// types TIMER and COUNTER are not names a suffix can give.
    fn parse(s: &str) -> Option<S7Type> {
        let length = |rest: &str, max: u16| -> Option<u16> {
            if rest.is_empty() {
                return Some(254);
            }
            let n: u16 = rest.strip_prefix('[')?.strip_suffix(']')?.parse().ok()?;
            (1..=max).contains(&n).then_some(n)
        };
        if let Some(rest) = s.strip_prefix("WSTRING") {
            return length(rest, 16382).map(S7Type::WString);
        }
        if let Some(rest) = s.strip_prefix("STRING") {
            return length(rest, 254).and_then(|n| u8::try_from(n).ok().map(S7Type::String));
        }
        Some(match s {
            "BOOL" => S7Type::Bool,
            "BYTE" => S7Type::Byte,
            "WORD" => S7Type::Word,
            "DWORD" => S7Type::DWord,
            "LWORD" => S7Type::LWord,
            "SINT" => S7Type::SInt,
            "USINT" => S7Type::USInt,
            "INT" => S7Type::Int,
            "UINT" => S7Type::UInt,
            "DINT" => S7Type::DInt,
            "UDINT" => S7Type::UDInt,
            "LINT" => S7Type::LInt,
            "ULINT" => S7Type::ULInt,
            "REAL" => S7Type::Real,
            "LREAL" => S7Type::LReal,
            "CHAR" => S7Type::Char,
            "WCHAR" => S7Type::WChar,
            "DATE" => S7Type::Date,
            "TIME" => S7Type::Time,
            "TOD" | "TIME_OF_DAY" => S7Type::TimeOfDay,
            "S5TIME" => S7Type::S5Time,
            "DT" | "DATE_AND_TIME" => S7Type::DateAndTime,
            "DTL" => S7Type::Dtl,
            _ => return None,
        })
    }
}

/// A parsed address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Address {
    /// The memory area.
    pub area: Area,
    /// The start byte, or the timer / counter number.
    pub start: u32,
    /// The bit of a BOOL (0 to 7).
    pub bit: Option<u8>,
    /// The type of each value.
    pub data_type: S7Type,
    /// The number of values: more than 1 reads an array (BOOLs: consecutive bits).
    pub count: u16,
}

impl Address {
    /// Parses an address: see the module documentation. Case does not matter and a leading `%` is ignored.
    pub fn parse(text: &str) -> Result<Address, TagError> {
        parse(text).ok_or_else(|| {
            TagError::new(
                format!(
                    "'{text}' is not an S7 address (e.g. DB1.DBX0.0, DB1.DBW2:INT, MW10, I0.1, DB1.DBD4:REAL{{10}}, T5)"
                ),
                ErrorKind::BadRequest,
            )
        })
    }

    /// Bytes on the wire of all values (BOOL arrays: the bytes the bits span).
    pub fn byte_len(&self) -> usize {
        match (self.data_type, self.bit) {
            (S7Type::Bool, Some(bit)) => (usize::from(bit) + usize::from(self.count)).div_ceil(8),
            (t, _) => t.size() * usize::from(self.count),
        }
    }

    /// The data type name of a result: the type, with `[count]` for an array.
    pub fn type_name(&self) -> String {
        match self.count {
            1 => self.data_type.name(),
            n => format!("{}[{n}]", self.data_type.name()),
        }
    }
}

fn number<T: std::str::FromStr>(s: &str) -> Option<T> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// `byte.bit`.
fn bit_address(s: &str) -> Option<(u32, u8)> {
    let (byte, bit) = s.split_once('.')?;
    let bit: u8 = number(bit)?;
    (bit < 8).then_some(())?;
    Some((number(byte)?, bit))
}

/// The location after the area letters: `X byte.bit`, `byte.bit`, or `B|W|D byte`.
fn location(s: &str, bare_bit: bool) -> Option<(u32, Option<u8>, S7Type)> {
    let mut chars = s.chars();
    let width = chars.next()?;
    let rest = chars.as_str();
    let (start, bit, data_type) = match width {
        'X' => {
            let (byte, bit) = bit_address(rest)?;
            (byte, Some(bit), S7Type::Bool)
        }
        'B' => (number(rest)?, None, S7Type::Byte),
        'W' => (number(rest)?, None, S7Type::Word),
        'D' => (number(rest)?, None, S7Type::DWord),
        c if c.is_ascii_digit() && bare_bit => {
            let (byte, bit) = bit_address(s)?;
            (byte, Some(bit), S7Type::Bool)
        }
        _ => return None,
    };
    (start <= MAX_BYTE).then_some((start, bit, data_type))
}

fn parse(text: &str) -> Option<Address> {
    let s = text.trim().to_ascii_uppercase();
    let s = s.strip_prefix('%').unwrap_or(&s);
    let (s, count) = match s.strip_suffix('}') {
        Some(head) => {
            let (head, count) = head.rsplit_once('{')?;
            let count: u16 = number(count)?;
            (head, (count > 0).then_some(count)?)
        }
        None => (s, 1),
    };
    let (location_text, suffix) = match s.split_once(':') {
        Some((l, t)) => (l, Some(S7Type::parse(t)?)),
        None => (s, None),
    };
    let (area, start, bit, default) = if let Some(rest) = location_text.strip_prefix("DB") {
        let (db, rest) = rest.split_once(".DB")?;
        let db: u16 = number(db)?;
        let (start, bit, t) = location(rest, false)?;
        (Area::DataBlock((db > 0).then_some(db)?), start, bit, t)
    } else {
        let mut chars = location_text.chars();
        let letter = chars.next()?;
        let rest = chars.as_str();
        match letter {
            'T' | 'C' | 'Z' => {
                let (area, t) = if letter == 'T' {
                    (Area::Timer, S7Type::Timer)
                } else {
                    (Area::Counter, S7Type::Counter)
                };
                let n: u32 = number(rest)?;
                if suffix.is_some() || n > 0xFFFF {
                    return None;
                }
                (area, n, None, t)
            }
            'I' | 'E' | 'Q' | 'A' | 'M' => {
                let area = match letter {
                    'I' | 'E' => Area::Input,
                    'Q' | 'A' => Area::Output,
                    _ => Area::Marker,
                };
                let (start, bit, t) = location(rest, true)?;
                (area, start, bit, t)
            }
            _ => return None,
        }
    };
    let data_type = suffix.unwrap_or(default);
    // a BOOL needs a bit address and a bit address holds only BOOLs
    if (data_type == S7Type::Bool) != bit.is_some() {
        return None;
    }
    let address = Address {
        area,
        start,
        bit,
        data_type,
        count,
    };
    // the last value must fit the address field too, or a later item would wrap to a low address
    let end = match area {
        Area::Timer | Area::Counter => u64::from(start) + u64::from(count),
        _ => u64::from(start) + address.byte_len() as u64,
    };
    let limit = match area {
        Area::Timer | Area::Counter => 0x1_0000,
        _ => u64::from(MAX_BYTE) + 1,
    };
    (end <= limit).then_some(address)
}

impl fmt::Display for Address {
    /// The canonical form: `DB1.DBX0.0`, `DB1.DBW2:INT`, `MW10`, `I0.1`, `MB0:STRING[8]{2}`, `T5`, `C3`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (prefix, default) = match self.area {
            Area::Timer => return write_count(f, &format!("T{}", self.start), self.count),
            Area::Counter => return write_count(f, &format!("C{}", self.start), self.count),
            Area::DataBlock(n) => (format!("DB{n}.DB"), true),
            Area::Input => ("I".to_owned(), false),
            Area::Output => ("Q".to_owned(), false),
            Area::Marker => ("M".to_owned(), false),
        };
        let mut s = prefix;
        let width = match self.data_type.size() {
            2 => (S7Type::Word, 'W'),
            4 => (S7Type::DWord, 'D'),
            _ => (S7Type::Byte, 'B'),
        };
        match self.bit {
            Some(bit) if default => s.push_str(&format!("X{}.{bit}", self.start)),
            Some(bit) => s.push_str(&format!("{}.{bit}", self.start)),
            None => {
                s.push(width.1);
                s.push_str(&self.start.to_string());
                if self.data_type != width.0 {
                    s.push(':');
                    s.push_str(&self.data_type.name());
                }
            }
        }
        write_count(f, &s, self.count)
    }
}

fn write_count(f: &mut fmt::Formatter<'_>, s: &str, count: u16) -> fmt::Result {
    match count {
        1 => f.write_str(s),
        n => write!(f, "{s}{{{n}}}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> Address {
        Address::parse(s).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    #[test]
    fn the_common_forms() {
        let x = a("DB1.DBX0.0");
        assert_eq!(
            (x.area, x.start, x.bit, x.data_type),
            (Area::DataBlock(1), 0, Some(0), S7Type::Bool)
        );
        assert_eq!(a("db1.dbw2").data_type, S7Type::Word);
        assert_eq!(a("DB1.DBW2:INT").data_type, S7Type::Int);
        assert_eq!(a("DB10.DBD4:real").data_type, S7Type::Real);
        let mw = a("MW10");
        assert_eq!(
            (mw.area, mw.start, mw.data_type),
            (Area::Marker, 10, S7Type::Word)
        );
        assert_eq!(a("%I0.1").bit, Some(1));
        assert_eq!(a("E0.1"), a("I0.1"));
        assert_eq!(a("A1.0"), a("Q1.0"));
        assert_eq!(a("MX3.7"), a("M3.7"));
        assert_eq!(a("Z3"), a("C3"));
        assert_eq!(a("T5").data_type, S7Type::Timer);
        assert_eq!(a("DB2.DBB0:STRING[20]").data_type, S7Type::String(20));
        assert_eq!(a("DB2.DBB0:STRING").data_type, S7Type::String(254));
        assert_eq!(a("DB2.DBB0:WSTRING[5]").byte_len(), 14);
        assert_eq!(a("DB1.DBD4:REAL{10}").count, 10);
        assert_eq!(a("DB1.DBD4:REAL{10}").type_name(), "REAL[10]");
        assert_eq!(a("DB1.DBX0.6{4}").byte_len(), 2);
        assert_eq!(a("MB0:TOD").data_type, S7Type::TimeOfDay);
        assert_eq!(a("MB0:DT").data_type.size(), 8);
        assert_eq!(a("MW2097150").start, 2_097_150);
        assert_eq!(a("T65535").start, 65535);
    }

    #[test]
    fn malformed_addresses_are_bad_requests() {
        for s in [
            "",
            "DB0.DBX0.0",
            "DB1.DBX0.8",
            "DB1.DBX0",
            "DB1.DBW2:BOOL",
            "MW",
            "M0",
            "DB1.DBW2:FOO",
            "DB1.DBW2{0}",
            "T5:INT",
            "X0.0",
            "DB1.DBB0:STRING[255]",
            "DB1.DBQ0",
            "MW2097152",
            "DB1.DBW-2",
            "DB1.DBX0.0:INT",
            "DB1.DBW2:INT{",
            "IW1.2",
            "MB2097100:STRING[254]",
            "MW2097150:INT{2}",
            "DB1.DBB0:WSTRING[16382]{100}",
            "T65535{2}",
        ] {
            let e = Address::parse(s).expect_err(s);
            assert_eq!(e.kind, ErrorKind::BadRequest, "{s}");
        }
    }

    #[test]
    fn display_is_canonical() {
        for (input, canonical) in [
            ("db1.dbx0.0", "DB1.DBX0.0"),
            ("DB1.DBW2:INT", "DB1.DBW2:INT"),
            ("DB1.DBB2:INT", "DB1.DBW2:INT"),
            ("%MW10", "MW10"),
            ("E0.1", "I0.1"),
            ("AB4", "QB4"),
            ("Z3", "C3"),
            ("DB1.DBD4:REAL{10}", "DB1.DBD4:REAL{10}"),
            ("MB0:STRING[8]{2}", "MB0:STRING[8]{2}"),
            ("T2{3}", "T2{3}"),
        ] {
            assert_eq!(a(input).to_string(), canonical);
        }
    }
}
