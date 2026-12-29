//! Planned reads: [`LogixDriver::read_planned`] reads a structure instead of several of its members when that is
//! cheaper (see [`planner`](crate::planner)) and slices the members out of it.
//!
//! The plan is made from the definitions the session published and run through the driver's normal read, so
//! reconnects, retries and the tag table version checks are those of any read.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, PoisonError};

use super::driver::{LogixDriver, LogixFacts};
use super::types::{TagInfo, TypeRef, get_tag_info};
use crate::Driver as _;
use crate::cip::TagResult;
use crate::planner::{self, Key, Read, Shape, Shapes, VERSION_REPLY};
use crate::tagpath;
use crate::types::Elementary;
use crate::{ErrorKind, Result, TagError, Value};

/// Plans kept, one per list of tags and `together` structures; all are dropped when there are more.
const MAX_PLANS: usize = 100;

/// The tags read and, sorted, those of them that must come in one reply.
type PlanKey = (Vec<String>, Vec<String>);

/// The plans made so far, for the definitions and connection size they were made with.
#[derive(Default)]
pub(crate) struct Plans {
    definitions: u64,
    connection_size: u16,
    /// Lowercase names of structures the controller refused to read whole.
    refused: HashSet<String>,
    plans: HashMap<PlanKey, Arc<Vec<Read>>>,
}

impl Shapes for LogixFacts {
    fn shape(&self, name: &str) -> Option<Shape> {
        let info = get_tag_info(&self.tags, name).ok()?;
        let (instance_id, dims) = match info {
            TagInfo::Tag(t) => (Some(t.instance_id), usize::from(t.dim)),
            TagInfo::Member(_) => (None, usize::from(is_member_array(info))),
        };
        Some(match info.data_type() {
            TypeRef::Atomic(e) => Shape {
                instance_id,
                dims,
                bytes: e.map_or(4, |e| e.size() as u64),
                structure: false,
                whole: false,
                bools: info.is_bool_array() || matches!(e, Some(Elementary::Bool)),
                run: e.is_some_and(|e| {
                    !matches!(
                        e,
                        Elementary::Bool
                            | Elementary::Byte
                            | Elementary::Word
                            | Elementary::DWord
                            | Elementary::LWord
                    )
                }),
            },
            TypeRef::Struct(dt) => Shape {
                instance_id,
                dims,
                bytes: u64::from(dt.template.structure_size),
                structure: true,
                whole: dt.string.is_none() && self.reads_whole(info.data_type()),
                bools: false,
                run: false,
            },
        })
    }
}

impl LogixFacts {
    /// False if the type is, or holds, an AOI whose probe found that it cannot be read whole.
    fn reads_whole(&self, data_type: &TypeRef) -> bool {
        let TypeRef::Struct(dt) = data_type else {
            return true;
        };
        self.probes.get(dt).is_none_or(|p| p.whole_read)
            && dt
                .internal_tags
                .values()
                .all(|m| self.reads_whole(&m.data_type))
    }

    /// Bytes a structure may have to come in one reply.
    fn reply_room(&self) -> u64 {
        // the packet's own 8 bytes, the version check and the structure read's 10
        (u64::from(self.connection_size)).saturating_sub(8 + VERSION_REPLY as u64 + 10)
    }

    /// Err if a read of the structure `name` does not return it in one reply.
    fn check_together(&self, name: &str) -> std::result::Result<(), TagError> {
        let refuse = |why: String, kind| {
            Err(TagError::new(
                format!("{name} cannot be read in one reply: {why}"),
                kind,
            ))
        };
        if let Err(err) = get_tag_info(&self.tags, name) {
            return Err(err.to_tag_error(ErrorKind::NotFound, None));
        }
        match self.shape(name) {
            Some(s) if s.structure && s.dims > 0 && !name.ends_with(']') => refuse(
                "it is an array, name one element".into(),
                ErrorKind::BadRequest,
            ),
            Some(s) if s.whole && s.bytes > self.reply_room() => refuse(
                format!(
                    "it has {} bytes, a reply holds {}",
                    s.bytes,
                    self.reply_room()
                ),
                ErrorKind::BadRequest,
            ),
            Some(s) if s.whole => Ok(()),
            Some(s) if s.structure => {
                refuse("it is not readable as a whole".into(), ErrorKind::Access)
            }
            _ => refuse("it is not a structure".into(), ErrorKind::BadRequest),
        }
    }

