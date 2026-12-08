//! Tag names: the one parser of tag paths (`Program:Main.Line[1,2].Motor.3`, `Trend[3]{5}`) and qualified names
//! (`plc/tag`). The planner, the tag settings and the test driver all split paths here.

use std::fmt;

/// A qualified tag name: a PLC and one of its tags, `plc/tag` as text.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct QName {
    /// The PLC's name in the config.
    pub plc: String,
    /// The tag path on that PLC.
    pub tag: String,
}

impl QName {
    /// The tag of a PLC.
    pub fn new(plc: impl Into<String>, tag: impl Into<String>) -> Self {
        QName {
            plc: plc.into(),
            tag: tag.into(),
        }
    }

    /// `plc/tag` split at the first slash; None without one.
    pub fn parse(text: &str) -> Option<Self> {
        let (plc, tag) = QName::split(text)?;
        Some(QName::new(plc, tag))
    }

    /// (`plc`, `tag`) of `plc/tag`, split at the first slash; None without one.
    pub fn split(text: &str) -> Option<(&str, &str)> {
        text.split_once('/')
    }
}

impl fmt::Display for QName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.plc, self.tag)
    }
}

/// One step of a path as [`segments`] splits it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment<'a> {
    /// What lies between the previous step and this one: `.` before a member or bit, nothing before an index or
    /// the base name (anything else is odd syntax).
    pub sep: &'a str,
    /// A name (`Motor`, a bit `3`, or anything up to the next `.`, `[` or `]`) or an index with its brackets
    /// (`[1,2]`).
    pub text: &'a str,
}

impl Segment<'_> {
    /// The numbers of an index step (`[1,2]`), None for a name or an index that is not plain digits.
    pub fn index(&self) -> Option<Vec<usize>> {
        let inside = self.text.strip_prefix('[')?.strip_suffix(']')?;
        inside
            .split(',')
            .map(|i| {
                if i.is_empty() || !i.bytes().all(|b| b.is_ascii_digit()) {
                    None
                } else {
                    i.parse::<usize>().ok()
                }
            })
            .collect()
    }

    /// A Logix identifier: a letter or `_`, then letters, digits and `_`.
    pub fn is_name(&self) -> bool {
        let mut bytes = self.text.bytes();
        bytes
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
            && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
    }
}

/// (`Program:X.`, rest) of a program-scoped path; (`Program:X`, "") when no `.` follows the program name;
/// ("", path) otherwise.
pub fn program_split(tag: &str) -> (&str, &str) {
    if tag.len() >= 8 && tag.is_char_boundary(8) && tag[..8].eq_ignore_ascii_case("program:") {
        match tag.find('.') {
            None => (tag, ""),
            Some(dot) => (&tag[..=dot], &tag[dot + 1..]),
        }
    } else {
        ("", tag)
    }
}

/// The steps of a path without its program prefix, and what trails the last one: `[...]` indexes and the names
/// between `.`, `[` and `]` (Python's `\[[^\]]*\]|[^.\[\]]+`). Never fails: the strict readers check the
/// separators and names themselves.
pub fn segments(rest: &str) -> (Vec<Segment<'_>>, &str) {
    let bytes = rest.as_bytes();
    let mut out = Vec::new();
    let (mut i, mut sep) = (0, 0);
    while i < bytes.len() {
        match bytes[i] {
            b'[' => match rest[i..].find(']') {
                Some(close) => {
                    out.push(Segment {
                        sep: &rest[sep..i],
                        text: &rest[i..=i + close],
                    });
                    i += close + 1;
                    sep = i;
                }
                None => i += 1,
            },
            b'.' | b']' => i += 1,
            _ => {
                let end = rest[i..]
                    .find(['.', '[', ']'])
                    .map_or(rest.len(), |e| i + e);
                out.push(Segment {
                    sep: &rest[sep..i],
                    text: &rest[i..end],
                });
                i = end;
                sep = i;
            }
        }
    }
    (out, &rest[sep..])
}

/// The step texts of a path without its program prefix (see [`segments`]).
pub fn parts(rest: &str) -> Vec<&str> {
    segments(rest).0.into_iter().map(|s| s.text).collect()
}

/// `X.<n>` as (`X`, `n`): Logix member names never start with a digit.
pub fn split_bit(tag: &str) -> Option<(&str, &str)> {
    let (word, bit) = tag.rsplit_once('.')?;
    (!word.is_empty() && !bit.is_empty() && bit.bytes().all(|b| b.is_ascii_digit()))
        .then_some((word, bit))
}

