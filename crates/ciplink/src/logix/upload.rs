//! The tag list upload: symbol lists, structure makeups and templates, batched in multi-service packets.

use std::collections::BTreeSet;
use std::sync::Arc;

use indexmap::IndexMap;

use crate::cip::GenericMessage;
use crate::epath::{DataValue, LogicalType, LogicalValue, Segment, encode_epath};
use crate::logix::driver::{
    CachedTemplate, GET_ATTRIBUTE_LIST, GET_INSTANCE_ATTRIBUTE_LIST, Logix, READ_TAG, Request,
    SYMBOL_CLASS, TEMPLATE_CLASS, generic_error, wrap,
};
use crate::logix::types::{
    DataType, MIN_VER_EXTERNAL_ACCESS, Symbol, TagDef, TemplateMakeup, create_tag,
    nested_template_ids, parse_structure_makeup, parse_symbol_list, parse_template,
    template_read_request, user_symbols,
};
use crate::packets::{self, Reply, ReplyKind, TagTableVersion};
use crate::value::py_str_repr;
use crate::{Error, Result};

const TAG_TABLE_UPLOAD_TRIES: usize = 3;
const SYMBOL_PAGE_REPLY: usize = 1000; // reply bytes budgeted for a symbol list page, about 20 tags
const MAKEUP_REPLY: usize = 36; // offset, header, count and 4 attributes
const MAKEUP_ATTRIBUTES: [u8; 10] = [0x04, 0x00, 0x04, 0x00, 0x05, 0x00, 0x02, 0x00, 0x01, 0x00];
/// Nesting of structure templates followed before giving up (Python stops at its recursion limit).
const MAX_TEMPLATE_DEPTH: usize = 200;
/// Bytes of a member info at the start of a raw template.
const TEMPLATE_MEMBER_INFO_LEN: usize = 8;

/// Symbol lists by scope: the controller (None) or a program.
pub(super) type SymbolLists = Vec<(Option<String>, Vec<Symbol>)>;

impl Logix {
    // -------------------------------------------------------------------------------------------- tag lists

    /// `get_tag_list`; `version` (with checks) is a tag table version just read, the read before the upload.
    pub(crate) fn load_tag_list(
        &mut self,
        program: Option<&str>,
        cache: bool,
        namespace_filter: &str,
        mut version: Option<TagTableVersion>,
    ) -> Result<Vec<TagDef>> {
        let program = program.map(|p| p.strip_prefix("Program:").unwrap_or(p).to_owned());
        let checks = cache && self.version_checks();
        let mut tags = Vec::new();
        let mut settled = false;
        for attempt in 1..=TAG_TABLE_UPLOAD_TRIES {
            if !checks {
                version = None;
            } else if version.is_none() || attempt > 1 {
                version = self.read_tag_table_version()?;
                if version.is_none() {
                    return Err(Error::response(
                        "Tag table version not read, the tag list was not uploaded",
                    ));
                }
            }
            tags = self.upload_tag_list(program.as_deref(), cache, namespace_filter, version)?;
            if !checks {
                settled = true;
                break;
            }
            let after = self.read_tag_table_version()?;
            if after == version {
                settled = true;
                break;
            }
            if after.is_none() {
                self.back_off("the tag table version was not read after the upload");
                version = None; // the first read or write after the backoff loads it again
                settled = true;
                break;
            }
            log::info!("Tag table changed during upload {attempt} of {TAG_TABLE_UPLOAD_TRIES}");
        }
        if !settled {
            log::warn!("Tag table kept changing during the upload, keeping the last one");
        }
        if cache {
            let mut by_name = IndexMap::with_capacity(tags.len());
            for tag in &tags {
                by_name.insert(tag.tag_name.clone(), tag.clone());
            }
            self.tags = by_name;
            self.tags_generation += 1;
            self.definitions_changed();
            self.lazy_tag_lists.clear();
            self.tag_table_version = version;
        }
        log::info!(
            "Completed tag list upload. Uploaded {} tags.",
            self.tags.len()
        );
        Ok(tags)
    }

