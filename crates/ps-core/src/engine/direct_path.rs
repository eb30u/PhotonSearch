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
