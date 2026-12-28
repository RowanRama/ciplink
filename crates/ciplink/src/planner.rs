//! Read planner: one read of a struct instead of several reads of its members, which are sliced out of it.
//!
//! A poll costs about 12 ms per packet plus 1.35 ms per read service, so fewer reads matter, but an extra packet
//! costs far more than a few reads. For the tags of one cycle, a struct (a tag, an array element or a nested
//! member, at most `whole_max_bytes`) or a run of elements of one atomic array (`A[3]{5}`) replaces the reads of
//! the tags under it when that pays: groups are taken best first by extra reply bytes per read saved, each only if
//! it costs at most [`BYTES_PER_READ`] extra reply bytes per read saved and the cycle's estimated packet count does
//! not grow over plain reads. A `together` struct is always read whole.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};

use indexmap::IndexMap;

use crate::Value;
use crate::tagpath;

/// One read service (~1.35 ms) costs about as much packet time as this many reply bytes.
pub const BYTES_PER_READ: u64 = 450;
/// Request and reply budget of a packet when the driver has no connection size.
pub const PACKET_BYTES: usize = 4000;
/// Request bytes of ciplink's tag table version check, sent in every packet with instance IDs.
pub const VERSION_REQUEST: usize = 20;
/// Reply bytes of ciplink's tag table version check.
pub const VERSION_REPLY: usize = 44;

/// What the planner knows of a tag or member.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    /// The symbol instance ID of a tag.
    pub instance_id: Option<u32>,
    /// Number of array dimensions, 0 for a scalar.
    pub dims: usize,
    /// Bytes of one element (4 when unknown).
    pub bytes: u64,
    /// A structure or string: its reply carries a structure handle.
    pub structure: bool,
    /// A structure (not a string) that can be read whole.
    pub whole: bool,
    /// A BOOL or a BOOL array: its elements are bits, never sliced through or read as a run.
    pub bools: bool,
    /// An atomic type whose elements can be read as a run (`A[3]{5}`): of known size, its elements not bits.
    pub run: bool,
}

/// The tag definitions a plan is made from.
pub trait Shapes {
    /// The shape of a tag or member path, indexes ignored; None for unknown names and bits.
    fn shape(&self, name: &str) -> Option<Shape>;
}

/// A slice step into a read value.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Key {
    /// A struct member (matched ignoring case).
    Member(String),
    /// An array element.
    Index(usize),
}

/// One read service of a plan and the requested tags it serves.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Read {
    /// The tag name read: a tag, a struct (`Line1.Motor`) or a run (`Trend[3]{5}`).
    pub name: String,
    /// `(tag, path)`: the keys that slice the tag's value out of the read value, None for the value as read.
    pub members: Vec<(String, Option<Vec<Key>>)>,
}

// ------------------------------------------------------------------------------------------------ names

/// What a token of a tag name addresses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tok {
    /// A tag (with its program) or a member.
    Name(String),
    /// A one-dimension index.
    Index(usize),
    /// A multi-dimensional index; never sliced through.
    Multi(Vec<usize>),
}

/// One step of a tag name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    /// Its text, with the `.` before it.
    pub text: String,
    /// What it addresses.
    pub key: Tok,
}

/// The tokens of a tag name; None for what is never grouped: bit access (`X.5`), `X{3}`, odd syntax.
pub fn tokenize(name: &str) -> Option<Vec<Token>> {
    let (prefix, rest) = tagpath::program_split(name);
    if !prefix.is_empty() && !prefix.ends_with('.') {
        return None; // a program without a tag
    }
    let (segments, trailing) = tagpath::segments(rest);
    if !trailing.is_empty() {
        return None;
    }
    let mut tokens: Vec<Token> = Vec::with_capacity(segments.len());
    for (i, segment) in segments.iter().enumerate() {
        let key = if segment.text.starts_with('[') {
            if !segment.sep.is_empty() {
                return None;
            }
            match segment.index()?.as_slice() {
                [one] => Tok::Index(*one),
                many => Tok::Multi(many.to_vec()),
            }
        } else {
            // the first name has no dot, the others need one
            if segment.sep != if i == 0 { "" } else { "." } || !segment.is_name() {
                return None;
            }
            Tok::Name(segment.text.to_owned())
        };
        tokens.push(Token {
            text: format!("{}{}", segment.sep, segment.text),
            key,
        });
    }
    let first = tokens.first_mut()?;
    let Tok::Name(base) = &first.key else {
        return None;
    };
    first.key = Tok::Name(format!("{prefix}{base}"));
    first.text = format!("{prefix}{}", first.text);
    Some(tokens)
}