    /// The type a plain read of a tag or member gives.
    fn type_name(&self, tag: &str) -> Option<String> {
        let info = get_tag_info(&self.tags, tag).ok()?;
        if info.is_bool_array() {
            return Some("BOOL".into());
        }
        info.data_type_name().map(str::to_owned)
    }

    /// The result of `tag`, `rest` below a structure of value `value`, as a plain read of it gives.
    fn slice_together(&self, tag: &str, rest: &str, value: &Value) -> TagResult {
        let slice = || -> std::result::Result<(Value, Option<String>), TagError> {
            let unsupported = || {
                TagError::new(
                    format!("{tag} cannot be taken out of its structure, read it on its own"),
                    ErrorKind::BadRequest,
                )
            };
            let (path, bit) = steps(rest).ok_or_else(unsupported)?;
            let name = match bit {
                Some(_) => tag.rsplit_once('.').map_or(tag, |(word, _)| word),
                None => tag,
            };
            let info = get_tag_info(&self.tags, name)
                .map_err(|e| e.to_tag_error(ErrorKind::NotFound, None))?;
            let mut value = planner::dig(value, &path).ok_or_else(unsupported)?;
            if is_member_array(info) && !name.ends_with(']') {
                // an array without an index reads its first element
                value = planner::dig(&value, &[Key::Index(0)]).ok_or_else(unsupported)?;
            }
            let Some(bit) = bit else {
                return Ok((value, self.type_name(name)));
            };
            let set = match &value {
                Value::Array(bits) => bits.get(bit).and_then(Value::as_bool), // a bit string
                Value::Bool(_) => None,
                word => {
                    let bits = info
                        .data_type_name()
                        .and_then(Elementary::from_name)
                        .map_or(0, |e| e.size() * 8);
                    word.as_i128()
                        .filter(|_| bit < bits)
                        .map(|n| n >> bit & 1 == 1)
                }
            };
            let set = set.ok_or_else(|| {
                TagError::new(format!("{tag}: no such bit"), ErrorKind::BadRequest)
            })?;
            Ok((Value::Bool(set), Some("BOOL".into())))
        };
        match slice() {
            Ok((value, data_type)) => TagResult {
                tag: tag.to_owned(),
                value: Some(value),
                data_type,
                error: None,
            },
            Err(error) => failed(tag, error),
        }
    }
}

fn is_member_array(info: TagInfo<'_>) -> bool {
    matches!(info, TagInfo::Member(m) if m.array.is_some_and(|n| n > 0))
}

fn failed(tag: &str, error: TagError) -> TagResult {
    TagResult {
        tag: tag.to_owned(),
        value: None,
        data_type: None,
        error: Some(error),
    }
}

/// What follows the structure `name` in `tag` (empty for the structure itself), None if `tag` is not under it.
fn below<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let start = tag.get(..name.len())?;
    let rest = &tag[name.len()..];
    (start.eq_ignore_ascii_case(name) && (rest.is_empty() || rest.starts_with(['.', '['])))
        .then_some(rest)
}

/// The members and indexes of a path below a structure and the bit it ends with; None for `{n}` and odd syntax.
fn steps(rest: &str) -> Option<(Vec<Key>, Option<usize>)> {
    let (segments, trailing) = tagpath::segments(rest);
    if !trailing.is_empty() {
        return None;
    }
    let mut path = Vec::with_capacity(segments.len());
    for (i, segment) in segments.iter().enumerate() {
        if segment.text.starts_with('[') {
            match segment.index()?.as_slice() {
                [one] if segment.sep.is_empty() => path.push(Key::Index(*one)),
                _ => return None,
            }
        } else if segment.sep != "." {
            return None;
        } else if segment.is_name() {
            path.push(Key::Member(segment.text.to_owned()));
        } else if i + 1 == segments.len() && segment.text.bytes().all(|b| b.is_ascii_digit()) {
            return Some((path, Some(segment.text.parse().ok()?)));
        } else {
            return None;
        }
    }
    Some((path, None))
}