    fn upload_tag_list(
        &mut self,
        program: Option<&str>,
        cache: bool,
        namespace_filter: &str,
        version: Option<TagTableVersion>,
    ) -> Result<Vec<TagDef>> {
        self.cache.structs.clear(); // the raw templates are kept, their makeups are read again
        // only across online edits: a download can reorder a template's members and keep its makeup
        let read_at = version.map(|v| (v.2, v.3, v.4));
        if read_at.is_none() || read_at != self.templates_read_at {
            self.cache.templates.clear();
            self.cache.aois.clear();
        }
        self.templates_read_at = read_at;
        self.cache.udts.clear();
        let all_scopes = program.is_none() || program == Some("*");
        self.info.ensure_scope(all_scopes);

        log::info!("Starting tag list upload...");
        let startup_scope = self.startup_scope();
        if cache
            && self.args.tag_cache_file.is_some()
            && !self.args.lazy_tags
            && program == startup_scope.as_deref()
        {
            return self.tag_list_with_cache_file(program, namespace_filter, version);
        }
        let symbols = self.get_symbol_lists(program)?;
        let tags = self.isolate_scopes(&symbols, namespace_filter)?;
        if !self.args.lazy_tags {
            self.probe_aois(&tags)?;
        }
        Ok(tags)
    }

    /// Uploads the symbol list of each scope of a `get_tag_list` program as (scope, symbols): the controller
    /// (None) or a program; for `*` the controller then every program in it, their pages batched.
    pub(super) fn get_symbol_lists(&mut self, program: Option<&str>) -> Result<SymbolLists> {
        let scope = program.filter(|p| *p != "*").map(str::to_owned);
        let symbols = self.get_symbol_list(scope.as_deref())?;
        let programs: Vec<String> = if program == Some("*") {
            symbols
                .iter()
                .filter(|s| s.tag_name.starts_with("Program:"))
                .map(|s| s.tag_name.replace("Program:", ""))
                .collect()
        } else {
            Vec::new()
        };
        let mut lists = vec![(scope, symbols)];
        if program == Some("*") {
            let mut uploaded = self.get_program_symbol_lists(&programs)?;
            for p in programs {
                let list = uploaded.get(&p).cloned().unwrap_or_default();
                lists.push((Some(p.clone()), list));
            }
            uploaded.clear();
        }
        Ok(lists)
    }

    fn get_symbol_list(&mut self, program: Option<&str>) -> Result<Vec<Symbol>> {
        let name = program.unwrap_or("controller");
        log::info!("Beginning upload of {name} tags...");
        let tags = self.get_instance_attribute_list_service(program, 0)?;
        log::info!("Completed upload of {name} tags");
        Ok(tags)
    }

    /// Uploads the symbol lists of these programs: every round asks each unfinished program for its next page,
    /// several programs per multi-service packet; a program whose page is not answered in a packet (or made no
    /// progress, or was sent alone) is uploaded from that page on by itself.
    fn get_program_symbol_lists(
        &mut self,
        programs: &[String],
    ) -> Result<IndexMap<String, Vec<Symbol>>> {
        log::info!(
            "Beginning upload of the tags of {} programs...",
            programs.len()
        );
        let revision = self.revision_major();
        let mut lists: IndexMap<String, Vec<Symbol>> =
            programs.iter().map(|p| (p.clone(), Vec::new())).collect();
        let mut starts: IndexMap<String, u64> = programs.iter().map(|p| (p.clone(), 0)).collect();
        while !starts.is_empty() {
            let mut requests = Vec::with_capacity(starts.len());
            for (program, start) in &starts {
                let request = self.symbol_list_request(Some(program), *start, program.clone())?;
                requests.push((request, SYMBOL_PAGE_REPLY));
            }
            let mut next_starts: IndexMap<String, u64> = IndexMap::new();
            let mut finished: Vec<String> = Vec::new();
            for (program, reply) in self.send_batched(requests)? {
                let mut page = Vec::new();
                let next = parse_symbol_list(
                    reply.data.as_deref().unwrap_or_default(),
                    reply.service_status.unwrap_or_default(),
                    revision,
                    &mut page,
                )?;
                let start = starts.get(&program).copied().unwrap_or_default();
                let progressed = match next {
                    None => true,
                    Some(n) => !page.is_empty() && n > start,
                };
                if progressed {
                    lists.entry(program.clone()).or_default().extend(page);
                    match next {
                        Some(n) => {
                            next_starts.insert(program, n);
                        }
                        None => {
                            finished.push(program.clone());
                            next_starts.insert(program, u64::MAX);
                        }
                    }
                }
            }
            for (program, start) in &starts {
                if !next_starts.contains_key(program) {
                    let rest = self.get_instance_attribute_list_service(Some(program), *start)?;
                    lists.entry(program.clone()).or_default().extend(rest);
                }
            }
            starts = next_starts
                .into_iter()
                .filter(|(p, _)| !finished.contains(p))
                .collect();
        }
        log::info!(
            "Completed upload of the tags of {} programs",
            programs.len()
        );
        Ok(lists)
    }

