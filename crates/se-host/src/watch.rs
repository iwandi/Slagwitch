//! Polling file watcher with debounce (spec 04 §6). No OS notification API: the host polls it
//! once per frame; a scan of a project directory costs well under a millisecond.
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

/// Watches files and directories (recursively; `.ron` and `.slang` files).
pub struct Watcher {
    roots: Vec<PathBuf>,
    seen: BTreeMap<PathBuf, (SystemTime, u64)>,
    pending: Option<Instant>,
    debounce: Duration,
}

impl Watcher {
    pub fn new(roots: Vec<PathBuf>, debounce: Duration) -> Watcher {
        Watcher { roots, seen: BTreeMap::new(), pending: None, debounce }
    }

    fn scan(&self) -> BTreeMap<PathBuf, (SystemTime, u64)> {
        let mut out = BTreeMap::new();
        let mut stack: Vec<PathBuf> = self.roots.clone();
        while let Some(p) = stack.pop() {
            let Ok(meta) = std::fs::metadata(&p) else { continue };
            if meta.is_dir() {
                if let Ok(rd) = std::fs::read_dir(&p) {
                    stack.extend(rd.flatten().map(|e| e.path()));
                }
            } else if p.extension().is_some_and(|e| e == "ron" || e == "slang") {
                out.insert(p, (meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), meta.len()));
            }
        }
        out
    }

    /// True once watched files changed and then stayed unchanged for the debounce time.
    pub fn poll(&mut self) -> bool {
        let now = self.scan();
        if now != self.seen {
            let first = self.seen.is_empty() && self.pending.is_none();
            self.seen = now;
            if first {
                return false; // baseline
            }
            self.pending = Some(Instant::now());
        }
        match self.pending {
            Some(t) if t.elapsed() >= self.debounce => {
                self.pending = None;
                true
            }
            _ => false,
        }
    }
}