impl LogixDriver {
    /// Reads tags like [`read`](crate::Driver::read), one result per tag in order, but chooses what to request:
    /// members of one structure (or elements of one atomic array) are read through one read of the structure (or
    /// of the range) when that is cheaper. A read service costs about as much time as 450 reply bytes, so a
    /// structure is read whole when it adds at most that many bytes per read it saves, and never when it would
    /// take more packets of the connection's size than the plain reads. A structure the controller refuses to
    /// read whole is read by its members.
    ///
    /// `together` names structures (`Line1.Motor`, `Tanks[3]`) whose requested members must come from one reply,
    /// whatever it costs. If that is not possible (the structure does not fit one reply, or cannot be read whole)
    /// those members get an error instead of values from different replies; so does what a structure's value does
    /// not hold (`LEN` and `DATA` of a string, an element count `Data{2}`). One reply is not one program scan: the
    /// controller may answer in the middle of a scan.
    pub fn read_planned(&self, tags: &[&str], together: &[&str]) -> Result<Vec<TagResult>> {
        let mut facts = self.session.facts();
        // the outermost `together` structure above each tag
        let above: Vec<Option<&str>> = tags
            .iter()
            .map(|tag| {
                let names = together.iter().copied();
                names
                    .filter(|name| below(tag, name).is_some())
                    .min_by_key(|name| name.len())
            })
            .collect();
        let mut refused: HashMap<&str, TagError> = HashMap::new();
        let mut wanted: Vec<String> = Vec::with_capacity(tags.len());
        let mut whole: HashSet<&str> = HashSet::new();
        for (tag, name) in tags.iter().zip(&above) {
            let Some(name) = *name else {
                wanted.push((*tag).to_owned());
                continue;
            };
            if !whole.insert(name) {
                continue;
            }
            if get_tag_info(&facts.tags, name).is_err() {
                // lazy tags: loaded at their first use
                match self.get_tag_info(name) {
                    Err(err @ crate::Error::Comm { .. }) => return Err(err),
                    _ => facts = self.session.facts(),
                }
            }
            match facts.check_together(name) {
                Ok(()) => wanted.push(name.to_owned()),
                Err(error) => {
                    refused.insert(name, error);
                }
            }
        }

        let plan = self.plan(&facts, &wanted, &whole);
        let results = self.run_plan(&plan)?;
        let now = self.session.facts();
        if now.definitions != facts.definitions {
            // the tag table changed during the read: the structure may have outgrown a reply
            for name in &whole {
                if let Err(error) = now.check_together(name) {
                    refused.entry(name).or_insert(error);
                }
            }
        }

        let missing = |tag: &str| failed(tag, TagError::new("No reply", ErrorKind::Comm));
        Ok(tags
            .iter()
            .zip(&above)
            .map(|(tag, name)| {
                let Some(name) = *name else {
                    return results.get(*tag).cloned().unwrap_or_else(|| missing(tag));
                };
                if let Some(error) = refused.get(name) {
                    return failed(tag, error.clone());
                }
                let result = results.get(name).cloned().unwrap_or_else(|| missing(tag));
                match (result.error, result.value) {
                    (None, Some(value)) => {
                        now.slice_together(tag, below(tag, name).unwrap_or_default(), &value)
                    }
                    (error, _) => failed(
                        tag,
                        error.unwrap_or_else(|| TagError::new("No value", ErrorKind::Other)),
                    ),
                }
            })
            .collect())
    }