fn join(tokens: &[Token]) -> String {
    tokens.iter().map(|t| t.text.as_str()).collect()
}

fn to_usize(v: u64) -> usize {
    usize::try_from(v).unwrap_or(usize::MAX)
}

fn padded(text: &str) -> usize {
    2 + text.len() + text.len() % 2
}

fn index_size(i: usize) -> usize {
    if i < 256 { 2 } else { 4 }
}

// ------------------------------------------------------------------------------------------------ sizes

/// Estimated size of a Read Tag service for `name`, the base tag addressed by its instance ID (a 16-bit ID when
/// unknown, as on most real controllers).
pub fn request_size(name: &str, catalog: &dyn Shapes) -> usize {
    let Some(tokens) = tokenize(name) else {
        return 10 + name.len() + name.len() % 2;
    };
    let base = &tokens[0].text;
    let instance = catalog.shape(base).and_then(|n| n.instance_id);
    let mut size = 8 + match instance {
        Some(i) if i < 256 => 2,
        Some(i) if i >= 65536 => 6,
        _ => 4,
    };
    let (prefix, _) = tagpath::program_split(base);
    if !prefix.is_empty() {
        size += padded(prefix.trim_end_matches('.'));
    }
    for token in &tokens[1..] {
        size += match &token.key {
            Tok::Name(n) => padded(n),
            Tok::Index(i) => index_size(*i),
            Tok::Multi(v) => v.iter().map(|i| index_size(*i)).sum(),
        };
    }
    size
}

/// Estimated reply size of a read of one element of `shape` (12 when unknown).
pub fn reply_size(shape: Option<Shape>) -> usize {
    shape.map_or(12, |s| {
        to_usize(s.bytes).saturating_add(if s.structure { 10 } else { 8 })
    })
}

/// Estimated (request, reply) sizes of a read of `name` as [`plan`] writes it, `A[3]{5}` included.
pub fn read_size(name: &str, catalog: &dyn Shapes) -> (usize, usize) {
    let Some((base, count)) = tagpath::split_count(name) else {
        return (request_size(name, catalog), reply_size(catalog.shape(name)));
    };
    let array = catalog.shape(base);
    let request = request_size(base, catalog);
    if array.is_some_and(|a| a.bools) {
        return (request, count.div_ceil(32) * 4 + 8); // BOOLs, 32 per word
    }
    let overhead = if array.is_some_and(|a| a.structure) {
        10
    } else {
        8
    };
    let element = reply_size(array).saturating_sub(overhead);
    (
        request,
        count.saturating_mul(element).saturating_add(overhead),
    )
}

/// Size of one element of an atomic 1-D array whose elements can be read as a run, else None.
fn element_size(shape: Option<Shape>) -> Option<usize> {
    shape
        .filter(|s| s.run && s.dims == 1)
        .map(|s| to_usize(s.bytes))
}

/// The structure size if the path is one struct that can be read whole, else None.
fn struct_size(shape: Option<Shape>, last: &Tok) -> Option<u64> {
    let shape = shape?;
    if matches!(last, Tok::Name(_)) && shape.dims > 0 {
        return None; // a whole array: a read without an index gets its first element only
    }
    shape.whole.then_some(shape.bytes)
}

// ------------------------------------------------------------------------------------------------ packets

