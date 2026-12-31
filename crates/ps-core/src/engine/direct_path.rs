use super::*;
use std::os::windows::fs::MetadataExt;

pub(super) fn literal(text: &str) -> Option<&str> {
    let text = text.trim();
    let path = text
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| text.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(text);
    Path::new(path).is_absolute().then_some(path)
}

fn local_disk(path: &Path) -> bool {
    let Some(std::path::Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    // Skip UNC, device namespaces, and mapped network drives before any stat.
    let std::path::Prefix::Disk(letter) = prefix.kind() else {
        return false;
    };
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    let root = [letter as u16, 58, 92, 0];
    // SAFETY: root is a NUL-terminated UTF-16 drive root valid for this call.
    matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 5 | 6)
}

fn excluded(path: &Path, exclusions: &[String]) -> bool {
    exclusions.iter().any(|value| {
        let value = value.trim().to_lowercase();
        if value.is_empty() {
            return false;
        }
        if value.contains(['\\', '/']) {
            path.starts_with(&value)
        } else {
            path.iter().any(|part| part == std::ffi::OsStr::new(&value))
        }
    })
}

pub(super) fn lookup(
    raw: &str,
    scope: SearchScope,
    filters: &SearchFilters,
    settings: &Settings,
) -> Option<SearchResult> {
    if !matches!(
        scope,
        SearchScope::All | SearchScope::Files | SearchScope::Folders | SearchScope::Photos
    ) || !local_disk(Path::new(raw))
    {
        return None;
    }
    let mut path = std::path::absolute(raw).ok()?;
    // PathBuf::components removes trailing separators and preserves the drive root.
    path = path.components().collect();
    let display = path.to_str()?.to_owned();
    let folded = PathBuf::from(display.to_lowercase());
    if excluded(&folded, &settings.indexing.excluded_paths)
        || filters
            .under_path
            .as_ref()
            .is_some_and(|base| !folded.starts_with(base.to_lowercase()))
    {
        return None;
    }
    // Inspect ancestors from the drive down without following links into a share.
    let mut metadata = None;
    let mut prefix = PathBuf::new();
    for component in path.components() {
        prefix.push(component);
        if !matches!(component, std::path::Component::Normal(_)) {
            continue;
        }
        let m = std::fs::symlink_metadata(&prefix).ok()?;
        if m.file_attributes() & 0x400 != 0 {
            return None;
        } // FILE_ATTRIBUTE_REPARSE_POINT
        metadata = Some(m);
    }
    let metadata = match metadata {
        Some(m) => m,
        None => std::fs::metadata(&path).ok()?,
    };
    let (kind, source) = if metadata.is_dir() {
        (EntryKind::Folder, SourceKind::Folder)
    } else if metadata.is_file() {
        (EntryKind::File, SourceKind::File)
    } else {
        return None;
    };
    let size = metadata.len();
    let modified = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as i64);
    let ext = if metadata.is_dir() {
        String::new()
    } else {
        path.extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase()
    };
    if !scope_allows(scope, source)
        || (!filters.kinds.is_empty() && !filters.kinds.contains(&source))
        || (scope == SearchScope::Photos
            && !matches!(
                ext.as_str(),
                "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp" | "tif" | "tiff"
            ))
        || (!filters.extensions.is_empty()
            && !filters
                .extensions
                .iter()
                .any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(&ext)))
        || filters.min_size.is_some_and(|n| size < n)
        || filters.max_size.is_some_and(|n| size > n)
        || filters.modified_after.is_some_and(|t| modified < t)
        || filters.modified_before.is_some_and(|t| modified > t)
    {
        return None;
    }
    let entry = ps_index::IndexEntry {
        name: path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned(),
        path: display,
        kind,
        ext,
        size,
        modified,
    };
    let hit = ps_index::FileHit {
        entry_index: 0,
        score: 1.0,
        ranges: vec![],
    };
    Some(file_row(entry, &hit, settings).0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_paths_are_literal_and_scope_aware() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("path test {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("آزمون شماره 1.txt");
        std::fs::write(&file, b"abc").unwrap();
        let mut settings = Settings::default();
        settings.indexing.roots.clear();
        let query = format!(" \"{}\" ", file.display().to_string().replace('\\', "/"));
        let filters = SearchFilters::default();
        let row = lookup(literal(&query).unwrap(), SearchScope::All, &filters, &settings).unwrap();
        assert_eq!(row.kind, SourceKind::File);
        assert_eq!(row.title, "آزمون شماره 1.txt");
        assert_eq!(row.path.as_deref(), file.to_str());
        assert_eq!(row.meta.size, Some(3));
        assert!(lookup(file.to_str().unwrap(), SearchScope::Folders, &filters, &settings).is_none());
        assert!(lookup(file.to_str().unwrap(), SearchScope::Photos, &filters, &settings).is_none());
        let folder = format!("'{}\\'", dir.display());
        assert_eq!(
            lookup(
                literal(&folder).unwrap(),
                SearchScope::Folders,
                &filters,
                &settings
            )
            .unwrap()
            .kind,
            SourceKind::Folder
        );
        settings
            .indexing
            .excluded_paths
            .push(dir.display().to_string().to_uppercase());
        assert!(lookup(file.to_str().unwrap(), SearchScope::All, &filters, &settings).is_none());
        std::fs::remove_file(&file).unwrap();
        settings.indexing.excluded_paths.clear();
        assert!(lookup(file.to_str().unwrap(), SearchScope::All, &filters, &settings).is_none());
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn never_probe_network_or_device_paths() {
        assert!(literal("normal query").is_none());
        assert!(literal("C:drive-relative").is_none());
        for text in [
            r"\\server\share\file",
            r"\\?\UNC\host\share",
            r"\\.\PhysicalDrive0",
        ] {
            assert!(!local_disk(Path::new(text)));
        }
    }
}

use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct Gaps {
    seeds: Mutex<Vec<PathBuf>>,
    dirty: Mutex<HashSet<PathBuf>>,
    db: Mutex<Option<Connection>>,
    ready: AtomicBool,
}

impl Gaps {
    pub(super) fn seed(&self, paths: Vec<PathBuf>) {
        *self.seeds.lock().unwrap() = paths;
        self.ready.store(true, Ordering::Release);
    }
    pub(super) fn changed(&self, paths: impl Iterator<Item = PathBuf>) {
        let mut dirty = self.dirty.lock().unwrap();
        for path in paths {
            if dirty.len() < 8192 {
                dirty.insert(path);
            }
        }
    }
}

fn fold(text: &str) -> String {
    text.to_lowercase()
        .replace('ي', "ی")
        .replace('ك', "ک")
        .replace('\u{200c}', "")
}

fn permitted(path: &Path, roots: &[PathBuf], settings: &Settings) -> bool {
    roots.iter().any(|root| path.starts_with(root))
        && !path.iter().any(|p| {
            p.eq_ignore_ascii_case("$RECYCLE.BIN") || p.eq_ignore_ascii_case("System Volume Information")
        })
        && !excluded(
            &PathBuf::from(path.to_string_lossy().to_lowercase()),
            &settings.indexing.excluded_paths,
        )
}

// The regular scan supplies only its gaps. Each directory and its children
// are committed together. Cancellation leaves unfinished work in the queue.
impl Engine {
    pub fn disk_search(
        &self,
        query: &str,
        scope: SearchScope,
        cancelled: impl Fn() -> bool,
        mut publish: impl FnMut(Vec<SearchResult>) -> bool,
    ) -> anyhow::Result<()> {
        let text = query.trim();
        if text.is_empty() {
            return Ok(());
        }
        let settings = self.settings_snapshot();
        let filters = SearchFilters::default();
        if let Some(raw) = literal(text) {
            let hits: Vec<_> = lookup(raw, scope, &filters, &settings).into_iter().collect();
            self.remember_results(&hits);
            publish(hits);
            return Ok(());
        }
        let needle = fold(text);
        let words: Vec<_> = needle.split_whitespace().collect();
        if words.is_empty() {
            return Ok(());
        }
        let roots: Vec<_> = self
            .configured_roots()
            .into_iter()
            .filter(|p| local_disk(p))
            .collect();
        while !self.gaps.ready.load(Ordering::Acquire) && self.background_running() {
            if cancelled() {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(75));
        }
        let mut guard = self.gaps.db.lock().unwrap();
        if cancelled() {
            return Ok(());
        }
        if guard.is_none() {
            // SQLite's empty filename creates a private temporary database.
            let db = Connection::open("")?;
            db.execute_batch(
                "PRAGMA cache_size=-3072;
             CREATE TABLE dirs(id INTEGER PRIMARY KEY,path TEXT UNIQUE, pending INTEGER DEFAULT 1);
             CREATE INDEX todo ON dirs(pending,id) WHERE pending=1;
             CREATE TABLE names(parent INTEGER,name TEXT,folded TEXT,folder INTEGER,modified INTEGER);
             CREATE INDEX by_dir ON names(parent);",
            )?;
            *guard = Some(db);
        }
        let db = guard.as_mut().unwrap();
        {
            let tx = db.transaction()?;
            for path in std::mem::take(&mut *self.gaps.dirty.lock().unwrap()) {
                if permitted(&path, &roots, &settings) {
                    tx.execute(
                        "INSERT INTO dirs(path) VALUES(?) ON CONFLICT(path) DO UPDATE SET pending=1",
                        [path.to_string_lossy().as_ref()],
                    )?;
                }
            }
            for path in std::mem::take(&mut *self.gaps.seeds.lock().unwrap()) {
                if permitted(&path, &roots, &settings) {
                    tx.execute(
                        "INSERT OR IGNORE INTO dirs(path) VALUES(?)",
                        [path.to_string_lossy().as_ref()],
                    )?;
                }
            }
            tx.commit()?;
        }
        let mut best: Vec<((u8, std::cmp::Reverse<i64>, usize), SearchResult)> = vec![];
        let mut last = Instant::now();
        let mut dirty = false;
        let mut consider =
            |dir: &str, name: &str, key: &str, folder: bool, modified: i64, finish: bool| -> bool {
                if !finish
                    && !(scope == SearchScope::Files && folder || scope == SearchScope::Folders && !folder)
                    && words.iter().all(|w| key.contains(w))
                {
                    let rank = if key == needle {
                        0
                    } else if key.starts_with(&needle) {
                        1
                    } else {
                        2
                    };
                    let score = (rank, std::cmp::Reverse(modified), key.len());
                    let pos = best.partition_point(|x| x.0 <= score);
                    if pos < 50 {
                        let path = Path::new(dir).join(name);
                        let raw = path.to_string_lossy();
                        if permitted(&path, &roots, &settings)
                            && !best.iter().any(|x| x.1.path.as_deref() == Some(raw.as_ref()))
                        {
                            if let Some(row) = lookup(&raw, scope, &filters, &settings) {
                                best.insert(pos, (score, row));
                                best.truncate(50);
                                dirty = true;
                            }
                        }
                    }
                }
                if dirty && (finish || best.len() == 1 || last.elapsed().as_millis() > 180) {
                    let rows: Vec<_> = best.iter().map(|x| x.1.clone()).collect();
                    self.remember_results(&rows);
                    dirty = false;
                    last = Instant::now();
                    return publish(rows);
                }
                true
            };
        {
            let mut stmt=db.prepare("SELECT d.path,n.name,n.folded,n.folder,n.modified FROM names n JOIN dirs d ON d.id=n.parent WHERE d.pending=0 AND instr(n.folded,?)>0")?;
            let mut rows = stmt.query([words[0]])?;
            while let Some(row) = rows.next()? {
                if cancelled()
                    || !consider(
                        row.get_ref(0)?.as_str()?,
                        row.get_ref(1)?.as_str()?,
                        row.get_ref(2)?.as_str()?,
                        row.get(3)?,
                        row.get(4)?,
                        false,
                    )
                {
                    return Ok(());
                }
            }
        }
        while !cancelled() {
            let tx = db.transaction()?;
            let mut done = false;
            for _ in 0..64 {
                if cancelled() {
                    break;
                }
                let next: Option<(i64, String)> = tx
                    .query_row(
                        "SELECT id,path FROM dirs WHERE pending=1 ORDER BY id LIMIT 1",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let Some((id, dir)) = next else {
                    done = true;
                    break;
                };
                tx.execute("DELETE FROM names WHERE parent=?", [id])?;
                tx.execute("UPDATE dirs SET pending=0 WHERE id=?", [id])?;
                if !permitted(Path::new(&dir), &roots, &settings)
                    || lookup(&dir, SearchScope::Folders, &filters, &settings).is_none()
                {
                    continue;
                }
                let Ok(list) = std::fs::read_dir(&dir) else {
                    continue;
                };
                let mut insert = tx.prepare_cached("INSERT INTO names VALUES(?,?,?,?,?)")?;
                let mut enqueue = tx.prepare_cached("INSERT OR IGNORE INTO dirs(path) VALUES(?)")?;
                for child in list.flatten() {
                    if cancelled() {
                        return Ok(());
                    }
                    let Ok(meta) = child.metadata() else { continue };
                    if meta.file_attributes() & 0x400 != 0 {
                        continue;
                    }
                    let path = child.path();
                    if meta.is_dir() {
                        if !permitted(&path, &roots, &settings) {
                            continue;
                        }
                        enqueue.execute([path.to_string_lossy().as_ref()])?;
                    }
                    let name = child.file_name().to_string_lossy().into_owned();
                    let key = fold(&name);
                    let modified = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_millis() as i64);
                    insert.execute(params![id, name, key, meta.is_dir(), modified])?;
                    if !consider(&dir, &name, &key, meta.is_dir(), modified, false) {
                        return Ok(());
                    }
                }
            }
            tx.commit()?;
            if done {
                break;
            }
        }
        if !cancelled() {
            consider("", "", "", false, 0, true);
        }
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn gaps_resume_and_only_reread_changed_directories() {
    let base = std::env::temp_dir().join(format!("photon-gap-{}-{}", std::process::id(),now_ms()));
    let root=base.join("watched");
    let skipped=root.join("target");
    let sub=skipped.join("inner");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(root.join("normal.txt"),"").unwrap();
    std::fs::write(sub.join("first.txt"),"").unwrap();
    let engine=Arc::new(Engine::open(EngineConfig{data_dir:base.join("profile"),legacy_db:None,version:"test".into()}).unwrap());
    engine.settings.write().unwrap().indexing.roots=vec![RootConfig{path:root.display().to_string(),enabled:true,mode:RootMode::NamesOnly}];
    scan_into_index(&engine,&[root.clone()],false);
    let search=|q:&str|{
        let mut rows=vec![];
        engine.disk_search(q,SearchScope::All,||false,|r|{rows=r;true}).unwrap();
        rows
    };
    assert!(search("normal.txt").is_empty());
    assert_eq!(search("first.txt").len(),1);
    std::fs::write(sub.join("fresh.txt"),"").unwrap();
    assert!(search("fresh.txt").is_empty());
    engine.gaps.changed(std::iter::once(sub.clone()));
    assert_eq!(search("fresh.txt").len(),1);
    std::fs::remove_file(sub.join("first.txt")).unwrap();
    assert!(search("first.txt").is_empty());
    drop(engine);
    std::fs::remove_dir_all(base).unwrap();
}
