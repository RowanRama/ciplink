//! The AOI probe: which members of each AOI data type a controller lets clients read.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use indexmap::IndexMap;

use crate::Result;
use crate::epath::tag_request_path;
use crate::logix::driver::{AOI_REFUSED, AoiProbe, Logix, Packet, Request};
use crate::logix::types::{DataType, PyObj, TagDef, TagInfo, TypeRef, is_aoi, read_reply_size};
use crate::packets::{self, Reply};

impl Logix {
    // -------------------------------------------------------------------------------------------- AOI probe

    /// True if the AOI template was probed at its current structure makeup.
    pub(super) fn aoi_probed(&self, id: u16) -> bool {
        match (self.cache.aois.get(&id), self.cache.structs.get(&id)) {
            (Some((makeup, _)), Some(current)) => makeup == current,
            _ => false,
        }
    }

    /// The probe of an AOI data type, None if not an AOI or not probed.
    #[allow(dead_code)] // for the read/write engine (logix/rw.rs)
    pub(crate) fn aoi_probe(&self, data_type: &DataType) -> Option<&AoiProbe> {
        self.aoi_applied.get(data_type)
    }

    /// The probe of a tag's or member's data type (Python's `_aoi_probe`).
    #[allow(dead_code)] // for the read/write engine (logix/rw.rs)
    pub(crate) fn aoi_probe_of(&self, info: TagInfo<'_>) -> Option<&AoiProbe> {
        match info.data_type() {
            TypeRef::Struct(dt) => self.aoi_probe(dt),
            TypeRef::Atomic(_) => None,
        }
    }

    /// Finds which members of each AOI data type are readable: for each AOI type not probed at its current
    /// makeup, one instance reachable from `tags` is read whole and member by member (Read Tag only, in
    /// multi-service packets). 0x04 and 0x0F refuse a read, any other reply (or none) leaves it readable.
    pub(crate) fn probe_aois(&mut self, tags: &[TagDef]) -> Result<()> {
        let mut wanted: IndexMap<Option<String>, u16> = IndexMap::new();
        for (&id, dt) in &self.cache.udts {
            if is_aoi(dt) && !self.aoi_probed(id) {
                wanted.insert(dt.name.clone(), id);
            }
        }
        let instances = if wanted.is_empty() {
            IndexMap::new()
        } else {
            aoi_instances(tags, &wanted)
        };
        let use_ids = self.use_instance_ids;
        let mut names: Vec<(Option<String>, Option<String>)> = Vec::new(); // (AOI, member or None)
        let mut sized = Vec::new();
        for (name, (path, base_id)) in &instances {
            let Some(dt) = wanted
                .get(name)
                .and_then(|id| self.cache.udts.get(id))
                .cloned()
            else {
                continue;
            };
            let whole = dt.template.structure_size as usize + 10;
            let mut reads: Vec<(Option<String>, String, usize)> = vec![(None, path.clone(), whole)];
            for member in &dt.attributes {
                let Some(info) = dt.internal_tags.get(member) else {
                    continue;
                };
                let size = read_reply_size(TagInfo::Member(info), 1)?;
                reads.push((Some(member.clone()), format!("{path}.{member}"), size));
            }
            for (member, tag, size) in reads {
                let request_path = tag_request_path(&tag, Some(*base_id), use_ids)?;
                let message = packets::read_tag_message(&request_path, 1);
                let request = Request::new(&mut self.conn, message, names.len());
                names.push((name.clone(), member));
                sized.push((request, size));
            }
        }
        // smallest replies first so they share packets, a whole AOI too big for one is sent alone
        sized.sort_by_key(|(_, size)| *size);
        let packets = self.pack_multi_requests(sized, false);
        let mut refused = vec![false; names.len()];
        for packet in &packets {
            let (reply, replies) = self.send_packet(packet)?;
            let pairs: Vec<(&Request<usize>, &Reply)> = match packet {
                Packet::Single(r) => vec![(r, &reply)],
                Packet::Multi { requests, .. } => requests.iter().zip(&replies).collect(),
            };
            for (request, reply) in pairs {
                let is_refused = reply
                    .service_status
                    .is_some_and(|s| AOI_REFUSED.contains(&s));
                if let (Some(index), true) = (request.key, is_refused)
                    && let Some(flag) = refused.get_mut(index)
                {
                    *flag = true;
                }
            }
        }
        let mut probes: IndexMap<Option<String>, AoiProbe> = instances
            .keys()
            .map(|name| {
                (
                    name.clone(),
                    AoiProbe {
                        whole_read: true,
                        ..AoiProbe::default()
                    },
                )
            })
            .collect();
        for ((name, member), refused) in names.iter().zip(refused) {
            let Some(probe) = probes.get_mut(name) else {
                continue;
            };
            match member {
                None => probe.whole_read = !refused,
                Some(m) if refused => probe.refused.push(m.clone()),
                Some(m) => probe.readable.push(m.clone()),
            }
        }
        for (name, probe) in &probes {
            let Some(&id) = wanted.get(name) else {
                continue;
            };
            if let Some(makeup) = self.cache.structs.get(&id) {
                self.cache.aois.insert(id, (*makeup, probe.clone()));
            }
        }
        if !probes.is_empty() {
            log::info!(
                "Probed the member access of {} AOI types in {} packets",
                probes.len(),
                packets.len()
            );
        }
        // on the data type objects of this upload: tags kept from an earlier one keep theirs
        let applied: Vec<(Arc<DataType>, AoiProbe)> = self
            .cache
            .udts
            .iter()
            .filter(|(id, _)| self.aoi_probed(**id))
            .filter_map(|(id, dt)| {
                self.cache
                    .aois
                    .get(id)
                    .map(|(_, probe)| (Arc::clone(dt), probe.clone()))
            })
            .collect();
        for (dt, probe) in applied {
            self.aoi_applied.set(&dt, probe);
        }
        self.prune_probes();
        self.definitions_changed();
        Ok(())
    }