/// The indexes of the reads in each packet and the packet count, packed in order as ciplink does: the other
/// reads first, then each fragmented read alone, taking several packets. A read sent alone also gets a
/// standalone version check before and after it (the worker sends each in its own plc.read, so both count).
pub fn pack(sizes: &[(usize, usize)], budget: usize) -> (Vec<Vec<usize>>, usize) {
    let (empty_request, empty_reply) = (10 + VERSION_REQUEST, 8 + VERSION_REPLY);
    let mut groups = Vec::new();
    let mut fragmented = Vec::new();
    let mut count = 0;
    let mut current = Vec::new();
    let (mut request, mut reply) = (empty_request, empty_reply);
    for (i, &(req, rep)) in sizes.iter().enumerate() {
        if empty_request.saturating_add(req) > budget || empty_reply.saturating_add(rep) > budget {
            fragmented.push(vec![i]);
            count += rep
                .div_ceil(budget.saturating_sub(empty_reply).max(1))
                .max(1)
                + 2;
            continue;
        }
        if !current.is_empty() && (request + req > budget || reply + rep > budget) {
            groups.push(std::mem::take(&mut current));
            count += 1;
            (request, reply) = (empty_request, empty_reply);
        }
        current.push(i);
        request += req;
        reply += rep;
    }
    if !current.is_empty() {
        groups.push(current);
        count += 1;
    }
    groups.extend(fragmented);
    (groups, count)
}

/// Packets for reads of these (request, reply) sizes, packed in order as ciplink does.
pub fn packets(sizes: &[(usize, usize)], budget: usize) -> usize {
    pack(sizes, budget).1
}

// ------------------------------------------------------------------------------------------------ plan

/// A read while planning: its group key (None for a plain read), the tags it serves, sizes and name.
#[derive(Clone)]
struct Pending {
    key: Option<String>,
    members: Vec<String>,
    size: (usize, usize),
    name: String,
}

/// A run of requested elements of one atomic array.
struct Run<'a> {
    array: String,
    size: usize,
    index: HashMap<&'a str, usize>,
}

impl Run<'_> {
    /// (first index, element count) of the run's read that serves `members`.
    fn span(&self, members: &[String]) -> (usize, usize) {
        let indexes = members
            .iter()
            .filter_map(|t| self.index.get(t.as_str()).copied());
        let start = indexes.clone().min().unwrap_or(0);
        (start, indexes.max().unwrap_or(start) - start + 1)
    }
}

/// What merging the reads under a key would give.
struct Cost {
    key: String,
    /// The slots merged, in order; the merged read takes the first.
    covered: Vec<usize>,
    members: Vec<String>,
    name: String,
    size: (usize, usize),
    /// Reads saved.
    saved: usize,
    /// Reply bytes added (negative: saved).
    extra: i128,
}

impl Cost {
    /// Best first: lowest extra bytes per read saved, then most reads saved, then key.
    fn order(&self, other: &Cost) -> Ordering {
        (self.extra * other.saved as i128)
            .cmp(&(other.extra * self.saved as i128))
            .then(other.saved.cmp(&self.saved))
            .then_with(|| self.key.cmp(&other.key))
    }
}

/// The requested elements of the 1-D atomic arrays, by lowercase array path.
#[derive(Default)]
struct Elements<'a> {
    /// array key -> (index, tag) of the requested elements
    requested: IndexMap<String, Vec<(usize, &'a str)>>,
    /// array key -> (array path, element size)
    arrays: HashMap<String, (String, usize)>,
}

/// What [`plan`] knows of the requested tags: the structs above them that can be read whole and the runs of array
/// elements, each under a key (a lowercase struct path; a run's key also holds a `{`, which no struct key does).
struct Groups<'a> {
    catalog: &'a dyn Shapes,
    /// tag -> its tokens
    parsed: HashMap<&'a str, Vec<Token>>,
    /// tag -> struct key -> tokens of that struct
    depth: HashMap<&'a str, HashMap<String, usize>>,
    /// struct key -> read name
    names: HashMap<String, String>,
    /// struct key -> structure size, in the order found
    sizes: IndexMap<String, u64>,
    /// struct key -> number of tokens
    levels: HashMap<String, usize>,
    /// struct keys that are themselves a requested tag
    whole: HashSet<String>,
    /// key -> the requested tags its read can serve
    under: HashMap<String, HashSet<&'a str>>,
    /// run key -> the run
    runs: HashMap<String, Run<'a>>,
}