    /// The request for a page of the symbol list of `program` (None for the controller) from `instance`.
    fn symbol_list_request<K>(
        &mut self,
        program: Option<&str>,
        instance: u64,
        key: K,
    ) -> Result<Request<K>> {
        let mut segments = Vec::with_capacity(3);
        if let Some(program) = program.filter(|p| !p.is_empty()) {
            let name = if program.starts_with("Program:") {
                program.to_owned()
            } else {
                format!("Program:{program}")
            };
            segments.push(Segment::Data(DataValue::Symbol(name)));
        }
        let instance = i64::try_from(instance)
            .map_err(|_| Error::data(format!("Error packing {instance} as UDINT")))?;
        segments.push(Segment::logical(
            LogicalType::ClassId,
            LogicalValue::Int(SYMBOL_CLASS),
        ));
        segments.push(Segment::logical(
            LogicalType::InstanceId,
            LogicalValue::Int(instance),
        ));
        let path = encode_epath(&segments, true, true, false)?;
        let mut attributes: Vec<u16> = vec![1, 2, 3, 5, 6, 8];
        if self.revision_major() >= MIN_VER_EXTERNAL_ACCESS {
            attributes.push(10);
        }
        let mut message = Vec::with_capacity(path.len() + 3 + 2 * attributes.len());
        message.push(GET_INSTANCE_ATTRIBUTE_LIST);
        message.extend(path);
        message.extend((attributes.len() as u16).to_le_bytes());
        for a in attributes {
            message.extend(a.to_le_bytes());
        }
        Ok(Request::new(&mut self.conn, message, key))
    }

    /// Uploads the symbol list of `program` (None for the controller) from instance `start` on, one page per
    /// request. CommErrors pass through, other failures are `ResponseError("failed to get attribute list")`.
    pub(crate) fn get_instance_attribute_list_service(
        &mut self,
        program: Option<&str>,
        start: u64,
    ) -> Result<Vec<Symbol>> {
        let revision = self.revision_major();
        let mut upload = || -> Result<Vec<Symbol>> {
            let mut last = Some(start);
            let mut tags = Vec::new();
            while let Some(instance) = last {
                log::debug!("Getting tags starting with instance {instance}");
                let request = self.symbol_list_request(program, instance, ())?;
                let raw = self
                    .conn
                    .send_connected(request.sequence, &request.message)?;
                let reply = Reply::parse(ReplyKind::SendUnitData, &raw);
                if !reply.is_valid() {
                    return Err(Error::response(format!(
                        "send_unit_data returned not valid data - {}",
                        reply.error().unwrap_or_else(|| "None".into())
                    )));
                }
                let before = tags.len();
                last = parse_symbol_list(
                    reply.data.as_deref().unwrap_or_default(),
                    reply.service_status.unwrap_or_default(),
                    revision,
                    &mut tags,
                )?;
                if last.is_some_and(|next| next <= instance) {
                    return Err(Error::response(
                        "Tag list upload did not advance the instance cursor",
                    ));
                }
                log::debug!(
                    "Uploaded {} tags, last instance: {last:?}",
                    tags.len() - before
                );
            }
            Ok(tags)
        };
        upload().map_err(|e| wrap(e, "failed to get attribute list"))
    }

    /// The user tags of each (scope, symbol list), in order, with their definitions; the structure makeups of
    /// their templates are read first, batched.
    pub(crate) fn isolate_scopes(
        &mut self,
        symbol_lists: &[(Option<String>, Vec<Symbol>)],
        namespace_filter: &str,
    ) -> Result<Vec<TagDef>> {
        let mut scope = std::mem::take(&mut self.info.scope);
        let user: Vec<(String, Symbol)> = symbol_lists
            .iter()
            .flat_map(|(program, symbols)| {
                user_symbols(&mut scope, symbols, program.as_deref(), namespace_filter)
                    .into_iter()
                    .map(|(name, symbol)| (name, symbol.clone()))
                    .collect::<Vec<_>>()
            })
            .collect();
        self.info.scope = scope;
        let mut run = || -> Result<Vec<TagDef>> {
            let ids: BTreeSet<u16> = user
                .iter()
                .filter(|(_, s)| s.symbol_type & 0x8000 != 0)
                .map(|(_, s)| s.symbol_type & 0x0FFF)
                .collect();
            self.prefetch_templates(ids)?;
            user.iter()
                .map(|(name, symbol)| self.create_tag(name, symbol))
                .collect()
        };
        run().map_err(|e| wrap(e, "failed isolating user tags"))
    }

    /// A tag's definition, reading its data type if it is a structure.
    pub(crate) fn create_tag(&mut self, name: &str, symbol: &Symbol) -> Result<TagDef> {
        create_tag(name, symbol, &mut |id, st| self.get_data_type(id, st))
    }

