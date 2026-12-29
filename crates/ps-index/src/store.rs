//! Contiguous append-only storage. Large buffers use a private, delete-on-close
//! file so Windows can discard cold pages without paging out private heap data.
use memmap2::MmapRaw;
use std::{
    mem::size_of,
    ops::{Deref, DerefMut},
};

pub(crate) struct Store<T: Copy> {
    heap: Vec<T>,
    mapped: Option<MmapRaw>,
    used: usize,
    fallback: bool,
}
impl<T: Copy> Default for Store<T> {
    fn default() -> Self {
        Self::with_capacity(0)
    }
}
impl<T: Copy> std::fmt::Debug for Store<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("len", &self.len())
            .field("mapped", &self.mapped.is_some())
            .finish()
    }
}
#[cfg(windows)]
fn backing(bytes: usize) -> std::io::Result<MmapRaw> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    static ID: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "photon-{}-{}.psmap",
        std::process::id(),
        ID.fetch_add(1, Ordering::Relaxed)
    ));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(0x04000000)
        .open(path)?;
    file.set_len(bytes as u64)?;
    // No other process can open or truncate this file. The view holds the
    // section alive after the file handle closes (FILE_FLAG_DELETE_ON_CLOSE).
    MmapRaw::map_raw(&file)
}
#[cfg(not(windows))]
fn backing(_: usize) -> std::io::Result<MmapRaw> {
    Err(std::io::ErrorKind::Unsupported.into())
}

impl<T: Copy> Store<T> {
    pub(crate) fn with_capacity(n: usize) -> Self {
        let mut s = Self {
            heap: Vec::new(),
            mapped: None,
            used: 0,
            fallback: false,
        };
        if n > 0 {
            s.reserve_for(n);
        }
        s
    }
    #[cold]
    fn reserve_for(&mut self, n: usize) {
        let bytes = n.checked_mul(size_of::<T>()).unwrap();
        if !self.fallback && bytes >= 2 * 1024 * 1024 && bytes <= isize::MAX as usize {
            let target = if let Some(old) = &self.mapped {
                bytes.max(old.len().saturating_mul(2))
            } else {
                bytes + bytes / 8
            };
            if let Ok(m) = backing(target) {
                let ptr = m.as_mut_ptr().cast::<T>();
                if ptr.is_aligned() {
                    // The new file is disjoint and sized for at least n items.
                    unsafe {
                        std::ptr::copy_nonoverlapping(self.as_ptr(), ptr, self.len());
                    }
                    self.used = self.len();
                    self.mapped = Some(m);
                    self.heap = Vec::new();
                    return;
                }
            }
            self.fallback = true;
        }
        if self.mapped.is_some() {
            self.heap = self.to_vec();
            self.mapped = None;
        }
        self.heap.reserve(n - self.heap.len());
    }
    pub(crate) fn push(&mut self, t: T) {
        self.extend_from_slice(std::slice::from_ref(&t));
    }
    pub(crate) fn extend_from_slice(&mut self, items: &[T]) {
        let end = self.len().checked_add(items.len()).unwrap();
        let cap = self
            .mapped
            .as_ref()
            .map_or(self.heap.capacity(), |m| m.len() / size_of::<T>());
        if end > cap {
            self.reserve_for(end);
        }
        if let Some(m) = &mut self.mapped {
            // Only the initialized prefix is visible. T is Copy, the mapping
            // is aligned and uniquely borrowed, and end <= capacity.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    items.as_ptr(),
                    m.as_mut_ptr().cast::<T>().add(self.used),
                    items.len(),
                );
            }
            self.used = end;
        } else {
            self.heap.extend_from_slice(items);
        }
    }
}
impl<T: Copy> Deref for Store<T> {
    type Target = [T];
    #[inline]
    fn deref(&self) -> &[T] {
        match &self.mapped {
            Some(m) => unsafe { std::slice::from_raw_parts(m.as_ptr().cast(), self.used) },
            None => &self.heap,
        }
    }
}
impl<T: Copy> DerefMut for Store<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        match &mut self.mapped {
            Some(m) => unsafe { std::slice::from_raw_parts_mut(m.as_mut_ptr().cast(), self.used) },
            None => &mut self.heap,
        }
    }
}
#[cfg(all(test, windows))]
#[test]
fn mapped_growth() {
    let mut s = Store::default();
    for i in 0..800000u64 {
        s.push(i);
    }
    assert!(s.mapped.is_some());
    s[12] = 91;
    assert_eq!(s[12], 91);
    assert_eq!(s[799999], 799999);
}