impl<'a> Groups<'a> {
    /// Step 1: the structs above each tag (and the tag itself) that can be read whole, deepest first, and the
    /// requested elements of atomic arrays.
    fn find(
        catalog: &'a dyn Shapes,
        tags: &'a [String],
        no_group: &HashSet<String>,
    ) -> (Self, Elements<'a>) {
        let mut groups = Groups {
            catalog,
            parsed: HashMap::new(),
            depth: HashMap::new(),
            names: HashMap::new(),
            sizes: IndexMap::new(),
            levels: HashMap::new(),
            whole: HashSet::new(),
            under: HashMap::new(),
            runs: HashMap::new(),
        };
        let mut elements = Elements::default();
        let mut seen = HashSet::new();
        for tag in tags {
            let Some(tokens) = tokenize(tag) else {
                continue;
            };
            if !seen.insert(tag.to_lowercase()) {
                continue;
            }
            let n = tokens.len();
            let last = &tokens[n - 1].key;
            let Some(info) = catalog.shape(tag) else {
                continue;
            };
            if info.dims > 0 && matches!(last, Tok::Name(_)) {
                continue; // an array read without an index (its first element only)
            }
            if let (true, Tok::Index(i)) = (n > 1, last) {
                let array = join(&tokens[..n - 1]);
                let akey = array.to_lowercase();
                if let Some(size) = element_size(catalog.shape(&array))
                    && !no_group.contains(&akey)
                {
                    elements
                        .requested
                        .entry(akey.clone())
                        .or_default()
                        .push((*i, tag.as_str()));
                    elements.arrays.insert(akey, (array, size));
                }
            }
            for k in (1..=n).rev() {
                if k < n {
                    // the slice gains token k: a member of a structure (not of a string, whose value has none), or
                    // an index of an array that is not BOOLs
                    let sliced = catalog.shape(&join(&tokens[..k]));
                    let ok = match &tokens[k].key {
                        Tok::Multi(_) => false,
                        Tok::Index(_) => sliced.is_some_and(|s| !s.bools),
                        Tok::Name(_) => sliced.is_none_or(|s| s.whole),
                    };
                    if !ok {
                        break;
                    }
                }
                let prefix = join(&tokens[..k]);
                let key = prefix.to_lowercase();
                if no_group.contains(&key) {
                    continue;
                }
                let Some(size) = struct_size(catalog.shape(&prefix), &tokens[k - 1].key) else {
                    continue;
                };
                groups
                    .depth
                    .entry(tag.as_str())
                    .or_default()
                    .insert(key.clone(), k);
                groups.names.entry(key.clone()).or_insert(prefix);
                groups.sizes.insert(key.clone(), size);
                groups.levels.insert(key.clone(), k);
                if k == n {
                    groups.whole.insert(key.clone());
                }
                groups.under.entry(key).or_default().insert(tag.as_str());
            }
            groups.parsed.insert(tag.as_str(), tokens);
        }
        (groups, elements)
    }