    // -------------------------------------------------------------------------------------------- templates

    /// Reads the structure makeups of these templates, then of the templates nested in them, level by level in
    /// multi-service packets, and the templates not read yet or whose makeup changed.
    fn prefetch_templates(&mut self, ids: BTreeSet<u16>) -> Result<()> {
        let mut pending = ids;
        while !pending.is_empty() {
            let unread: Vec<u16> = pending
                .iter()
                .copied()
                .filter(|id| !self.cache.structs.contains_key(id))
                .collect();
            self.read_structure_makeups(&unread)?;
            let mut nested = BTreeSet::new();
            for &id in &pending {
                let makeup = self.get_structure_makeup(id)?; // read alone if not answered in a batch
                let data = self.template_data(id, makeup)?;
                nested.extend(nested_template_ids(&data, &makeup)?);
            }
            pending = nested
                .into_iter()
                .filter(|id| !self.cache.structs.contains_key(id))
                .collect();
        }
        Ok(())
    }

    /// Reads the structure makeups of these templates into the cache in multi-service packets; those not
    /// answered there are left to `get_structure_makeup`.
    fn read_structure_makeups(&mut self, ids: &[u16]) -> Result<()> {
        let mut requests = Vec::with_capacity(ids.len());
        for &id in ids {
            let message = packets::generic_message(
                GET_ATTRIBUTE_LIST,
                LogicalValue::Int(TEMPLATE_CLASS),
                LogicalValue::Int(id.into()),
                None,
                &MAKEUP_ATTRIBUTES,
            )?;
            requests.push((Request::new(&mut self.conn, message, id), MAKEUP_REPLY));
        }
        for (id, reply) in self.send_batched(requests)? {
            let data = reply.data.unwrap_or_default();
            if data.is_empty() {
                // Python keeps the empty reply as the value and fails parsing it
                return Err(Error::response("failed to parse structure attributes"));
            }
            // a reply Python fails to decode is not answered, it is read alone
            if let Ok(makeup) = parse_structure_makeup(&data) {
                self.cache.structs.insert(id, makeup);
            }
        }
        Ok(())
    }

    /// The structure makeup of a template, read alone if not cached.
    pub(crate) fn get_structure_makeup(&mut self, id: u16) -> Result<TemplateMakeup> {
        if let Some(makeup) = self.cache.structs.get(&id) {
            return Ok(*makeup);
        }
        let reply = self.conn.generic_message(&GenericMessage {
            service: GET_ATTRIBUTE_LIST,
            class_code: LogicalValue::Int(TEMPLATE_CLASS),
            instance: LogicalValue::Int(id.into()),
            request_data: MAKEUP_ATTRIBUTES.to_vec(),
            name: format!("_get_structure_makeup(instance_id={id})"),
            ..GenericMessage::default()
        })?;
        let not_valid = |error: String| {
            Error::response(format!(
                "('send_unit_data returned not valid data', {})",
                py_str_repr(&error)
            ))
        };
        if !reply.is_ok() {
            return Err(not_valid(generic_error(&reply)));
        }
        let data = reply.data().unwrap_or_default();
        if data.is_empty() {
            return Err(Error::response("failed to parse structure attributes"));
        }
        let makeup = parse_structure_makeup(data)
            .map_err(|e| not_valid(format!("Failed to parse reply - {e}")))?;
        self.cache.structs.insert(id, makeup);
        Ok(makeup)
    }

    /// The raw template, read again only if its makeup changed since it was read or loaded from the file.
    fn template_data(&mut self, id: u16, makeup: TemplateMakeup) -> Result<Arc<Vec<u8>>> {
        if let Some(cached) = self.cache.templates.get(&id)
            && cached.makeup == makeup
        {
            return Ok(Arc::clone(&cached.data));
        }
        let data = Arc::new(self.read_template(id, makeup.object_definition_size)?);
        self.cache.templates.insert(
            id,
            CachedTemplate {
                makeup,
                data: Arc::clone(&data),
                origin: 0,
            },
        );
        Ok(data)
    }

