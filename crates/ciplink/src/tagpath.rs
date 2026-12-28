//! The one parser of tag paths (`Program:Main.Line[1,2].Motor.3`, `Trend[3]{5}`), shared by the read planner and
//! ciplink-server.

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