    /// Step 2: the struct keys worth trying: those serving two tags or more that are a requested tag themselves or
    /// at most `whole_max_bytes`.
    fn candidates(&self, whole_max_bytes: u64) -> BTreeSet<String> {
        self.under
            .iter()
            .filter(|(key, served)| {
                served.len() >= 2
                    && (self.whole.contains(*key)
                        || self.sizes.get(*key).is_some_and(|s| *s <= whole_max_bytes))
            })
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// Step 3: the runs of requested elements, split where bridging the gap alone would break the cost rule;
    /// returns their keys.
    fn add_runs(&mut self, mut elements: Elements<'a>) -> Vec<String> {
        let mut keys = Vec::new();
        for (akey, items) in &mut elements.requested {
            items.sort_unstable();
            let (array, size) = &elements.arrays[akey];
            let mut clusters: Vec<Vec<(usize, &str)>> = Vec::new();
            for &(index, tag) in items.iter() {
                let gap = clusters.last().and_then(|c| c.last()).map(|&(prev, _)| {
                    index
                        .saturating_sub(prev)
                        .saturating_sub(1)
                        .saturating_mul(*size)
                });
                if gap.is_none_or(|g| g as u64 > BYTES_PER_READ) {
                    clusters.push(Vec::new());
                }
                if let Some(c) = clusters.last_mut() {
                    c.push((index, tag));
                }
            }
            for (c, cluster) in clusters.iter().enumerate() {
                if cluster.len() >= 2 {
                    let key = format!("{akey}{{{c}"); // a "{" is never in a struct key
                    self.under
                        .insert(key.clone(), cluster.iter().map(|&(_, t)| t).collect());
                    self.runs.insert(
                        key.clone(),
                        Run {
                            array: array.clone(),
                            size: *size,
                            index: cluster.iter().map(|&(i, t)| (t, i)).collect(),
                        },
                    );
                    keys.push(key);
                }
            }
        }
        keys
    }

    /// The read name and sizes of the read of `key` that serves `members`.
    fn group(&self, key: &str, members: &[String]) -> (String, (usize, usize)) {
        match self.runs.get(key) {
            None => {
                let name = self.names.get(key).cloned().unwrap_or_default();
                let reply = to_usize(self.sizes.get(key).copied().unwrap_or(0)).saturating_add(10);
                let request = request_size(&name, self.catalog);
                (name, (request, reply))
            }
            Some(run) => {
                let (start, count) = run.span(members);
                let element = format!("{}[{start}]", run.array);
                let reply = count.saturating_mul(run.size).saturating_add(8);
                (
                    format!("{element}{{{count}}}"),
                    (request_size(&element, self.catalog), reply),
                )
            }
        }
    }

    /// The reads with the ones all under `key` merged at the first one's place, None if fewer than two.
    fn merge(&self, key: &str, reads: &[Pending]) -> Option<Vec<Pending>> {
        let served = self.under.get(key)?;
        let covered: Vec<usize> = (0..reads.len())
            .filter(|&i| reads[i].members.iter().all(|t| served.contains(t.as_str())))
            .collect();
        if covered.len() < 2 {
            return None;
        }
        let members: Vec<String> = covered
            .iter()
            .flat_map(|&i| reads[i].members.iter().cloned())
            .collect();
        let (name, size) = self.group(key, &members);
        let mut new = Vec::with_capacity(reads.len() + 1 - covered.len());
        for (i, r) in reads.iter().enumerate() {
            if i == covered[0] {
                new.push(Pending {
                    key: Some(key.to_owned()),
                    members: members.clone(),
                    size,
                    name: name.clone(),
                });
            } else if !covered.contains(&i) {
                new.push(r.clone());
            }
        }
        Some(new)
    }

    /// Step 5: the `together` structs read whole, outermost first, ignoring whole_max_bytes and the cost rule but
    /// fitting one packet; they are candidates no more.
    fn merge_together(
        &self,
        reads: &mut Vec<Pending>,
        candidates: &mut BTreeSet<String>,
        together: &dyn Fn(&str) -> bool,
        budget: usize,
    ) {
        let fits = budget.saturating_sub(8 + VERSION_REPLY);
        let mut keys: Vec<&String> = self
            .sizes
            .iter()
            .filter(|(k, s)| {
                self.under.get(*k).is_some_and(|u| u.len() >= 2)
                    && to_usize(**s).saturating_add(10) <= fits
            })
            .map(|(k, _)| k)
            .collect();
        keys.sort_by_key(|k| self.levels.get(*k).copied().unwrap_or(0)); // stable: upload order within a level
        for key in keys {
            if together(self.names.get(key).map_or("", String::as_str)) {
                if let Some(merged) = self.merge(key, reads) {
                    *reads = merged;
                }
                candidates.remove(key);
            }
        }
    }

    /// Step 6: the best candidate merged, again and again: lowest extra bytes per read saved, then most reads
    /// saved, then key; each only within the cost rule and never adding a packet over the plain reads.
    ///
    /// A merge changes only the candidates that share a read with it, so the others keep their cost.
    fn merge_best(
        &self,
        reads: &mut Vec<Pending>,
        candidates: BTreeSet<String>,
        no_group: &HashSet<String>,
        budget: usize,
    ) {
        let limit = packets(&sizes_of(reads), budget);
        let mut slots: Vec<Option<Pending>> = std::mem::take(reads).into_iter().map(Some).collect();
        let mut holders: HashMap<String, Vec<usize>> = HashMap::new(); // tag -> the slots that serve it
        for (i, read) in slots.iter().enumerate() {
            for tag in read.iter().flat_map(|r| &r.members) {
                holders.entry(tag.clone()).or_default().push(i);
            }
        }
        let mut costs: Vec<Cost> = candidates
            .into_iter()
            .filter_map(|key| self.cost(key, &slots, &holders, no_group))
            .collect();
        loop {
            costs.sort_by(Cost::order);
            let best = costs.iter().position(|cost| {
                let sizes: Vec<_> = (0..slots.len())
                    .filter_map(|i| match cost.covered.binary_search(&i) {
                        Ok(0) => Some(cost.size),
                        Ok(_) => None,
                        Err(_) => slots[i].as_ref().map(|r| r.size),
                    })
                    .collect();
                packets(&sizes, budget) <= limit
            });
            let Some(best) = best else { break };
            let merged = costs.remove(best);
            let first = merged.covered[0];
            for &i in &merged.covered {
                slots[i] = None;
            }
            for tag in &merged.members {
                holders.insert(tag.clone(), vec![first]);
            }
            slots[first] = Some(Pending {
                key: Some(merged.key),
                members: merged.members,
                size: merged.size,
                name: merged.name,
            });
            costs = costs
                .into_iter()
                .filter_map(|cost| {
                    let shares = |i: &usize| merged.covered.binary_search(i).is_ok();
                    if cost.covered.iter().any(shares) {
                        self.cost(cost.key, &slots, &holders, no_group)
                    } else {
                        Some(cost)
                    }
                })
                .collect();
        }
        *reads = slots.into_iter().flatten().collect();
    }

    /// The merge of the reads all under `key`, None if they are fewer than two or it breaks the cost rule.
    fn cost(
        &self,
        key: String,
        slots: &[Option<Pending>],
        holders: &HashMap<String, Vec<usize>>,
        no_group: &HashSet<String>,
    ) -> Option<Cost> {
        let served = self.under.get(&key)?;
        let holding: BTreeSet<usize> = served
            .iter()
            .filter_map(|t| holders.get(*t))
            .flatten()
            .copied()
            .collect();
        let (mut covered, mut members, mut before) = (Vec::new(), Vec::new(), 0);
        for i in holding {
            if let Some(read) = &slots[i]
                && read.members.iter().all(|t| served.contains(t.as_str()))
            {
                covered.push(i);
                members.extend(read.members.iter().cloned());
                before += read.size.1;
            }
        }
        if covered.len() < 2 {
            return None;
        }
        let (name, size) = self.group(&key, &members);
        let saved = covered.len() - 1;
        let extra = size.1 as i128 - before as i128;
        (extra <= i128::from(BYTES_PER_READ) * saved as i128
            && !no_group.contains(&name.to_lowercase()))
        .then_some(Cost {
            key,
            covered,
            members,
            name,
            size,
            saved,
            extra,
        })
    }

    /// Step 7: each read with the paths that slice its tags out of the value read.
    fn finish(&self, reads: Vec<Pending>) -> Vec<Read> {
        reads
            .into_iter()
            .map(|r| {
                let members = match &r.key {
                    None => vec![(r.name.clone(), None)],
                    Some(key) => match self.runs.get(key) {
                        Some(run) => {
                            let (start, _) = run.span(&r.members);
                            r.members
                                .iter()
                                .map(|t| {
                                    let i = run.index.get(t.as_str()).copied().unwrap_or(start);
                                    (t.clone(), Some(vec![Key::Index(i - start)]))
                                })
                                .collect()
                        }
                        None => r
                            .members
                            .iter()
                            .map(|t| (t.clone(), self.path(t, key)))
                            .collect(),
                    },
                };
                Read {
                    name: r.name,
                    members,
                }
            })
            .collect()
    }

    /// The keys that slice `tag` out of the read of struct `key`, None when the read is the tag itself.
    fn path(&self, tag: &str, key: &str) -> Option<Vec<Key>> {
        let tokens = self.parsed.get(tag).map_or(&[][..], Vec::as_slice);
        let k = self
            .depth
            .get(tag)
            .and_then(|d| d.get(key))
            .copied()
            .unwrap_or(tokens.len());
        (k < tokens.len()).then(|| {
            tokens[k..]
                .iter()
                .map(|tok| match &tok.key {
                    Tok::Name(n) => Key::Member(n.clone()),
                    Tok::Index(i) => Key::Index(*i),
                    // never in a path: find() stops slicing at a multi-dimensional index
                    Tok::Multi(v) => Key::Index(v.first().copied().unwrap_or(0)),
                })
                .collect()
        })
    }
}

fn sizes_of(reads: &[Pending]) -> Vec<(usize, usize)> {
    reads.iter().map(|r| r.size).collect()
}

/// Step 4: one plain read per tag, sized as [`chunks`] sizes them.
fn plain_reads(tags: &[String], catalog: &dyn Shapes) -> Vec<Pending> {
    tags.iter()
        .map(|tag| Pending {
            key: None,
            members: vec![tag.clone()],
            size: read_size(tag, catalog),
            name: tag.clone(),
        })
        .collect()
}

/// The reads for `tags` in packet order. `catalog` holds the tag definitions; names in `no_group` (lowercase)
/// are not read whole; `budget` is bytes per packet; `together(struct path)` is true if the requested tags under
/// that struct are always read in one read.
pub fn plan(
    tags: &[String],
    catalog: &dyn Shapes,
    whole_max_bytes: u64,
    no_group: &HashSet<String>,
    budget: usize,
    together: Option<&dyn Fn(&str) -> bool>,
) -> Vec<Read> {
    let (mut groups, elements) = Groups::find(catalog, tags, no_group);
    let mut candidates = groups.candidates(whole_max_bytes);
    candidates.extend(groups.add_runs(elements));
    let mut reads = plain_reads(tags, catalog);
    if let Some(together) = together {
        groups.merge_together(&mut reads, &mut candidates, together, budget);
    }
    groups.merge_best(&mut reads, candidates, no_group, budget);
    groups.finish(reads)
}

/// `reads` (a plan) split into lists of about one packet each, packed as [`packets`] counts them.
pub fn chunks(reads: Vec<Read>, catalog: &dyn Shapes, budget: usize) -> Vec<Vec<Read>> {
    let sizes: Vec<_> = reads.iter().map(|r| read_size(&r.name, catalog)).collect();
    let (groups, _) = pack(&sizes, budget);
    let mut slots: Vec<Option<Read>> = reads.into_iter().map(Some).collect();
    groups
        .into_iter()
        .map(|g| {
            g.into_iter()
                .filter_map(|i| slots.get_mut(i).and_then(Option::take))
                .collect()
        })
        .collect()
}

/// The part of a read value at `path` (member names ignoring case, array indexes), None if it isn't there.
pub fn dig(value: &Value, path: &[Key]) -> Option<Value> {
    let mut value = value;
    for key in path {
        value = match (key, value) {
            (Key::Index(i), Value::Array(items)) => items.get(*i)?,
            (Key::Member(m), Value::Struct(members)) => members.get(m).or_else(|| {
                members
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(m))
                    .map(|(_, v)| v)
            })?,
            _ => return None,
        };
    }
    Some(value.clone())
}