    /// Reads a template in pieces until the controller says it is complete.
    fn read_template(&mut self, id: u16, object_definition_size: u32) -> Result<Vec<u8>> {
        let mut read = || -> Result<Vec<u8>> {
            let mut offset: u32 = 0;
            let mut raw = Vec::new();
            loop {
                let request_data = template_read_request(object_definition_size, offset)?;
                let reply = self.conn.generic_message(&GenericMessage {
                    service: READ_TAG,
                    class_code: LogicalValue::Int(TEMPLATE_CLASS),
                    instance: LogicalValue::Int(id.into()),
                    request_data,
                    name: format!(
                        "_read_template(instance_id={id}, object_definition_size={object_definition_size}, \
                         offset={offset})"
                    ),
                    ..GenericMessage::default()
                })?;
                let status = reply.reply.service_status;
                if !matches!(
                    status,
                    Some(packets::SUCCESS | packets::INSUFFICIENT_PACKETS)
                ) {
                    return Err(Error::response("Error reading template"));
                }
                let data = reply.reply.data.unwrap_or_default();
                raw.extend_from_slice(&data);
                if status == Some(packets::SUCCESS) {
                    return Ok(raw);
                }
                if data.is_empty() {
                    return Err(Error::response("Template read made no progress"));
                }
                offset = u32::try_from(data.len())
                    .ok()
                    .and_then(|n| offset.checked_add(n))
                    .ok_or_else(|| Error::data("template offset out of range"))?;
            }
        };
        read().map_err(|e| wrap(e, "Failed to read template"))
    }

    /// The data type of template `id`, read and parsed once per upload.
    pub(crate) fn get_data_type(&mut self, id: u16, symbol_type: u16) -> Result<Arc<DataType>> {
        if let Some(dt) = self.cache.udts.get(&id) {
            return Ok(Arc::clone(dt));
        }
        self.load_data_type(id, symbol_type).map_err(|err| {
            wrap(
                err,
                &format!("Failed to get data type information for {id}"),
            )
        })
    }

    /// Python's recursive `_get_data_type`, walked with an explicit stack so that nesting from the controller
    /// cannot overflow the caller's stack: a template's struct members not loaded yet are loaded first, in
    /// member order (the requests Python's recursion makes, in its order), then the template is parsed with
    /// them all cached. A truncated member info stops the walk where Python's parse fails.
    fn load_data_type(&mut self, id: u16, symbol_type: u16) -> Result<Arc<DataType>> {
        struct Pending {
            id: u16,
            symbol_type: u16,
            makeup: TemplateMakeup,
            data: Arc<Vec<u8>>,
            next_member: usize,
        }
        let read = |this: &mut Self, id: u16, symbol_type: u16| -> Result<Pending> {
            log::debug!("Getting data type for id {id}");
            let makeup = this.get_structure_makeup(id)?;
            let data = this.template_data(id, makeup)?;
            Ok(Pending {
                id,
                symbol_type,
                makeup,
                data,
                next_member: 0,
            })
        };
        let mut stack = vec![read(self, id, symbol_type)?];
        while let Some(top) = stack.last_mut() {
            let mut child = None;
            while child.is_none() && top.next_member < usize::from(top.makeup.member_count) {
                let start = top.next_member * TEMPLATE_MEMBER_INFO_LEN;
                top.next_member += 1;
                let Some(info) = top.data.get(start..start + TEMPLATE_MEMBER_INFO_LEN) else {
                    top.next_member = usize::MAX; // the parse fails at this member
                    break;
                };
                let one = TemplateMakeup {
                    member_count: 1,
                    ..top.makeup
                };
                let typ = u16::from_le_bytes([info[2], info[3]]);
                child = nested_template_ids(info, &one)?
                    .into_iter()
                    .next()
                    .filter(|i| !self.cache.udts.contains_key(i))
                    .map(|i| (i, typ));
            }
            if let Some((child_id, child_type)) = child {
                if stack.len() >= MAX_TEMPLATE_DEPTH {
                    return Err(Error::response(format!(
                        "Failed to get data type information for {child_id}"
                    )));
                }
                let pending = read(self, child_id, child_type)?;
                stack.push(pending);
                continue;
            }
            let Some(done) = stack.pop() else { break };
            let udts = &self.cache.udts;
            let dt = parse_template(&done.data, &done.makeup, done.symbol_type, &mut |i, _| {
                // loaded by the walk above, or a template holding itself (cut off by the depth cap)
                udts.get(&i).cloned().ok_or_else(|| {
                    Error::response(format!("Failed to get data type information for {i}"))
                })
            })?;
            let dt = Arc::new(dt);
            self.cache.udts.insert(done.id, Arc::clone(&dt));
            self.data_types.insert(dt.name.clone(), Arc::clone(&dt));
            self.definitions_changed();
            log::debug!("Got data type {:?} for id {}", dt.name, done.id);
            if stack.is_empty() {
                return Ok(dt);
            }
        }
        // the loop returns when it pops the last template
        Err(Error::response(format!(
            "Failed to get data type information for {id}"
        )))
    }
}
