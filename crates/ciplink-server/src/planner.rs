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

use ciplink::Value;
use ciplink::cip::TagResult;
use indexmap::IndexMap;

use crate::plc::{Catalog, Kind, Node, Plc, atomic_size};
use crate::tagpath;

/// One read service (~1.35 ms) costs about as much packet time as this many reply bytes.
pub const BYTES_PER_READ: u64 = 450;
/// Request and reply budget of a packet when the driver has no connection size.
pub const PACKET_BYTES: usize = 4000;
/// Request bytes of ciplink's tag table version check, sent in every packet with instance IDs.
pub const VERSION_REQUEST: usize = 20;
/// Reply bytes of ciplink's tag table version check.
pub const VERSION_REPLY: usize = 44;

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
enum Tok {
    Name(String),
    Index(usize),
    /// A multi-dimensional index; never sliced through.
    Multi(Vec<usize>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Token {
    text: String,
    key: Tok,
}

/// The tokens of a tag name; None for what is never grouped: bit access (`X.5`), `X{3}`, odd syntax.
fn tokenize(name: &str) -> Option<Vec<Token>> {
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

/// A BOOL array: its elements are bits, never sliced through or read as a run.
fn bools(node: &Node) -> bool {
    node.bool_array() || node.type_name == "BOOL"
}

// ------------------------------------------------------------------------------------------------ sizes

/// Estimated size of a Read Tag service for `name`, the base tag addressed by its instance ID (a 16-bit ID when
/// unknown, as on most real controllers).
fn request_size(name: &str, catalog: &Catalog) -> usize {
    let Some(tokens) = tokenize(name) else {
        return 10 + name.len() + name.len() % 2;
    };
    let base = &tokens[0].text;
    let instance = catalog.info(base).and_then(|n| n.instance_id);
    let mut size = 8 + match instance {
        Some(i) if i < 256 => 2,
        Some(i) if i >= 65536 => 6,
        _ => 4,
    };
    if base
        .get(..8)
        .is_some_and(|h| h.eq_ignore_ascii_case("program:"))
    {
        size += padded(base.split('.').next().unwrap_or_default());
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

/// Estimated reply size of a read of one element of `node` (12 when unknown).
fn reply_size(node: Option<&Node>) -> usize {
    match node {
        None => 12,
        Some(n) if n.kind != Kind::Atomic => {
            to_usize(n.structure_size.unwrap_or(4)).saturating_add(10)
        }
        Some(n) => to_usize(atomic_size(&n.type_name).unwrap_or(4)) + 8,
    }
}

/// Estimated (request, reply) sizes of a read of `name` as [`plan`] writes it, `A[3]{5}` included.
fn read_size(name: &str, catalog: &Catalog) -> (usize, usize) {
    let Some((base, count)) = tagpath::split_count(name) else {
        return (request_size(name, catalog), reply_size(catalog.info(name)));
    };
    let array = catalog.info(base);
    let request = request_size(base, catalog);
    if array.is_some_and(bools) {
        return (request, count.div_ceil(32) * 4 + 8); // BOOLs, 32 per word
    }
    let overhead = if array.is_some_and(|a| a.kind != Kind::Atomic) {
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

/// Size of one element of an atomic 1-D array whose elements can be read as a run, else None. Elements of
/// BOOL arrays and of bit strings (BYTE, WORD, DWORD, LWORD) are bits and never run.
fn element_size(node: Option<&Node>) -> Option<usize> {
    let node = node?;
    if node.kind != Kind::Atomic || node.dims.len() != 1 {
        return None;
    }
    match node.type_name.as_str() {
        "BOOL" | "BYTE" | "WORD" | "DWORD" | "LWORD" => None,
        t => atomic_size(t).map(to_usize),
    }
}

/// The structure size if the path is one struct that can be read whole, else None.
fn struct_size(catalog: &Catalog, node: Option<&Node>, last: &Tok) -> Option<u64> {
    let node = node?;
    if matches!(last, Tok::Name(_)) && !node.dims.is_empty() {
        return None; // a whole array: a read without an index gets its first element only
    }
    catalog.struct_size(node)
}

// ------------------------------------------------------------------------------------------------ packets

/// The indexes of the reads in each packet and the packet count, packed in order as ciplink does: the other
/// reads first, then each fragmented read alone, taking several packets. A read sent alone also gets a
/// standalone version check before and after it (the worker sends each in its own plc.read, so both count).
fn pack(sizes: &[(usize, usize)], budget: usize) -> (Vec<Vec<usize>>, usize) {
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

/// A merge of the reads under one key.
struct Merged {
    reads: Vec<Pending>,
    saved: usize,
    extra: i128,
    name: String,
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
    catalog: &'a Catalog,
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
        catalog: &'a Catalog,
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
            let Some(info) = catalog.info(tag) else {
                continue;
            };
            if !info.dims.is_empty() && matches!(last, Tok::Name(_)) {
                continue; // an array read without an index (its first element only)
            }
            if let (true, Tok::Index(i)) = (n > 1, last) {
                let array = join(&tokens[..n - 1]);
                let akey = array.to_lowercase();
                if let Some(size) = element_size(catalog.info(&array))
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
                    // the slice gains token k: a name, or an index of an array that is not BOOLs
                    match &tokens[k].key {
                        Tok::Multi(_) => break,
                        Tok::Index(_) => {
                            if !catalog.info(&join(&tokens[..k])).is_some_and(|a| !bools(a)) {
                                break;
                            }
                        }
                        Tok::Name(_) => {}
                    }
                }
                let prefix = join(&tokens[..k]);
                let key = prefix.to_lowercase();
                if no_group.contains(&key) {
                    continue;
                }
                let Some(size) = struct_size(catalog, catalog.info(&prefix), &tokens[k - 1].key)
                else {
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
    fn merge(&self, key: &str, reads: &[Pending]) -> Option<Merged> {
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
        let before: usize = covered.iter().map(|&i| reads[i].size.1).sum();
        let extra = size.1 as i128 - before as i128;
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
        Some(Merged {
            reads: new,
            saved: covered.len() - 1,
            extra,
            name,
        })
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
                    *reads = merged.reads;
                }
                candidates.remove(key);
            }
        }
    }

    /// Step 6: the best candidate merged, again and again: lowest extra bytes per read saved, then most reads
    /// saved, then key; each only within the cost rule and never adding a packet over the plain reads.
    fn merge_best(
        &self,
        reads: &mut Vec<Pending>,
        mut candidates: BTreeSet<String>,
        no_group: &HashSet<String>,
        budget: usize,
    ) {
        let limit = packets(&sizes_of(reads), budget);
        loop {
            let mut best: Option<(String, Merged)> = None;
            for key in &candidates {
                let Some(merged) = self.merge(key, reads) else {
                    continue;
                };
                if merged.extra > i128::from(BYTES_PER_READ) * merged.saved as i128
                    || no_group.contains(&merged.name.to_lowercase())
                    || packets(&sizes_of(&merged.reads), budget) > limit
                {
                    continue;
                }
                let better = best.as_ref().is_none_or(|(_, b)| {
                    (merged.extra * b.saved as i128)
                        .cmp(&(b.extra * merged.saved as i128))
                        .then(b.saved.cmp(&merged.saved))
                        == Ordering::Less
                });
                if better {
                    best = Some((key.clone(), merged));
                }
            }
            let Some((key, merged)) = best else { break };
            *reads = merged.reads;
            candidates.remove(&key);
        }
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
fn plain_reads(tags: &[String], catalog: &Catalog) -> Vec<Pending> {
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
    catalog: &Catalog,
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
pub fn chunks(reads: Vec<Read>, catalog: &Catalog, budget: usize) -> Vec<Vec<Read>> {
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

/// Runs a plan split in chunks, one `plc.read` per chunk; `between(plc, partial results)` runs after every chunk
/// but the last (the worker publishes those results and runs queued writes there), and its results are left out
/// of the returned ones. Returns (results by tag, names of failed group reads, read services sent). The members
/// of failed group reads are read one by one after the last chunk, so no value is ever wrong. Err = a lost
/// connection from `plc.read`, or an error from `between`.
#[allow(clippy::type_complexity)]
pub fn execute(
    plc: &mut dyn Plc,
    chunks: &[Vec<Read>],
    between: &mut dyn FnMut(&mut dyn Plc, HashMap<String, TagResult>) -> Result<(), String>,
) -> Result<(HashMap<String, TagResult>, Vec<String>, usize), String> {
    let mut out = HashMap::new();
    let mut retry: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    let mut services = 0;
    for (n, chunk) in chunks.iter().enumerate() {
        let names: Vec<&str> = chunk.iter().map(|r| r.name.as_str()).collect();
        let results = if names.is_empty() {
            Vec::new()
        } else {
            plc.read(&names)?
        };
        services += names.len();
        let mut part = HashMap::new();
        for (read, result) in chunk.iter().zip(results) {
            if let [(tag, None)] = read.members.as_slice() {
                part.insert(tag.clone(), result);
                continue;
            }
            if result.error.is_some() {
                failed.push(read.name.clone());
                retry.extend(read.members.iter().map(|(t, _)| t.clone()));
                continue;
            }
            for (tag, path) in &read.members {
                let Some(path) = path else {
                    part.insert(tag.clone(), result.clone());
                    continue;
                };
                match result.value.as_ref().and_then(|v| dig(v, path)) {
                    Some(value) => {
                        let sliced = TagResult {
                            tag: tag.clone(),
                            value: Some(value),
                            data_type: None,
                            error: None,
                        };
                        part.insert(tag.clone(), sliced);
                    }
                    None => {
                        if !failed.contains(&read.name) {
                            failed.push(read.name.clone());
                        }
                        retry.push(tag.clone());
                    }
                }
            }
        }
        if n + 1 < chunks.len() {
            between(&mut *plc, part)?;
        } else {
            out.extend(part);
        }
    }
    if !retry.is_empty() {
        let names: Vec<&str> = retry.iter().map(String::as_str).collect();
        let results = plc.read(&names)?;
        out.extend(retry.iter().cloned().zip(results));
    }
    Ok((out, failed, services + retry.len()))
}

#[cfg(test)]
mod tests {
    //! Ports of ciplink-tagserver's tests/test_planner.py, on the same fake controller (crate::testing, its
    //! conftest.py).

    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use ciplink::{ErrorKind, TagError};

    use super::*;
    use crate::plc::TypeDef;
    use crate::testing::{Fake, atomic, plant, st, station, strct, udt};

    // -------------------------------------------------------------------------------------------- controller

    fn dints(size: u64) -> TypeDef {
        udt(
            size,
            vec![("A", atomic("DINT", &[])), ("B", atomic("DINT", &[]))],
            None,
        )
    }

    /// conftest.py's plant plus the arrays and the Tank struct of test_planner.py, and these tags and types.
    fn fake_with(tags: Vec<(&str, Node)>, types: Vec<(&str, TypeDef)>) -> Fake {
        let fake = Fake::default();
        {
            let mut f = fake.lock();
            plant(&mut f);
            let real = || atomic("REAL", &[]);
            let tank = vec![
                ("Level", real()),
                ("Temp", real()),
                ("Valve", atomic("BOOL", &[])),
            ];
            let more_types = [("Tank", udt(12, tank, None))].into_iter().chain(types);
            for (name, t) in more_types {
                f.types.insert(name.to_owned(), t);
            }
            let more_tags = [
                ("Trend", atomic("REAL", &[16])),
                ("Long", atomic("REAL", &[1000])),
                ("BoolArr", atomic("DWORD", &[32])), // ciplink's BOOL[32]
                ("Tank", strct("Tank", 12, &[4])),
                ("Grid", atomic("DINT", &[4, 4])),
            ];
            for (name, node) in more_tags.into_iter().chain(tags) {
                f.tags.insert(name.to_owned(), node);
            }
            let b = Value::Bool;
            let tank = |i: i32| {
                st(vec![
                    ("Level", Value::Real(i as f32 * 10.0)),
                    ("Temp", Value::Real(20.0 + i as f32)),
                    ("Valve", b(i % 2 == 0)),
                ])
            };
            let trend = (0..16).map(|i| Value::Real(i as f32 / 2.0));
            f.set("Trend", Value::Array(trend.collect()));
            f.set(
                "Long",
                Value::Array((0..1000).map(|i| Value::Real(i as f32)).collect()),
            );
            f.set(
                "BoolArr",
                Value::Array((0..32).map(|i| b(i % 3 == 0)).collect()),
            );
            f.set("Tank", Value::Array((0..4).map(tank).collect()));
        }
        fake
    }

    fn planner_fake() -> Fake {
        fake_with(vec![], vec![])
    }

    fn catalog_with(tags: Vec<(&str, Node)>, types: Vec<(&str, TypeDef)>) -> Catalog {
        fake_with(tags, types).lock().catalog()
    }

    fn catalog() -> Catalog {
        catalog_with(vec![], vec![])
    }

    fn blob(size: u64) -> Catalog {
        catalog_with(
            vec![("Blob1", strct("Blob", size, &[]))],
            vec![("Blob", dints(size))],
        )
    }

    /// A read error the controller reports.
    fn device(message: &str) -> TagError {
        TagError::new(message, ErrorKind::Device)
    }

    // -------------------------------------------------------------------------------------------- helpers

    type Grouped = BTreeMap<String, Vec<String>>;
    type Got = HashMap<String, (Option<Value>, Option<TagError>)>;
    type Together<'a> = Option<&'a dyn Fn(&str) -> bool>;

    fn owned(tags: &[&str]) -> Vec<String> {
        tags.iter().map(|t| (*t).to_owned()).collect()
    }

    fn set(names: &[&str]) -> HashSet<String> {
        names.iter().map(|t| (*t).to_owned()).collect()
    }

    fn grouped(reads: Vec<Read>) -> Grouped {
        reads
            .into_iter()
            .map(|r| {
                let mut tags: Vec<String> = r.members.into_iter().map(|(t, _)| t).collect();
                tags.sort();
                (r.name, tags)
            })
            .collect()
    }

    /// {read name: sorted requested tags it serves}
    fn reads_with(
        c: &Catalog,
        tags: &[&str],
        whole_max: u64,
        no_group: &[&str],
        budget: usize,
        together: Together,
    ) -> Grouped {
        grouped(plan(
            &owned(tags),
            c,
            whole_max,
            &set(no_group),
            budget,
            together,
        ))
    }

    fn reads(c: &Catalog, tags: &[&str]) -> Grouped {
        reads_with(c, tags, 1500, &[], 4000, None)
    }

    fn expect(pairs: &[(&str, &[&str])]) -> Grouped {
        pairs
            .iter()
            .map(|(name, tags)| ((*name).to_owned(), owned(tags)))
            .collect()
    }

    fn plain(tags: &[&str]) -> Grouped {
        tags.iter()
            .map(|t| ((*t).to_owned(), vec![(*t).to_owned()]))
            .collect()
    }

    fn got(results: HashMap<String, TagResult>) -> Got {
        results
            .into_iter()
            .map(|(t, r)| (t, (r.value, r.error)))
            .collect()
    }

    /// What reading each tag on its own gives.
    fn direct(fake: &Fake, tags: &[&str]) -> Got {
        let results = fake.plc().read(tags).expect("read");
        got(owned(tags).into_iter().zip(results).collect())
    }

    /// Plans, chunks and executes `tags`: (results of every chunk, failed group reads, services).
    fn run(fake: &Fake, tags: &[&str], together: Together) -> (Got, Vec<String>, usize) {
        let c = fake.lock().catalog();
        let parts = chunks(
            plan(&owned(tags), &c, 1500, &set(&[]), 4000, together),
            &c,
            4000,
        );
        let mut given = HashMap::new();
        let (out, failed, services) = execute(&mut fake.plc(), &parts, &mut |_, part| {
            given.extend(part);
            Ok(())
        })
        .expect("execute");
        given.extend(out);
        (got(given), failed, services)
    }

    fn sizes(names: &[&str], c: &Catalog) -> Vec<(usize, usize)> {
        names.iter().map(|n| read_size(n, c)).collect()
    }

    // -------------------------------------------------------------------------------------------- tests

    #[test]
    fn tokenize_splits_names_and_refuses_what_is_never_grouped() {
        let toks = |name: &str| {
            tokenize(name).map(|t| t.into_iter().map(|t| (t.text, t.key)).collect::<Vec<_>>())
        };
        let n = |s: &str| Tok::Name(s.into());
        let expected = vec![
            ("Arr".into(), n("Arr")),
            ("[3]".into(), Tok::Index(3)),
            (".Status".into(), n("Status")),
            (".Ready".into(), n("Ready")),
        ];
        assert_eq!(toks("Arr[3].Status.Ready"), Some(expected));
        let expected = vec![
            ("Program:Station1.Motor".into(), n("Program:Station1.Motor")),
            (".Speed".into(), n("Speed")),
        ];
        assert_eq!(toks("Program:Station1.Motor.Speed"), Some(expected));
        assert_eq!(
            toks("M[1,2].X").expect("tokens")[1],
            ("[1,2]".into(), Tok::Multi(vec![1, 2]))
        );
        for never in ["X.Count.5", "X{3}", "X..Y", "[1]", "Program:Main", ""] {
            assert_eq!(toks(never), None, "{never}");
        }
    }

    #[test]
    fn groups_members_and_merges_child_groups_into_the_parent() {
        let c = catalog();
        assert_eq!(
            reads(&c, &["Line1.Motor.Speed", "Line1.Motor.Current", "Speed"]),
            expect(&[
                ("Line1.Motor", &["Line1.Motor.Current", "Line1.Motor.Speed"]),
                ("Speed", &["Speed"])
            ])
        );
        // Line1.Motor (40 B) first, then Line1 (200 B) takes it and two more: 4 reads -> 1
        let tags = [
            "Line1.Motor.Speed",
            "Line1.Motor.Current",
            "Line1.Ready",
            "Line1.Data[2]",
            "Speed",
        ];
        let line1: &[&str] = &[
            "Line1.Data[2]",
            "Line1.Motor.Current",
            "Line1.Motor.Speed",
            "Line1.Ready",
        ];
        assert_eq!(
            reads(&c, &tags),
            expect(&[("Line1", line1), ("Speed", &["Speed"])])
        );
        let tags = ["Line1.Motor.Speed", "Line2.Motor.Speed"]; // no common struct
        assert_eq!(reads(&c, &tags), plain(&tags));
    }

    #[test]
    fn array_elements_and_program_tags() {
        let tags = [
            "Arr[3].Motor.Speed",
            "Arr[3].Ready",
            "Arr[1].Ready",
            "Program:Station1.Motor.Speed",
            "Program:Station1.Motor.Running",
        ];
        let program: &[&str] = &[
            "Program:Station1.Motor.Running",
            "Program:Station1.Motor.Speed",
        ];
        assert_eq!(
            reads(&catalog(), &tags),
            expect(&[
                ("Arr[3]", &["Arr[3].Motor.Speed", "Arr[3].Ready"]),
                ("Program:Station1.Motor", program),
                ("Arr[1].Ready", &["Arr[1].Ready"]), // a whole array is never read for its elements
            ])
        );
    }

    #[test]
    fn whole_max_bytes_caps_the_struct_size() {
        let c = blob(300);
        let tags = ["Blob1.A", "Blob1.B"];
        assert_eq!(reads(&c, &tags), expect(&[("Blob1", &tags)]));
        assert_eq!(reads_with(&c, &tags, 299, &[], 4000, None), plain(&tags));
        let tags = ["Line1.Motor.Speed", "Line1.Ready"];
        assert_eq!(reads_with(&c, &tags, 100, &[], 4000, None), plain(&tags));
    }

    #[test]
    fn extra_reply_bytes_per_read_saved_threshold() {
        // reply: size + 10 whole vs 2 x (4 + 8) plain, so 450 extra bytes for one saved read at 464
        let tags = ["Blob1.A", "Blob1.B"];
        assert_eq!(reads(&blob(464), &tags), expect(&[("Blob1", &tags)]));
        assert_eq!(reads(&blob(465), &tags), plain(&tags));
        // a big struct is fine when it saves enough reads (Big1 is 4000 B, never with the default cap)
        assert_eq!(
            reads_with(&catalog(), &["Big1.A", "Big1.B"], 5000, &[], 4000, None).len(),
            2
        );
    }

    #[test]
    fn a_group_never_adds_a_packet() {
        let c = catalog();
        let tags = ["Line1.Motor.Speed", "Line1.Motor.Current"];
        let plain_sizes: Vec<_> = tags
            .iter()
            .map(|t| (request_size(t, &c), reply_size(c.info(t))))
            .collect();
        let group = [(
            request_size("Line1.Motor", &c),
            reply_size(c.info("Line1.Motor")),
        )];
        let plain_reply: usize = plain_sizes.iter().map(|s| s.1).sum();
        let plain_request: usize = plain_sizes.iter().map(|s| s.0).sum();
        assert!(group[0].1 > plain_reply); // the whole read is the bigger reply
        let budget = (52 + plain_reply).max(30 + plain_request) + 10; // room for the plain reads,
        assert!(52 + group[0].1 > budget); // not for the whole reply
        assert_eq!(packets(&plain_sizes, budget), 1);
        assert_eq!(packets(&group, budget), 2 + 2); // fragmented: version checks around
        assert_eq!(reads_with(&c, &tags, 1500, &[], budget, None), plain(&tags));
        assert_eq!(
            reads(&c, &tags),
            expect(&[("Line1.Motor", &[tags[1], tags[0]])])
        );
    }

    #[test]
    fn packet_estimate_packs_in_order() {
        assert_eq!(packets(&[(30, 1000); 3], 4000), 1);
        assert_eq!(packets(&[(30, 1000); 4], 4000), 2); // 52 bytes of reply overhead per packet
        assert_eq!(packets(&[(30, 5000)], 4000), 2 + 2); // fragmented, with a version check before and after
        assert_eq!(packets(&[], 4000), 0);
    }

    #[test]
    fn aois_are_read_whole_only_when_the_probe_allows() {
        let c = catalog();
        assert_eq!(reads(&c, &["Valve1.Open", "Valve1.EnableIn"]).len(), 2); // whole read refused
        let tags = ["Pump1.Run", "Pump1.Speed"];
        assert_eq!(reads(&c, &tags), expect(&[("Pump1", &tags)]));
        assert_eq!(reads(&c, &["Cell1.Mode", "Cell1.Step"]).len(), 2); // holds such an AOI
        let tags = ["Cell1.Valve.Open", "Cell1.Mode"];
        assert_eq!(reads(&c, &tags), plain(&tags));
    }

    #[test]
    fn never_grouped() {
        // Line1.Bits[3] is an element of a BOOL array: never sliced out of Line1
        let tags = [
            "Line1.Motor.Count.0",
            "Line1.Motor.Count.2",
            "Line1.Data{2}",
            "Line1.Motor.Speed",
            "Line1.Bits[3]",
            "Line1.Data",
            "Name1.LEN",
            "Name1.DATA",
            "Nope.A",
            "Nope.B",
        ];
        assert_eq!(reads(&catalog(), &tags), plain(&tags));
    }

    #[test]
    fn requested_struct_is_the_group_read() {
        let c = catalog();
        let tags = ["Line1.Motor", "Line1.Motor.Speed", "Line1.Motor.Running"];
        let mut sorted = tags;
        sorted.sort_unstable();
        assert_eq!(reads(&c, &tags), expect(&[("Line1.Motor", &sorted)]));
        // also when it is too big to be chosen otherwise
        assert_eq!(
            reads(&c, &["Big1", "Big1.A"]),
            expect(&[("Big1", &["Big1", "Big1.A"])])
        );
        // and it joins a bigger group when there is one anyway
        let tags = ["Line1.Motor", "Line1.Motor.Speed", "Line1.Ready"];
        assert_eq!(reads(&c, &tags), expect(&[("Line1", &tags)]));
    }

    #[test]
    fn sliced_values_are_what_member_reads_give() {
        let fake = planner_fake();
        let tags = [
            "Line1.Motor.Speed",
            "line1.motor.current",
            "Line1.Ready",
            "Line1.Data[2]",
            "Arr[3].Motor.Speed",
            "Arr[3].Data[0]",
            "Program:Station1.Motor.Speed",
            "Program:Station1.Motor.Count",
            "Line2.Motor",
            "Line2.Motor.Running",
            "Pump1.Speed",
            "Pump1.Run",
            "Speed",
            "Count.1",
            "Nope",
        ];
        let (got, failed, services) = run(&fake, &tags, None);
        assert_eq!(got, direct(&fake, &tags));
        assert!(failed.is_empty());
        // Line1, Arr[3], Program:Station1.Motor, Line2.Motor, Pump1, Speed, Count.1, Nope
        assert_eq!(services, 8);
    }

    #[test]
    fn group_error_falls_back_to_member_reads() {
        let fake = planner_fake();
        fake.lock()
            .errors
            .insert("Line1.Motor".into(), device("General error"));
        let tags = ["Line1.Motor.Speed", "Line1.Motor.Current", "Speed"];
        let (got, failed, services) = run(&fake, &tags, None);
        assert_eq!(
            fake.lock().reads[1],
            owned(&["Line1.Motor.Speed", "Line1.Motor.Current"])
        );
        assert_eq!(got, direct(&fake, &tags));
        assert_eq!((failed, services), (owned(&["Line1.Motor"]), 4));
        // once known bad, it isn't read whole again; the next struct up still can be
        let c = catalog();
        assert_eq!(
            reads_with(&c, &tags, 1500, &["line1.motor"], 4000, None),
            expect(&[
                ("Line1", &["Line1.Motor.Current", "Line1.Motor.Speed"]),
                ("Speed", &["Speed"])
            ])
        );
        assert_eq!(
            reads_with(&c, &tags, 1500, &["line1.motor", "line1"], 4000, None),
            plain(&tags)
        );
    }

    #[test]
    fn slice_failure_falls_back() {
        let fake = planner_fake();
        if let Some(Value::Struct(line1)) = fake.lock().values.get_mut("Line1") {
            line1.insert("Motor".into(), Value::DInt(5)); // the whole read no longer holds the member
        }
        fake.lock()
            .values
            .insert("Line1.Motor.Speed".into(), Value::Real(1.0));
        fake.lock()
            .values
            .insert("Line1.Motor.Current".into(), Value::Real(2.0));
        let (got, failed, _) = run(
            &fake,
            &["Line1.Motor.Speed", "Line1.Ready", "Line1.Motor.Current"],
            None,
        );
        assert_eq!(got["Line1.Motor.Speed"], (Some(Value::Real(1.0)), None));
        assert_eq!(got["Line1.Motor.Current"], (Some(Value::Real(2.0)), None));
        assert_eq!(failed, owned(&["Line1"]));
    }

    #[test]
    fn array_runs() {
        let bit_strings = vec![
            ("Words", atomic("WORD", &[10])),
            ("Bytes", atomic("BYTE", &[10])),
        ];
        let c = catalog_with(bit_strings, vec![]);
        assert_eq!(
            reads(&c, &["Trend[3]", "Trend[4]", "Trend[7]", "Speed"]),
            expect(&[
                ("Trend[3]{5}", &["Trend[3]", "Trend[4]", "Trend[7]"]),
                ("Speed", &["Speed"])
            ])
        );
        // a member array: the run is cheaper than the whole struct
        assert_eq!(
            reads(
                &c,
                &[
                    "Line1.Data[0]",
                    "Line1.Data[3]",
                    "Arr[2].Data[1]",
                    "Arr[2].Data[2]"
                ]
            ),
            expect(&[
                ("Line1.Data[0]{4}", &["Line1.Data[0]", "Line1.Data[3]"]),
                ("Arr[2].Data[1]{2}", &["Arr[2].Data[1]", "Arr[2].Data[2]"]),
            ])
        );
        // never runs: BOOL bits, bit string elements (new in the Rust port), struct elements, members of
        // elements, 2-D, whole arrays, a single element
        let never: [&[&str]; 9] = [
            &["BoolArr[1]", "BoolArr[2]"],
            &["Line1.Bits[0]", "Line1.Bits[1]"],
            &["Words[1]", "Words[2]"],
            &["Bytes[1]", "Bytes[2]"],
            &["Tank[1].Level", "Tank[2].Level"],
            &["Grid[1,1]", "Grid[1,2]"],
            &["Trend", "Trend[1]"],
            &["Trend[5]", "Speed"],
            &["Arr[1]", "Arr[2]"],
        ];
        for tags in never {
            assert_eq!(reads(&c, tags), plain(tags), "{tags:?}");
        }
        // a run that failed is not used again, nor is anything of a failed array
        let tags = ["Trend[3]", "Trend[4]"];
        assert_eq!(
            reads_with(&c, &tags, 1500, &["trend[3]{2}"], 4000, None).len(),
            2
        );
        assert_eq!(reads_with(&c, &tags, 1500, &["trend"], 4000, None).len(), 2);
    }

    #[test]
    fn array_run_cost_rule() {
        let c = catalog();
        // REAL: (last + 1) * 4 + 8 reply bytes vs 2 x 12 plain: 440 extra bytes for one saved read at 113
        for (last, grouped) in [(113, true), (114, false)] {
            let last_tag = format!("Long[{last}]");
            let tags = ["Long[0]", last_tag.as_str()];
            let run = BTreeMap::from([(format!("Long[0]{{{}}}", last + 1), owned(&tags))]);
            assert_eq!(reads(&c, &tags) == run, grouped, "{last}");
        }
        // far apart elements make separate runs
        assert_eq!(
            reads(&c, &["Long[0]", "Long[1]", "Long[500]", "Long[502]"]),
            expect(&[
                ("Long[0]{2}", &["Long[0]", "Long[1]"]),
                ("Long[500]{3}", &["Long[500]", "Long[502]"])
            ])
        );
    }

    #[test]
    fn array_run_never_adds_a_packet() {
        let c = catalog();
        let tags = ["Trend[0]", "Trend[15]"];
        let plain_sizes = sizes(&tags, &c);
        let whole = sizes(&["Trend[0]{16}"], &c);
        assert_eq!((whole[0].1, plain_sizes[0].1), (16 * 4 + 8, 12));
        assert_eq!(
            (packets(&plain_sizes, 100), packets(&whole, 100)),
            (1, 2 + 2)
        );
        assert_eq!(reads_with(&c, &tags, 1500, &[], 100, None), plain(&tags));
        assert_eq!(reads(&c, &tags), expect(&[("Trend[0]{16}", &tags)]));
    }

    #[test]
    fn array_run_values_are_sliced() {
        let fake = planner_fake();
        let tags = [
            "Trend[3]",
            "Trend[4]",
            "Trend[7]",
            "Line1.Data[0]",
            "Line1.Data[3]",
            "Line1.Ready",
            "Speed",
        ];
        let (got, failed, services) = run(&fake, &tags, None);
        assert_eq!(got, direct(&fake, &tags));
        assert!(failed.is_empty());
        assert_eq!(got["Trend[7]"], (Some(Value::Real(3.5)), None));
        assert_eq!(services, 3); // Trend run, Line1 (it took the Data run), Speed
        // the run now reads past the end: its members are read one by one
        fake.lock().values.insert(
            "Trend".into(),
            Value::Array(vec![Value::Real(1.0), Value::Real(2.0)]),
        );
        let (got, failed, _) = run(&fake, &["Trend[0]", "Trend[1]", "Trend[3]"], None);
        assert_eq!(failed, owned(&["Trend[0]{4}"]));
        assert_eq!(got["Trend[1]"], (Some(Value::Real(2.0)), None));
        assert_eq!(
            got["Trend[3]"].1.as_ref().map(|e| e.kind),
            Some(ErrorKind::NotFound)
        );
    }

    #[test]
    fn together_reads_a_struct_whole() {
        let c = catalog();
        let all = |_: &str| true;
        let line1 = |p: &str| p == "Line1";
        let tags = ["Line1.Motor.Speed", "Line1.Ready"];
        assert_eq!(reads_with(&c, &tags, 100, &[], 4000, None), plain(&tags));
        assert_eq!(
            reads_with(&c, &tags, 100, &[], 4000, Some(&line1)),
            expect(&[("Line1", &tags)])
        );
        // regardless of cost; outermost first; never for one tag or a struct over one packet
        let tags = ["Blob1.A", "Blob1.B"];
        assert_eq!(
            reads_with(&blob(3000), &tags, 1500, &[], 4000, Some(&all)),
            expect(&[("Blob1", &tags)])
        );
        let tags = ["Line1.Motor.Speed", "Line1.Motor.Current", "Line1.Ready"];
        assert_eq!(
            reads_with(&c, &tags, 1500, &[], 4000, Some(&all)),
            expect(&[(
                "Line1",
                &["Line1.Motor.Current", "Line1.Motor.Speed", "Line1.Ready"]
            )])
        );
        let two = ["Line1.Motor.Speed", "Speed"];
        assert_eq!(
            reads_with(&c, &two, 1500, &[], 4000, Some(&all)),
            plain(&two)
        );
        let big = ["Big1.A", "Big1.B"];
        assert_eq!(
            reads_with(&c, &big, 1500, &[], 4000, Some(&all)),
            plain(&big)
        );
        let seen = RefCell::new(Vec::new());
        let record = |p: &str| {
            seen.borrow_mut().push(p.to_owned());
            false
        };
        reads_with(
            &c,
            &["Arr[1].Motor.Speed", "Arr[1].Motor.Count"],
            1500,
            &[],
            4000,
            Some(&record),
        );
        assert_eq!(seen.into_inner(), owned(&["Arr[1]", "Arr[1].Motor"]));
        // a failed together read falls back to its members like any group
        let fake = planner_fake();
        fake.lock()
            .errors
            .insert("Line1".into(), device("General error"));
        let (got, failed, _) = run(&fake, &tags, Some(&line1));
        assert_eq!(failed, owned(&["Line1"]));
        assert_eq!(got, direct(&fake, &tags));
    }

    #[test]
    fn chunks_are_one_packet_each() {
        let c = catalog();
        let mut tags = owned(&["Line1.Motor.Speed", "Line2.Motor.Speed"]);
        tags.extend((0..16).step_by(5).map(|i| format!("Trend[{i}]")));
        tags.extend((0..5).map(|i| format!("Arr[{i}].Ready")));
        tags.extend(owned(&["Speed", "Count", "Name1", "Big1", "Flags"]));
        let budget = 200;
        let planned = plan(&tags, &c, 1500, &set(&[]), budget, None);
        let parts = chunks(planned.clone(), &c, budget);
        let mut flat: Vec<Read> = parts.iter().flatten().cloned().collect();
        let mut sorted = planned;
        flat.sort();
        sorted.sort();
        assert_eq!(flat, sorted);
        assert_eq!(parts.len(), 3);
        // as ciplink: the fragmented read after the others
        let big1 = Read {
            name: "Big1".into(),
            members: vec![("Big1".into(), None)],
        };
        assert_eq!(parts[2], vec![big1]);
        let part_sizes: Vec<Vec<(usize, usize)>> = parts
            .iter()
            .map(|part| part.iter().map(|r| read_size(&r.name, &c)).collect())
            .collect();
        let big = packets(&sizes(&["Big1"], &c), budget); // fragmented: alone, several packets
        let all: Vec<(usize, usize)> = part_sizes.iter().flatten().copied().collect();
        assert!(big > 1);
        assert_eq!(parts.len(), packets(&all, budget) - big + 1);
        for (part, size) in parts.iter().zip(&part_sizes) {
            assert!(
                packets(size, budget) == 1 || part.iter().map(|r| r.name.as_str()).eq(["Big1"])
            );
        }
        assert!(chunks(Vec::new(), &c, PACKET_BYTES).is_empty());
    }

    #[test]
    fn a_fragmented_read_does_not_split_the_reads_around_it() {
        let sizes = [(30, 100), (30, 5000), (30, 100)];
        assert_eq!(packets(&sizes, 4000), 5); // one packet for both small reads
        assert_eq!(pack(&sizes, 4000).0, vec![vec![0, 2], vec![1]]);
    }

    #[test]
    fn read_size_of_ranges() {
        let c = catalog_with(vec![("Bits", atomic("DWORD", &[128]))], vec![]); // ciplink's BOOL[128]
        let station = reply_size(c.info("Arr")); // structure_size + 10
        assert_eq!(read_size("Arr{4}", &c).1, 4 * (station - 10) + 10);
        assert_eq!(read_size("Bits{64}", &c).1, 2 * 4 + 8);
        assert_eq!(read_size("Trend[2]{3}", &c).1, 3 * 4 + 8);
    }

    #[test]
    fn between_runs_after_each_chunk_but_the_last() {
        let fake = planner_fake();
        let c = fake.lock().catalog();
        let tags = [
            "Line1.Motor.Speed",
            "Line1.Motor.Current",
            "Speed",
            "Count",
            "Trend[1]",
            "Trend[2]",
            "Flags",
            "Name1",
        ];
        let planned = plan(&owned(&tags), &c, 1500, &set(&[]), 100, None);
        let count = planned.len();
        let parts = chunks(planned, &c, 100);
        assert!(parts.len() >= 3);
        let log = fake.clone();
        let mut given = HashMap::new();
        let (out, failed, services) = execute(&mut fake.plc(), &parts, &mut |_, part| {
            let mut names: Vec<String> = part.keys().cloned().collect();
            names.sort();
            log.lock().events.push(("between".into(), names));
            given.extend(part);
            Ok(())
        })
        .expect("execute");
        let mut expected = Vec::new();
        for (i, part) in parts.iter().enumerate() {
            expected.push((
                "read".to_owned(),
                part.iter().map(|r| r.name.clone()).collect(),
            ));
            if i + 1 < parts.len() {
                let mut names: Vec<String> = part
                    .iter()
                    .flat_map(|r| r.members.iter().map(|(t, _)| t.clone()))
                    .collect();
                names.sort();
                expected.push(("between".to_owned(), names));
            }
        }
        assert_eq!(fake.lock().events, expected);
        assert!(out.keys().all(|t| !given.contains_key(t)));
        given.extend(out);
        assert_eq!(given.keys().cloned().collect::<HashSet<_>>(), set(&tags));
        assert_eq!(got(given), direct(&fake, &tags));
        assert_eq!((services, failed.len()), (count, 0));
    }

    #[test]
    fn failed_group_is_read_after_the_last_chunk() {
        let fake = planner_fake();
        let c = fake.lock().catalog();
        fake.lock()
            .errors
            .insert("Line1.Motor".into(), device("General error"));
        let tags = [
            "Line1.Motor.Speed",
            "Line1.Motor.Current",
            "Speed",
            "Count",
            "Flags",
            "Name1",
        ];
        let parts = chunks(plan(&owned(&tags), &c, 1500, &set(&[]), 150, None), &c, 150);
        assert!(parts.len() >= 2 && parts[0][0].name == "Line1.Motor");
        let mut given = HashMap::new();
        let (out, failed, _) = execute(&mut fake.plc(), &parts, &mut |_, part| {
            given.extend(part);
            Ok(())
        })
        .expect("execute");
        let sent = fake.lock().reads.clone();
        assert_eq!(sent.len(), parts.len() + 1);
        assert_eq!(
            sent.last(),
            Some(&owned(&["Line1.Motor.Speed", "Line1.Motor.Current"]))
        );
        assert_eq!(failed, owned(&["Line1.Motor"]));
        assert!(out.contains_key("Line1.Motor.Speed") && !given.contains_key("Line1.Motor.Speed"));
        given.extend(out);
        assert_eq!(got(given), direct(&fake, &tags));
    }

    #[test]
    fn execute_takes_a_plain_plan_or_nothing() {
        let fake = planner_fake();
        let c = fake.lock().catalog();
        let planned = plan(
            &owned(&["Speed", "Count"]),
            &c,
            1500,
            &set(&[]),
            PACKET_BYTES,
            None,
        );
        let mut never =
            |_: &mut dyn Plc, _| -> Result<(), String> { panic!("one chunk: no between") };
        let (out, failed, services) =
            execute(&mut fake.plc(), &[planned], &mut never).expect("execute");
        let values: HashMap<String, Option<Value>> =
            out.into_iter().map(|(t, r)| (t, r.value)).collect();
        let expected = HashMap::from([
            ("Speed".to_owned(), Some(Value::LReal(3.5))),
            ("Count".to_owned(), Some(Value::DInt(9))),
        ]);
        assert_eq!(values, expected);
        assert_eq!((failed.len(), services), (0, 2));
        let (out, failed, services) = execute(&mut fake.plc(), &[], &mut never).expect("execute");
        assert!(out.is_empty() && failed.is_empty() && services == 0);
    }

    #[test]
    fn execute_passes_on_a_lost_connection() {
        let fake = planner_fake();
        let parts = vec![vec![Read {
            name: "Speed".into(),
            members: vec![("Speed".into(), None)],
        }]];
        fake.lock().fail = true;
        let result = execute(&mut fake.plc(), &parts, &mut |_, _| Ok(()));
        assert_eq!(result, Err("fake: connection lost".into()));
    }

    #[test]
    fn request_size_follows_the_instance_id_and_assumes_16_bits() {
        let tag = |id| Node {
            instance_id: Some(id),
            ..atomic("DINT", &[])
        };
        let tags = [("small", tag(5)), ("mid", tag(300)), ("big", tag(70000))];
        let tags = tags.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
        let c = Catalog::new(serde_json::Value::Null, tags, IndexMap::new());
        let got: Vec<usize> = ["small", "mid", "big"]
            .iter()
            .map(|n| request_size(&format!("{n}.Level"), &c))
            .collect();
        assert_eq!(got, vec![18, 20, 22]);
        assert_eq!(request_size("Motor7.Level", &c), 20); // unknown: 16 bits
    }

    #[test]
    fn a_run_that_turns_fragmented_is_not_taken_for_free() {
        let tags = IndexMap::from([("Trend".to_owned(), atomic("REAL", &[2000]))]);
        let c = Catalog::new(serde_json::Value::Null, tags, IndexMap::new());
        let tags: Vec<String> = (0..1000)
            .step_by(2)
            .map(|i| format!("Trend[{i}]"))
            .collect();
        // ciplink sends it as check, 2 fragments, check: more than the 2 packets of plain reads
        assert_eq!(packets(&sizes(&["Trend[0]{999}"], &c), 4000), 2 + 2);
        assert_eq!(
            plan(&tags, &c, 1500, &set(&[]), 4000, None).len(),
            tags.len()
        );
    }

    /// Plans of many tag sets, budgets and options as text, one line per read: what the planner gave when this
    /// test was written. `UPDATE_GOLDEN=1` writes the file again (only for an intended change of the plans).
    #[test]
    fn plans_match_the_golden_file() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/planner_golden.txt");
        let c = catalog_with(
            vec![
                ("Words", atomic("WORD", &[10])),
                ("Blob1", strct("Blob", 464, &[])),
            ],
            vec![("Blob", dints(464))],
        );
        let mut every: Vec<String> = Vec::new();
        for base in ["Line1", "Line2", "Arr[0]", "Arr[3]", "Program:Station1"] {
            every.push(format!("{base}.Motor.Speed"));
            every.push(format!("{base}.Motor.Current"));
            every.push(format!("{base}.Motor.Count"));
            every.push(format!("{base}.Ready"));
            every.push(format!("{base}.Data[1]"));
            every.push(format!("{base}.Data[3]"));
            every.push(format!("{base}.Motor"));
        }
        every.extend((0..16).step_by(3).map(|i| format!("Trend[{i}]")));
        every.extend((0..1000).step_by(97).map(|i| format!("Long[{i}]")));
        every.extend(owned(&[
            "Speed",
            "Count",
            "Flags",
            "Name1",
            "Big1",
            "Big1.A",
            "Big1.B",
            "Valve1.Open",
            "Pump1.Run",
            "Pump1.Speed",
            "Cell1.Mode",
            "Cell1.Step",
            "Cell1.Valve.Open",
            "Tank[1].Level",
            "Tank[2].Temp",
            "Grid[1,1]",
            "Grid[1,2]",
            "BoolArr[3]",
            "Words[1]",
            "Words[2]",
            "Blob1.A",
            "Blob1.B",
            "Count.1",
            "Line1.Data{2}",
            "Nope.A",
            "Nope.B",
            "X..Y",
            "Line1.Bits[3]",
        ]));
        let sets: Vec<Vec<String>> = vec![
            every.clone(),
            every.iter().step_by(2).cloned().collect(),
            every.iter().skip(1).step_by(3).cloned().collect(),
            every.iter().rev().cloned().collect(),
            every
                .iter()
                .filter(|t| t.starts_with("Line1"))
                .cloned()
                .collect(),
            every
                .iter()
                .filter(|t| t.starts_with("Arr"))
                .cloned()
                .collect(),
            every.iter().filter(|t| t.contains('[')).cloned().collect(),
        ];
        let some = |p: &str| p.starts_with("Line") || p == "Arr[3]";
        let all = |_: &str| true;
        let options: [(u64, &[&str], usize, Together); 7] = [
            (1500, &[], 4000, None),
            (100, &[], 4000, None),
            (5000, &[], 4000, None),
            (1500, &["line1.motor", "trend"], 4000, None),
            (1500, &[], 500, None),
            (1500, &[], 4000, Some(&some)),
            (300, &[], 2000, Some(&all)),
        ];
        let mut text = String::new();
        for (s, tags) in sets.iter().enumerate() {
            for (o, (whole_max, no_group, budget, together)) in options.iter().enumerate() {
                text.push_str(&format!("# set {s} options {o}\n"));
                let reads = plan(tags, &c, *whole_max, &set(no_group), *budget, *together);
                for (n, part) in chunks(reads, &c, *budget).iter().enumerate() {
                    for read in part {
                        text.push_str(&format!("{n} {} {:?}\n", read.name, read.members));
                    }
                }
            }
        }
        if std::env::var_os("UPDATE_GOLDEN").is_some() {
            std::fs::write(&path, &text).expect("write the golden file");
        }
        let golden = std::fs::read_to_string(&path).expect("golden file");
        assert!(
            golden.replace("\r\n", "\n") == text,
            "plans differ from {}",
            path.display()
        );
    }

    #[test]
    fn dig_slices_members_ignoring_case_and_elements() {
        let value = station(1);
        let path = [Key::Member("motor".into()), Key::Member("SPEED".into())];
        assert_eq!(dig(&value, &path), Some(Value::LReal(1.5)));
        assert_eq!(
            dig(&value, &[Key::Member("Data".into()), Key::Index(3)]),
            Some(Value::DInt(4))
        );
        assert_eq!(
            dig(&value, &[Key::Member("Data".into()), Key::Index(4)]),
            None
        );
        assert_eq!(dig(&value, &[Key::Index(0)]), None); // not an array
        assert_eq!(dig(&Value::DInt(5), &[Key::Member("Speed".into())]), None); // not a struct
        assert_eq!(dig(&value, &[]), Some(value.clone()));
    }
}