    /// Forgets the AOI probes of data types no longer reachable from the tags, the data types or the template
    /// cache (a data type parsed again is a new object, with no probe until probed).
    pub(super) fn prune_probes(&mut self) {
        let mut reachable = BTreeSet::new();
        let roots = self
            .tags
            .values()
            .filter_map(|tag| match &tag.data_type {
                TypeRef::Struct(dt) => Some(dt),
                TypeRef::Atomic(_) => None,
            })
            .chain(self.data_types.values())
            .chain(self.cache.udts.values());
        for dt in roots {
            AppliedProbes::mark_reachable(dt, &mut reachable);
        }
        self.aoi_applied.retain(&reachable);
    }
}

/// {AOI name: (tag path, base tag instance id)} of an instance of each wanted AOI type in `tags`: a tag of that
/// type, else element 0 of an array tag of it, else a member of a struct tag (not through an AOI: its struct
/// members are locals); the first one found in `tags` order.
fn aoi_instances(
    tags: &[TagDef],
    wanted: &IndexMap<Option<String>, u16>,
) -> IndexMap<Option<String>, (String, u32)> {
    type Found = IndexMap<Option<String>, String>;
    fn members(dt: &DataType, memo: &mut HashMap<Option<String>, Found>) -> Found {
        if let Some(found) = memo.get(&dt.name) {
            return found.clone();
        }
        memo.insert(dt.name.clone(), Found::new()); // a template nesting itself finds nothing more
        let mut found = Found::new();
        for attr in &dt.attributes {
            let Some(info) = dt.internal_tags.get(attr) else {
                continue;
            };
            let TypeRef::Struct(member_type) = &info.data_type else {
                continue;
            };
            let path = if info.array.is_some_and(|n| n > 0) {
                format!(".{attr}[0]")
            } else {
                format!(".{attr}")
            };
            if is_aoi(member_type) {
                found.entry(member_type.name.clone()).or_insert(path);
            } else {
                for (name, sub_path) in members(member_type, memo) {
                    found
                        .entry(name)
                        .or_insert_with(|| format!("{path}{sub_path}"));
                }
            }
        }
        memo.insert(dt.name.clone(), found.clone());
        found
    }

    let mut memo = HashMap::new();
    let mut best: IndexMap<Option<String>, (u8, String, u32)> = IndexMap::new();
    for tag in tags {
        let TypeRef::Struct(dt) = &tag.data_type else {
            continue;
        };
        if tag.external_access == "None" {
            continue;
        }
        let mut path = tag.tag_name.clone();
        if tag.dim > 0 {
            path.push('[');
            path.push_str(&vec!["0"; usize::from(tag.dim)].join(","));
            path.push(']');
        }
        let found: Vec<(Option<String>, u8, String)> = if is_aoi(dt) {
            vec![(dt.name.clone(), u8::from(tag.dim > 0), path)]
        } else {
            members(dt, &mut memo)
                .into_iter()
                .map(|(name, sub)| (name, 2, format!("{path}{sub}")))
                .collect()
        };
        for (name, rank, tag_path) in found {
            let better = best.get(&name).is_none_or(|(r, _, _)| rank < *r);
            if wanted.contains_key(&name) && better {
                best.insert(name, (rank, tag_path, tag.instance_id));
            }
        }
    }
    best.into_iter()
        .map(|(name, (_, path, id))| (name, (path, id)))
        .collect()
}