    /// The reads for `tags`, from the plans made before if the definitions are still the same. `together` are
    /// those of the tags that must come in one reply.
    fn plan(
        &self,
        facts: &LogixFacts,
        tags: &[String],
        together: &HashSet<&str>,
    ) -> Arc<Vec<Read>> {
        let mut plans = self.plans.lock().unwrap_or_else(PoisonError::into_inner);
        if (plans.definitions, plans.connection_size) != (facts.definitions, facts.connection_size)
        {
            *plans = Plans {
                definitions: facts.definitions,
                connection_size: facts.connection_size,
                ..Plans::default()
            };
        }
        let mut one_reply: Vec<String> = together.iter().map(|&name| name.to_owned()).collect();
        one_reply.sort_unstable();
        let key = (tags.to_vec(), one_reply);
        if let Some(plan) = plans.plans.get(&key) {
            return Arc::clone(plan);
        }
        let mut reads = planner::plan(
            tags,
            facts,
            facts.reply_room(),
            &plans.refused,
            usize::from(facts.connection_size),
            None,
        );
        // a bigger structure that was itself requested may take several replies: not for `together` ones
        let mut apart = Vec::new();
        for read in &mut reads {
            let fits = facts
                .shape(&read.name)
                .is_none_or(|s| s.bytes <= facts.reply_room());
            if !fits {
                read.members.retain(|(tag, path)| {
                    let keep = path.is_none() || !together.contains(tag.as_str());
                    if !keep {
                        apart.push(Read {
                            name: tag.clone(),
                            members: vec![(tag.clone(), None)],
                        });
                    }
                    keep
                });
            }
        }
        reads.extend(apart);
        if plans.plans.len() >= MAX_PLANS {
            plans.plans.clear();
        }
        let plan = Arc::new(reads);
        plans.plans.insert(key, Arc::clone(&plan));
        plan
    }

    /// Reads a plan; the tags of a group read that failed are read one by one. Results by tag.
    fn run_plan(&self, plan: &[Read]) -> Result<HashMap<String, TagResult>> {
        let names: Vec<&str> = plan.iter().map(|r| r.name.as_str()).collect();
        let mut out = HashMap::new();
        if names.is_empty() {
            return Ok(out);
        }
        let results = self.read(&names)?;
        let facts = self.session.facts();
        let mut again: Vec<(&str, &str)> = Vec::new(); // (tag, group read)
        for (read, result) in plan.iter().zip(results) {
            for (tag, path) in &read.members {
                let sliced = match path {
                    None if read.members.len() == 1 || result.error.is_none() => {
                        Some(result.clone())
                    }
                    None => None,
                    Some(path) => result
                        .value
                        .as_ref()
                        .filter(|_| result.error.is_none())
                        .and_then(|value| planner::dig(value, path))
                        .map(|value| TagResult {
                            tag: tag.clone(),
                            value: Some(value),
                            data_type: facts.type_name(tag),
                            error: None,
                        }),
                };
                match sliced {
                    Some(result) => {
                        out.insert(tag.clone(), result);
                    }
                    None => again.push((tag, &read.name)),
                }
            }
        }
        if !again.is_empty() {
            let names: Vec<&str> = again.iter().map(|(tag, _)| *tag).collect();
            let mut refused = HashSet::new();
            for ((tag, group), result) in again.into_iter().zip(self.read(&names)?) {
                if result.error.is_none() {
                    refused.insert(group.split('{').next().unwrap_or(group).to_lowercase());
                }
                out.insert(tag.to_owned(), result);
            }
            if !refused.is_empty() {
                // the members read and the whole did not: not whole again until the definitions change
                let mut plans = self.plans.lock().unwrap_or_else(PoisonError::into_inner);
                plans.refused.extend(refused);
                plans.plans.clear();
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_is_below_a_structure_only_at_a_step() {
        assert_eq!(below("line1.Motor.Speed", "Line1.motor"), Some(".Speed"));
        assert_eq!(below("Line1.Motor", "Line1.Motor"), Some(""));
        assert_eq!(below("Tanks[3].Level", "Tanks[3]"), Some(".Level"));
        assert_eq!(below("Line1.Motor2.Speed", "Line1.Motor"), None);
        assert_eq!(below("Line1", "Line1.Motor"), None);
    }

    #[test]
    fn steps_split_members_indexes_and_a_bit() {
        let m = |s: &str| Key::Member(s.into());
        assert_eq!(steps(""), Some((vec![], None)));
        assert_eq!(
            steps(".Data[2].Status.3"),
            Some((vec![m("Data"), Key::Index(2), m("Status")], Some(3)))
        );
        for odd in [".Data{2}", ".Data[1]{2}", ".3.X", ".Data[1,2]", "..X"] {
            assert_eq!(steps(odd), None, "{odd}");
        }
    }
}
