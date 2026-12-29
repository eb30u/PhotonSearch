use ps_ipc::{RootConfig, RootMode, Settings};
use std::path::{Path, PathBuf};

#[link(name = "kernel32")]
extern "system" {
    fn GetLogicalDrives() -> u32;
    fn GetDriveTypeW(root: *const u16) -> u32;
    fn SetThreadErrorMode(mode: u32, old: *mut u32) -> i32;
}

fn enumerate(mask: u32, mut ready: impl FnMut(&str) -> bool) -> Vec<RootConfig> {
    (0..26)
        .filter(|i| mask & (1u32 << i) != 0)
        .map(|i| format!("{}:\\", (b'A' + i) as char))
        .filter(|root| ready(root))
        .map(|path| RootConfig {
            path,
            enabled: true,
            mode: RootMode::NamesOnly,
        })
        .collect()
}

fn drives() -> Vec<RootConfig> {
    // Suppress Windows media insertion dialogs on this thread during discovery.
    let mut old = 0;
    let changed = unsafe { SetThreadErrorMode(1, &mut old) } != 0;
    let roots = enumerate(unsafe { GetLogicalDrives() }, |root| {
        let wide: Vec<_> = root.encode_utf16().chain([0]).collect();
        matches!(unsafe { GetDriveTypeW(wide.as_ptr()) }, 2 | 3 | 5 | 6) && Path::new(root).is_dir()
    });
    if changed {
        unsafe {
            SetThreadErrorMode(old, std::ptr::null_mut());
        }
    }
    roots
}

fn previous_defaults(home: &Path) -> Vec<RootConfig> {
    ["Desktop", "Documents", "Downloads", "Pictures"]
        .into_iter()
        .map(|name| home.join(name))
        .filter(|p| p.is_dir())
        .map(|p| RootConfig {
            path: p.display().to_string(),
            enabled: true,
            mode: RootMode::NamesOnly,
        })
        .collect()
}

pub fn configure(s: &mut Settings, data: &Path, fresh: bool) -> anyhow::Result<()> {
    let marker = data.join("automatic-drives.json");
    let current = &s.indexing.roots;
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
    let previous = home.as_deref().map(previous_defaults).unwrap_or_default();
    if !fresh {
        if marker.exists() {
            let saved: Vec<RootConfig> = serde_json::from_slice(&std::fs::read(&marker)?).unwrap_or_default();
            if saved.is_empty() || current != &saved {
                return Ok(());
            }
        } else if !current.is_empty() && current != &previous {
            return Ok(());
        }
    }
    let mut next = drives();
    if next.is_empty() {
        if !fresh {
            return Ok(());
        }
        next = previous;
    }
    s.indexing.roots = next;
    let own = data.display().to_string();
    if !s.indexing.excluded_paths.contains(&own) {
        s.indexing.excluded_paths.push(own);
    }
    let serialized = serde_json::to_vec(&s.indexing.roots)?;
    if std::fs::read(&marker).ok().as_ref() != Some(&serialized) {
        std::fs::write(marker, serialized)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drive_defaults() {
        let roots = enumerate((1 << 2) | (1 << 4) | (1 << 25), |p| p != "E:\\");
        assert_eq!(
            roots.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
            ["C:\\", "Z:\\"]
        );
        assert!(roots.iter().all(|r| r.enabled && r.mode == RootMode::NamesOnly));
        let dir = std::env::temp_dir().join(format!("photon-drives-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let mut s = Settings::default();
        s.indexing.excluded_paths.push("keep".into());
        configure(&mut s, &dir, true).unwrap();
        assert!(!s.indexing.roots.is_empty());
        println!("detected {:?}", s.indexing.roots);
        assert!(s.indexing.excluded_paths.contains(&"keep".to_string()));
        s.indexing.roots[0].enabled = false;
        configure(&mut s, &dir, false).unwrap();
        assert!(!s.indexing.roots[0].enabled);
        std::fs::remove_file(dir.join("automatic-drives.json")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
