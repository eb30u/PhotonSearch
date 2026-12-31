use super::*;
use notify::{event::ModifyKind, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashSet;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

// The refresh thread owns the watcher. No per-directory threads or unbounded queues.
pub(super) struct Changes {
    watcher: Option<RecommendedWatcher>,
    roots: Vec<PathBuf>,
    rx: Receiver<PathBuf>,
    missed: Receiver<PathBuf>,
    pending: HashSet<PathBuf>,
    overflow: Arc<AtomicBool>,
    reconcile: bool,
    last_scan: Instant,
    replay: HashSet<PathBuf>,
    worker: Option<std::thread::JoinHandle<()>>,
    watch_failed: bool,
    first: bool,
}

impl Changes {
    pub(super) fn new() -> Self {
        let (tx, rx) = mpsc::sync_channel(8192);
        let (gap_tx, missed) = mpsc::sync_channel(4096);
        let overflow = Arc::new(AtomicBool::new(false));
        let flag = overflow.clone();
        let watcher = notify::recommended_watcher(move |ev: notify::Result<notify::Event>| match ev {
            Ok(e) if !e.need_rescan() && e.kind != EventKind::Any => {
                if !matches!(
                    e.kind,
                    EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
                ) {
                    return;
                }
                for path in e.paths {
                    if path.extension().is_some_and(|ext| ext == "psmap")
                        && path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("photon-"))
                    { continue; }
                    if path.components().any(|c| {
                        c.as_os_str().to_str().is_some_and(|name| {
                            ps_index::DEFAULT_JUNK_DIRS
                                .iter()
                                .any(|d| name.eq_ignore_ascii_case(d))
                        })
                    }) {
                        if let Some(parent)=path.parent() {
                            let dir=if path.file_name().is_some_and(|name|ps_index::DEFAULT_JUNK_DIRS.iter().any(|x|name.eq_ignore_ascii_case(x))) {path.as_path()} else {parent};
                            let _=gap_tx.try_send(dir.to_owned());
                        }
                        continue;
                    }
                    if tx.try_send(path).is_err() {
                        flag.store(true, Ordering::Release);
                    }
                }
            }
            _ => flag.store(true, Ordering::Release),
        })
        .ok();
        Self {
            watcher,
            roots: vec![],
            rx,
            missed,
            pending: HashSet::new(),
            overflow,
            reconcile: false,
            last_scan: Instant::now(),
            replay: HashSet::new(),
            worker: None,
            watch_failed: false,
            first: true,
        }
    }

    pub(super) fn wait(&mut self) {
        if self.first {
            self.first = false;
            return;
        }
        if self.watcher.is_none() {
            std::thread::sleep(Duration::from_secs(2));
            return;
        }
        let timeout = if self.pending.is_empty() {
            2000
        } else {
            250
        };
        if let Ok(p) = self.rx.recv_timeout(Duration::from_millis(timeout)) {
            self.pending.insert(p);
            std::thread::sleep(Duration::from_millis(120));
        }
    }

    pub(super) fn poll(&mut self, engine: &Arc<Engine>) {
        engine.gaps.changed(self.missed.try_iter().take(4096));
        let roots = engine.configured_roots();
        let paused = engine.paused.load(Ordering::SeqCst);
        let wanted: Vec<_> = roots.iter().filter(|p| !paused && p.is_dir()).cloned().collect();
        if self.roots != wanted {
            self.watch_failed = self.watcher.is_none();
            if let Some(watcher) = &mut self.watcher {
                for old in &self.roots {
                    if !wanted.contains(old) {
                        let _ = watcher.unwatch(old);
                    }
                }
                for root in &wanted {
                    if !self.roots.contains(root) && watcher.watch(root, RecursiveMode::Recursive).is_err() {
                        self.watch_failed = true;
                        engine.push_warning(format!("Cannot watch {}", root.display()));
                    }
                }
            }
            let initial = self.roots.is_empty();
            self.roots = wanted;
            // The startup scan covers the initial watch registration.
            self.reconcile = !initial && !paused && !roots.is_empty();
        }
        for path in self.rx.try_iter().take(1024) {
            if self.pending.len() < 8192 {
                self.pending.insert(path);
            } else {
                self.reconcile = true;
            }
        }
        self.reconcile |= self.overflow.swap(false, Ordering::AcqRel);
        if paused || roots.is_empty() {
            self.pending.clear();
            self.replay.clear();
            self.reconcile = false;
            return;
        }
        // Publish immediately even during a scan. Re-stat those paths after
        // the snapshot swap so an older view cannot erase a fresh change.
        let scan_guard = engine.filename_scan.try_lock().ok();
        if scan_guard.is_some() {
            self.pending.extend(self.replay.drain());
        } else {
            for path in &self.pending {
                if self.replay.len() >= 8192 {
                    self.reconcile = true;
                    break;
                }
                self.replay.insert(path.clone());
            }
        }
        let excluded = engine.settings_snapshot().indexing.excluded_paths;
        let mut changed = false;
        let mut deleted_dirs = Vec::new();
        for path in self.pending.drain() {
            let Some(root) = self.roots.iter().find(|root| path.starts_with(root)) else {
                continue;
            };
            if !allowed(root, &path, &excluded) {
                continue;
            }
            let full = ps_index::normalize_root(&path);
            let meta = std::fs::symlink_metadata(&path);
            match meta {
                Ok(m) if m.is_dir() || m.is_file() => {
                    let dir = m.is_dir();
                    let entry = ps_index::IndexEntry {
                        name: path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                        path: full,
                        ext: String::new(),
                        kind: if dir { EntryKind::Folder } else { EntryKind::File },
                        size: if dir { 0 } else { m.len() },
                        modified: m
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map_or(0, |d| d.as_millis() as i64),
                    };
                    engine.index.write().unwrap().upsert(entry);
                    changed = true;
                    // A moved-in tree may produce only one notification for its root.
                    if dir
                        && std::fs::read_dir(&path).is_ok_and(|mut d| d.next().is_some())
                    {
                        let junk = [];
                        let (tree, _) = ps_index::scan(ps_index::ScanOptions {
                            roots: std::slice::from_ref(&path),
                            excluded: &excluded,
                            junk_dirs: &junk,
                            max_entries: Some(513),
                            cancelled: &|| engine.shutdown.load(Ordering::Relaxed),
                            progress: &mut |_| {},
                        });
                        if tree.len() > 512 {
                            self.reconcile = true;
                        } else {
                            let mut index = engine.index.write().unwrap();
                            for entry in tree.entries() {
                                index.upsert(entry.clone());
                            }
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let mut index = engine.index.write().unwrap();
                    if index.is_indexed_folder(&full) { deleted_dirs.push(full.clone()); }
                    changed |= index.remove_path(&full);
                }
                _ => continue,
            }
        }
        if !deleted_dirs.is_empty() {
            changed |= engine.index.write().unwrap().remove_descendants(&deleted_dirs);
        }
        if changed {
            engine.sync_filename_entries();
            engine.last_updated.store(now_ms(), Ordering::SeqCst);
        }
        if self.worker.as_ref().is_some_and(|w| w.is_finished()) {
            let _ = self.worker.take().unwrap().join();
            self.last_scan = Instant::now();
        }
        if (self.reconcile || self.watch_failed) && scan_guard.is_some() && !engine.background_running()
            && self.last_scan.elapsed() >= Duration::from_secs(900)
            && self.worker.is_none()
        {
            let engine = Arc::clone(engine);
            self.worker = std::thread::Builder::new().name("ps-reconcile".into()).spawn(move || {
                ps_windows::lower_thread_priority();
                if !engine.shutdown.load(Ordering::SeqCst) {
                    scan_into_index(&engine, &roots, false);
                    if !engine.shutdown.load(Ordering::SeqCst) { engine.save_index(); }
                }
            }).ok();
            self.reconcile = self.worker.is_none();
            self.last_scan = Instant::now();
        }
    }
}

fn allowed(root: &Path, path: &Path, excluded: &[String]) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    if relative.as_os_str().is_empty() {
        return false;
    }
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            return false;
        };
        let lower = name.to_string_lossy().to_lowercase();
        if ps_index::DEFAULT_JUNK_DIRS
            .iter()
            .any(|x| lower.eq_ignore_ascii_case(x))
        {
            return false;
        }
        current.push(name);
        if excluded.iter().any(|x| {
            x.trim().to_lowercase() == lower
                || ps_index::normalize_root(Path::new(x.trim())).to_lowercase()
                    == ps_index::normalize_root(&current).to_lowercase()
        }) {
            return false;
        }
        if let Ok(meta) = std::fs::symlink_metadata(&current) {
            if meta.is_symlink() {
                return false;
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    return false;
                }
            }
        }
    }
    true
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn live_created_renamed_deleted_and_pasted() {
        let base = std::env::temp_dir().join(format!("PhotonLive-{}-{}", std::process::id(), now_ms()));
        let root = base.join("watched");
        std::fs::create_dir_all(&root).unwrap();
        let engine = Arc::new(
            Engine::open(EngineConfig {
                data_dir: base.join("profile"),
                legacy_db: None,
                version: "test".into(),
            })
            .unwrap(),
        );
        engine.settings.write().unwrap().indexing.roots = vec![RootConfig {
            path: root.display().to_string(),
            enabled: true,
            mode: RootMode::NamesOnly,
        }];
        let mut changes = Changes::new();
        changes.poll(&engine);
        changes.reconcile = false;
        let folder = root.join("photon-new-folder");
        let file = folder.join("photon-live-01.txt");
        let renamed = folder.join("photon-live-02.txt");
        let exists = |p: &Path| {
            engine
                .search(&SearchRequest::new(1, p.file_name().unwrap().to_str().unwrap()))
                .results
                .iter()
                .any(|r| r.path.as_deref() == p.to_str())
        };
        let mut wait = |p: &Path, expected: bool| {
            for _ in 0..60 {
                std::thread::sleep(Duration::from_millis(50));
                changes.poll(&engine);
                if exists(p) == expected {
                    return;
                }
            }
            panic!("watcher did not update {:?}", p);
        };
        // Neither create nor rename may wait for a full scan. Simulate
        // a stale snapshot swapping in, then verify the change is replayed.
        let scan = engine.filename_scan.lock().unwrap();
        std::fs::create_dir(&folder).unwrap();
        wait(&folder, true);
        std::fs::write(&file, "new").unwrap();
        wait(&file, true);
        std::fs::rename(&file, &renamed).unwrap();
        wait(&renamed, true);
        assert!(!exists(&file));
        assert!(engine.index.write().unwrap().remove_path(&ps_index::normalize_root(&renamed)));
        drop(scan);
        wait(&renamed, true);
        std::fs::remove_file(&renamed).unwrap();
        wait(&renamed, false);
        assert!(engine
            .index
            .read()
            .unwrap()
            .metadata_for_path(renamed.to_str().unwrap())
            .is_none());
        let outside = base.join("تست مسیر جدید.txt");
        std::fs::write(&outside, "ok").unwrap();
        for p in [&outside, &folder] {
            let q = format!(" \"{}\" ", p.display());
            let resp = engine.search(&SearchRequest::new(2, &q));
            assert_eq!(resp.results.first().and_then(|r| r.path.as_deref()), p.to_str());
        }
        let ignored = folder.join("node_modules").join("ignored.txt");
        assert!(!allowed(&root, &ignored, &[]));
        assert!(!allowed(&root, &file, &[folder.display().to_string()]));
        assert!(changes.worker.is_none());
        changes.overflow.store(true, Ordering::Release);
        changes.poll(&engine);
        assert!(changes.reconcile);
        assert!(changes.worker.is_none(), "overflow must respect cooldown");
        std::fs::write(&file, "missed while queue overflowed").unwrap();
        std::thread::sleep(Duration::from_millis(100));
        while changes.rx.try_recv().is_ok() {}
        assert!(!exists(&file));
        changes.last_scan = Instant::now() - Duration::from_secs(901);
        changes.poll(&engine);
        changes.worker.take().unwrap().join().unwrap();
        assert!(exists(&file));
        drop(changes);
        drop(engine);
        std::fs::remove_dir_all(base).unwrap();
    }
}
