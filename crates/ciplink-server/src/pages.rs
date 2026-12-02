//! Page learning: the tags each page's tier-1 subscriptions used, kept in the `pages_file` (`pages.json`) so a
//! page can subscribe by its path alone and the server polls its tags before the page names them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::tagpath::QName;

/// Pages learned at most; a new page past it learns nothing.
pub const MAX_PAGES: usize = 1000;
/// Longest page path learned (bytes).
pub const MAX_PAGE_LEN: usize = 256;
/// Tag names learned at most over all pages; past it pages learn nothing new.
pub const MAX_LEARNED: usize = 100_000;

/// page path -> qualified tag names (`plc/tag`, as the file has them).
type Learned = BTreeMap<String, BTreeSet<String>>;

/// The learned pages and their file.
pub struct Pages {
    path: Option<PathBuf>,
    pub(crate) learned: Learned,
    /// A save is due (it waits a little, so a burst of subscriptions writes the file once).
    pub(crate) save_scheduled: bool,
}

impl Pages {
    /// The pages of the file, if any; names of a PLC `keep` refuses (one no longer configured) are dropped.
    pub fn load(path: Option<&Path>, keep: impl Fn(&str) -> bool) -> Self {
        let learned = read(path)
            .into_iter()
            .map(|(page, qnames)| {
                let kept = qnames
                    .into_iter()
                    .filter(|q| QName::parse(q).is_some_and(|q| keep(&q.plc)))
                    .collect();
                (page, kept)
            })
            .collect();
        Pages {
            path: path.map(Path::to_path_buf),
            learned,
            save_scheduled: false,
        }
    }

    /// The learned names of a page.
    pub fn of(&self, page: &str) -> Vec<QName> {
        self.learned
            .get(page)
            .map(|q| q.iter().filter_map(|q| QName::parse(q)).collect())
            .unwrap_or_default()
    }

    /// Adds names to a page, at most `max` per page and within [`MAX_PAGES`], [`MAX_PAGE_LEN`] and
    /// [`MAX_LEARNED`]; true if any was new.
    pub fn learn<'a>(
        &mut self,
        page: &str,
        qnames: impl IntoIterator<Item = &'a QName>,
        max: usize,
    ) -> bool {
        let new_page = !self.learned.contains_key(page);
        if page.len() > MAX_PAGE_LEN || (new_page && self.learned.len() >= MAX_PAGES) {
            return false;
        }
        let mut total: usize = self.learned.values().map(BTreeSet::len).sum();
        let known = self.learned.entry(page.to_owned()).or_default();
        let mut changed = false;
        for qname in qnames {
            if known.len() >= max || total >= MAX_LEARNED {
                break;
            }
            let added = known.insert(qname.to_string());
            total += usize::from(added);
            changed |= added;
        }
        if known.is_empty() {
            self.learned.remove(page);
        }
        changed
    }

    /// Whether there is a file to save to.
    pub fn saved(&self) -> bool {
        self.path.is_some()
    }

    /// Writes the file (a failure is logged).
    pub fn save(&mut self) {
        self.save_scheduled = false;
        if let Some(path) = &self.path
            && let Err(err) = write(path, &self.learned)
        {
            log::warn!("cannot write {}: {err}", path.display());
        }
    }
}

/// page path -> qualified tag names, from the pages file; empty if there is none.
fn read(path: Option<&Path>) -> Learned {
    let Some(path) = path.filter(|p| p.exists()) else {
        return BTreeMap::new();
    };
    let parsed = std::fs::read_to_string(path)
        .map_err(|e| e.to_string())
        .and_then(|text| serde_json::from_str::<Learned>(&text).map_err(|e| e.to_string()));
    parsed.unwrap_or_else(|err| {
        log::warn!("cannot read {}: {err}", path.display());
        BTreeMap::new()
    })
}

/// Writes the pages file atomically: a temporary file, then a rename over the old one.
fn write(path: &Path, pages: &Learned) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut text = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut ser = serde_json::Serializer::with_formatter(&mut text, formatter);
    serde::Serialize::serialize(pages, &mut ser).map_err(std::io::Error::other)?;
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|e| e.to_str()).unwrap_or("")
    ));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn learning_is_capped() {
        let mut pages = Pages::load(None, |_| true);
        let names: Vec<QName> = (0..5)
            .map(|i| QName::parse(&format!("PLC1/T{i}")).unwrap())
            .collect();
        assert!(pages.learn("/a", &names, 3));
        assert_eq!(pages.of("/a").len(), 3); // at most `max` per page
        assert!(!pages.learn(&"x".repeat(MAX_PAGE_LEN + 1), &names, 3));
        for i in pages.learned.len()..MAX_PAGES {
            assert!(pages.learn(&format!("/p{i}"), &names[..1], 3));
        }
        assert!(!pages.learn("/one-too-many", &names, 3));
        assert!(pages.of("/one-too-many").is_empty());
        assert!(pages.learn("/p1", &names[1..2], 3)); // a known page still learns
    }
}