/// AOI probes applied to data type objects, as Python sets `data_type['aoi']` on one dict: a data type parsed
/// again (a new object) has none until probed, tags kept from an earlier upload keep their types' probes, and
/// tags shared with another connection bring theirs. Keyed by the data type's address; each entry holds its
/// `Arc`, so the address is not reused while the entry exists.
#[derive(Clone, Debug, Default)]
pub(crate) struct AppliedProbes(pub(super) HashMap<usize, (Arc<DataType>, AoiProbe)>);

impl AppliedProbes {
    fn key(data_type: &DataType) -> usize {
        std::ptr::from_ref(data_type) as usize
    }

    /// The probe applied to this data type object.
    pub(crate) fn get(&self, data_type: &DataType) -> Option<&AoiProbe> {
        self.0.get(&Self::key(data_type)).map(|(_, probe)| probe)
    }

    pub(super) fn set(&mut self, data_type: &Arc<DataType>, probe: AoiProbe) {
        self.0
            .insert(Self::key(data_type), (Arc::clone(data_type), probe));
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    /// Adds the keys of `data_type` and of the structures nested in it to `reachable`.
    fn mark_reachable(data_type: &DataType, reachable: &mut BTreeSet<usize>) {
        if !reachable.insert(Self::key(data_type)) {
            return;
        }
        for member in data_type.internal_tags.values() {
            if let TypeRef::Struct(dt) = &member.data_type {
                Self::mark_reachable(dt, reachable);
            }
        }
    }

    /// Keeps only the probes of the data types in `reachable`, keys of live data types from
    /// [`mark_reachable`](Self::mark_reachable) (an entry holds its `Arc`, so a live data type at its key is its own).
    fn retain(&mut self, reachable: &BTreeSet<usize>) {
        self.0.retain(|key, _| reachable.contains(key));
    }

    /// The applied probes, each with its data type.
    pub(super) fn entries(&self) -> Vec<(Arc<DataType>, AoiProbe)> {
        self.0
            .values()
            .map(|(dt, probe)| (Arc::clone(dt), probe.clone()))
            .collect()
    }

    /// The probes of `data_type` and of the structures nested in it, from `self` into `out`.
    pub(super) fn copy_reachable(
        &self,
        data_type: &TypeRef,
        out: &mut AppliedProbes,
        seen: &mut BTreeSet<usize>,
    ) {
        let TypeRef::Struct(dt) = data_type else {
            return;
        };
        if !seen.insert(Self::key(dt)) {
            return;
        }
        if let Some(probe) = self.get(dt) {
            out.set(dt, probe.clone());
        }
        for member in dt.internal_tags.values() {
            self.copy_reachable(&member.data_type, out, seen);
        }
    }
}

/// Adds the probes to the data type dict `obj` of `data_type` and to those of its struct members.
pub(super) fn add_aoi(obj: &mut PyObj, data_type: &DataType, applied: &AppliedProbes) {
    let PyObj::Dict(items) = obj else {
        return;
    };
    for (key, value) in items.iter_mut() {
        let (PyObj::Str(key), PyObj::Dict(members)) = (key, value) else {
            continue;
        };
        if key != "internal_tags" {
            continue;
        }
        for (name, member) in members.iter_mut() {
            let PyObj::Str(name) = name else { continue };
            if let Some(info) = data_type.internal_tags.get(name) {
                add_aoi_under(member, &info.data_type, applied);
            }
        }
    }
    if let Some(probe) = applied.get(data_type) {
        items.push((PyObj::Str("aoi".into()), probe.to_py()));
    }
}

/// Adds the probes under the `data_type` entry of a tag or member dict `obj`.
pub(super) fn add_aoi_under(obj: &mut PyObj, data_type: &TypeRef, applied: &AppliedProbes) {
    let (TypeRef::Struct(dt), PyObj::Dict(items)) = (data_type, obj) else {
        return;
    };
    for (key, value) in items.iter_mut() {
        if matches!(key, PyObj::Str(k) if k == "data_type") {
            add_aoi(value, dt, applied);
        }
    }
}
