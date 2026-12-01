//! The audit log: one JSON line per write, appended by a thread of its own so a slow disk never holds up the tag
//! service.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;

/// The audit log's writer thread and the queue to it; off without a path.
pub struct Audit {
    tx: Option<Sender<String>>,
    pub(crate) thread: Option<JoinHandle<()>>,
}

impl Audit {
    /// Starts the writer of `path` (off for None); `errors` counts the lines it could not write.
    pub fn start(path: Option<PathBuf>, errors: Arc<AtomicU64>) -> Self {
        let Some(path) = path else {
            return Audit {
                tx: None,
                thread: None,
            };
        };
        let (tx, rx) = channel::<String>();
        let thread = std::thread::Builder::new()
            .name("audit".into())
            .spawn(move || write_lines(&path, &rx, &errors))
            .ok();
        Audit {
            tx: Some(tx),
            thread,
        }
    }

    /// The queue to the writer, None when the log is off.
    pub fn sender(&self) -> Option<Sender<String>> {
        self.tx.clone()
    }

    /// Waits until the writer has written every line queued (by any sender), then ends it.
    pub fn close(&mut self) {
        self.tx = None; // the thread ends once it has written everything
        if let Some(thread) = self.thread.take() {
            let _ = tokio::task::block_in_place(|| thread.join());
        }
    }
}

/// `2026-10-23T14:17:33.768123+00:00`, Python's `datetime.now(timezone.utc).isoformat()`.
pub fn iso_now() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs();
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:06}+00:00",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        now.subsec_micros()
    )
}

/// The writer thread: appends the queued lines. The file stays open; after an error it is opened again for the
/// next line, and `errors` counts the lost one.
fn write_lines(path: &Path, rx: &Receiver<String>, errors: &AtomicU64) {
    use std::io::Write as _;
    let mut file: Option<std::fs::File> = None;
    while let Ok(mut line) = rx.recv() {
        line.push('\n');
        let result = match &mut file {
            Some(f) => f.write_all(line.as_bytes()),
            None => std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .and_then(|mut f| {
                    f.write_all(line.as_bytes())?;
                    file = Some(f);
                    Ok(())
                }),
        };
        if let Err(err) = result {
            log::warn!("cannot write {}: {err}", path.display());
            errors.fetch_add(1, Ordering::Relaxed);
            file = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_time_shape() {
        let t = iso_now();
        assert_eq!(t.len(), "2026-10-23T14:17:33.768123+00:00".len());
        assert!(t.ends_with("+00:00"));
    }
}
