//! The tag list upload through the tag cache file.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::logix::driver::{CachedTemplate, Logix};
use crate::logix::tag_cache::{TagCacheError, TagCacheFile, write_atomic};
use crate::logix::types::{TagDef, TemplateMakeup};
use crate::logix::upload::SymbolLists;
use crate::packets::TagTableVersion;
use crate::{Error, Result};

static FILE_ORIGIN: AtomicU64 = AtomicU64::new(1);

impl Logix {
    // -------------------------------------------------------------------------------------------- tag cache file

    /// The tag list upload through the tag cache file (Python's `_get_tag_list_with_cache_file`).
    pub(super) fn tag_list_with_cache_file(
        &mut self,
        program: Option<&str>,
        namespace_filter: &str,
        version: Option<TagTableVersion>,
    ) -> Result<Vec<TagDef>> {
        let path = self.args.tag_cache_file.clone().unwrap_or_default();
        let cached = load_tag_cache_file(&path);
        let mut current = match (&cached, version) {
            (Some((c, _)), Some(v)) => {
                c.scope.as_deref() == program
                    && c.serial.as_deref() == self.info.serial()
                    && c.table_version == Some(v)
            }
            _ => false,
        };

        let mut symbols = match (&cached, current) {
            (Some((c, _)), true) => c.symbols.clone(),
            _ => self.get_symbol_lists(program)?,
        };
        let mut templates: HashMap<u16, (TemplateMakeup, Arc<Vec<u8>>)> = HashMap::new();
        let origin = FILE_ORIGIN.fetch_add(1, Ordering::Relaxed);
        if let Some((c, _)) = &cached {
            if c.symbols == symbols {
                templates = c
                    .templates
                    .iter()
                    .map(|(id, makeup, data)| (*id, (*makeup, Arc::new(data.clone()))))
                    .collect();
                self.cache.aois.extend(
                    c.probes
                        .iter()
                        .map(|(id, makeup, probe)| (*id, (*makeup, probe.clone()))),
                );
            } else {
                log::info!(
                    "Tag cache file {} not used, it is out of date",
                    path.display()
                );
            }
        }
        if current {
            // the tag table is unchanged, so are the makeups
            self.cache
                .structs
                .extend(templates.iter().map(|(id, (makeup, _))| (*id, *makeup)));
        }
        // the makeups decide which ones are used (template_data)
        self.cache
            .templates
            .extend(templates.iter().map(|(id, (makeup, data))| {
                (
                    *id,
                    CachedTemplate {
                        makeup: *makeup,
                        data: Arc::clone(data),
                        origin,
                    },
                )
            }));

        let tags = match self.isolate_scopes(&symbols, namespace_filter) {
            Ok(tags) => tags,
            Err(err @ Error::Comm { .. }) => return Err(err),
            Err(err) => {
                // e.g. a damaged template in the file, upload everything instead
                if templates.is_empty() && !current {
                    return Err(err);
                }
                log::warn!(
                    "Ignoring tag cache file {}, its contents failed: {err:?}",
                    path.display()
                );
                self.cache.clear();
                self.info.ensure_scope(true); // only the startup scope ('*' or None) gets here
                templates.clear();
                if current {
                    // the symbol lists came from the file too
                    symbols = self.get_symbol_lists(program)?;
                    current = false;
                }
                self.isolate_scopes(&symbols, namespace_filter)?
            }
        };

        if current {
            log::info!(
                "Tag table unchanged since tag cache file {} was written, loaded the tag list from it",
                path.display()
            );
        } else if !templates.is_empty() {
            let saved = self
                .cache
                .udts
                .keys()
                .filter(|id| {
                    self.cache
                        .templates
                        .get(id)
                        .is_some_and(|t| t.origin == origin)
                })
                .count();
            log::info!(
                "Used tag cache file {}, saved the reads of {saved} templates",
                path.display()
            );
        }
        self.probe_aois(&tags)?;
        let contents = self.tag_cache_contents(program, symbols, version);
        let previous = cached.as_ref().map(|(_, bytes)| bytes.as_slice());
        save_tag_cache_file(&path, &contents, previous);
        Ok(tags)
    }

    /// The contents of the tag cache file for these symbol lists: every template used by them with the probes
    /// of its AOIs, and the controller serial and tag table version they were uploaded at (read before the
    /// upload, so a version still current means nothing changed).
    fn tag_cache_contents(
        &self,
        program: Option<&str>,
        symbols: SymbolLists,
        version: Option<TagTableVersion>,
    ) -> TagCacheFile {
        let templates = self
            .cache
            .udts
            .keys()
            .filter_map(|id| {
                self.cache
                    .templates
                    .get(id)
                    .map(|t| (*id, t.makeup, t.data.to_vec()))
            })
            .collect();
        let probes = self
            .cache
            .udts
            .keys()
            .filter(|id| self.aoi_probed(**id))
            .filter_map(|id| {
                self.cache
                    .aois
                    .get(id)
                    .map(|(makeup, probe)| (*id, *makeup, probe.clone()))
            })
            .collect();
        TagCacheFile {
            scope: program.map(str::to_owned),
            serial: self.info.serial().map(str::to_owned),
            table_version: version,
            symbols,
            templates,
            probes,
        }
    }
}

/// The tag cache file's contents and bytes, None if it is missing, unreadable or of another format (logged).
fn load_tag_cache_file(path: &Path) -> Option<(TagCacheFile, Vec<u8>)> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            log::info!(
                "Tag cache file {} not found, it will be created",
                path.display()
            );
            return None;
        }
        Err(err) => {
            log::warn!(
                "Ignoring unreadable tag cache file {}: {err}",
                path.display()
            );
            return None;
        }
    };
    match TagCacheFile::decode(&bytes) {
        Ok(file) => Some((file, bytes)),
        Err(TagCacheError::OtherVersion(_)) => {
            log::info!(
                "Tag cache file {} not used, it is out of date",
                path.display()
            );
            None
        }
        Err(err) => {
            log::warn!(
                "Ignoring unreadable tag cache file {}: {err}",
                path.display()
            );
            None
        }
    }
}

/// Atomically writes the tag cache file, unless it holds these contents already. A failure is logged.
fn save_tag_cache_file(path: &Path, contents: &TagCacheFile, previous: Option<&[u8]>) {
    let bytes = contents.encode();
    if previous == Some(bytes.as_slice()) {
        return;
    }
    if let Err(err) = write_atomic(path, &bytes) {
        log::warn!("Could not write tag cache file {}: {err}", path.display());
    }
}