/// `A[3]{5}` as (`A[3]`, 5): a read of 5 elements starting at `A[3]`.
pub fn split_count(name: &str) -> Option<(&str, usize)> {
    let digits = name.strip_suffix('}')?;
    let brace = digits.rfind('{')?;
    let (base, count) = (&digits[..brace], &digits[brace + 1..]);
    if base.is_empty() || count.is_empty() || !count.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((base, count.parse().ok()?))
}

/// Replaces each `[...]` of `path` with `f(inside)`, or keeps it when `f` gives None.
pub(crate) fn map_indexes(path: &str, f: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(open) = rest.find('[') {
        let Some(close) = rest[open..].find(']').map(|c| open + c) else {
            break;
        };
        out.push_str(&rest[..open]);
        match f(&rest[open + 1..close]) {
            Some(text) => out.push_str(&text),
            None => out.push_str(&rest[open..=close]),
        }
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    out
}

/// A TIA Portal name without its quotes (`"TestDB".Ints.Count` as `TestDB.Ints.Count`), as the S7comm-plus driver
/// reads it, so rules, writability and token patterns see one spelling. Unchanged when a quoted part holds `.`, `[`
/// or `]` (the quotes are then what keeps it one name) or a quote is unpaired.
pub fn unquote(path: &str) -> String {
    let parts: Vec<&str> = path.split('"').collect();
    let quoted_ok = parts
        .iter()
        .skip(1)
        .step_by(2)
        .all(|p| !p.contains(['.', '[', ']']));
    if parts.len().is_multiple_of(2) || !quoted_ok {
        return path.to_owned();
    }
    parts.concat()
}

/// `[02]` and `[ 2]` address element 2 in ciplink and the mock, so settings must see `[2]`.
pub fn canonical(path: &str) -> String {
    map_indexes(path, |inside| {
        let numbers: Option<Vec<String>> = inside
            .split(',')
            .map(|i| i.trim().parse::<i64>().ok().map(|n| n.to_string()))
            .collect();
        numbers.map(|n| format!("[{}]", n.join(",")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qualified_names() {
        let q = QName::parse("PLC1/Program:Main.Tag[1]").expect("qualified");
        assert_eq!(
            (q.plc.as_str(), q.tag.as_str()),
            ("PLC1", "Program:Main.Tag[1]")
        );
        assert_eq!(q.to_string(), "PLC1/Program:Main.Tag[1]");
        assert_eq!(QName::parse("A/B/C"), Some(QName::new("A", "B/C")));
        assert_eq!(QName::parse("Tag"), None);
    }

    #[test]
    fn segments_keep_their_separators() {
        let (s, trailing) = segments("Arr[3].Motor..Speed]");
        let got: Vec<(&str, &str)> = s.iter().map(|s| (s.sep, s.text)).collect();
        assert_eq!(
            got,
            [("", "Arr"), ("", "[3]"), (".", "Motor"), ("..", "Speed")]
        );
        assert_eq!(trailing, "]");
        assert_eq!(parts("A[1].B.3"), ["A", "[1]", "B", "3"]);
        assert_eq!(parts("X{3}.Y[1"), ["X{3}", "Y", "1"]);
        assert_eq!(s[1].index(), Some(vec![3]));
        assert_eq!(segments("[1, 2]").0[0].index(), None);
        assert!(s[2].is_name() && !Segment { sep: "", text: "3" }.is_name());
    }

    #[test]
    fn programs_bits_counts_and_indexes() {
        assert_eq!(
            program_split("Program:Main.Tag.X"),
            ("Program:Main.", "Tag.X")
        );
        assert_eq!(program_split("Program:Main"), ("Program:Main", ""));
        assert_eq!(program_split("Tag"), ("", "Tag"));
        assert_eq!(split_bit("X.3"), Some(("X", "3")));
        assert_eq!(split_bit("X.Y"), None);
        assert_eq!(split_bit(".3"), None);
        assert_eq!(split_count("Trend[3]{5}"), Some(("Trend[3]", 5)));
        assert_eq!(split_count("{5}"), None);
        assert_eq!(split_count("X{}"), None);
        assert_eq!(canonical("A[02].B[ 3, 4]"), "A[2].B[3,4]");
        assert_eq!(canonical("A[x]"), "A[x]");
    }

    #[test]
    fn tia_quotes() {
        assert_eq!(unquote("\"TestDB\".Ints.Count"), "TestDB.Ints.Count");
        assert_eq!(unquote("\"DB\".\"Ints\"[2]"), "DB.Ints[2]");
        assert_eq!(unquote("Plain.Name"), "Plain.Name");
        assert_eq!(unquote("\"My.DB\".X"), "\"My.DB\".X");
        assert_eq!(unquote("\"Open.X"), "\"Open.X");
    }
}
