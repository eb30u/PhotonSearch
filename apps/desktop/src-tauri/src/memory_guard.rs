use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::c_void;
use std::os::windows::io::IntoRawHandle;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, Ordering::SeqCst};

#[link(name = "kernel32")]
extern "system" {
    fn VirtualAlloc(p: *mut c_void, n: usize, flags: u32, protect: u32) -> *mut c_void;
    fn VirtualFree(p: *mut c_void, n: usize, flags: u32) -> i32;
    fn WriteFile(h: *mut c_void, p: *const u8, n: u32, w: *mut u32, o: *mut c_void) -> i32;
    fn GetCurrentThreadId() -> u32;
    fn Sleep(ms: u32);
    fn RegisterApplicationRestart(args: *const u16, flags: u32) -> i32;
}

static RESERVE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static LOG: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

pub fn init(dir: &std::path::Path, production: bool) {
    // Committed but untouched pages provide headroom without growing the working set.
    unsafe {
        RESERVE.store(VirtualAlloc(null_mut(), 4 << 20, 0x3000, 4), SeqCst);
    }
    if let Ok(f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("memory-pressure.log"))
    {
        LOG.store(f.into_raw_handle(), SeqCst);
    }
    if production {
        let args: Vec<_> = "--autostart\0".encode_utf16().collect();
        // Allow Windows Error Reporting recovery only for crashes.
        unsafe {
            RegisterApplicationRestart(args.as_ptr(), 2 | 4 | 8);
        }
    }
}

// Never allocate, take Rust locks or format via the heap inside the allocator.
#[cold]
fn recover(size: usize, mut retry: impl FnMut() -> *mut u8) -> *mut u8 {
    let reserve = RESERVE.swap(null_mut(), SeqCst);
    if !reserve.is_null() {
        unsafe {
            VirtualFree(reserve, 0, 0x8000);
        }
    }
    let mut result = null_mut();
    for delay in [0, 40, 160, 400] {
        if delay != 0 {
            unsafe {
                Sleep(delay);
            }
        }
        result = retry();
        if !result.is_null() {
            break;
        }
    }
    let h = LOG.load(SeqCst);
    if !h.is_null() {
        let mut line = *b"bytes=0x0000000000000000 tid=0x00000000 ok=0\r\n";
        for (mut value, end, n) in [(size, 24, 16), (unsafe { GetCurrentThreadId() } as usize, 39, 8)] {
            for i in 0..n {
                line[end - 1 - i] = b"0123456789abcdef"[value & 15];
                value >>= 4;
            }
        }
        if !result.is_null() {
            line[43] = b'1';
        }
        let mut written = 0;
        unsafe {
            WriteFile(h, line.as_ptr(), line.len() as u32, &mut written, null_mut());
        }
    }
    result
}
struct Guard;
#[global_allocator]
static ALLOCATOR: Guard = Guard;
unsafe impl GlobalAlloc for Guard {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = System.alloc(l);
        if p.is_null() {
            recover(l.size(), || System.alloc(l))
        } else {
            p
        }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = System.alloc_zeroed(l);
        if p.is_null() {
            recover(l.size(), || System.alloc_zeroed(l))
        } else {
            p
        }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        let q = System.realloc(p, l, n);
        if q.is_null() {
            recover(n, || System.realloc(p, l, n))
        } else {
            q
        }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        System.dealloc(p, l)
    }
}

#[test]
fn transient_and_persistent_failure() {
    let dir = std::env::current_dir().unwrap();
    init(&dir, false);
    assert!(!RESERVE.load(SeqCst).is_null());
    let mut count = 0;
    let mut byte = 0u8;
    let ptr = &mut byte as *mut u8;
    assert_eq!(
        recover(1024, || {
            count += 1;
            if count == 2 {
                ptr
            } else {
                null_mut()
            }
        }),
        ptr
    );
    assert!(RESERVE.load(SeqCst).is_null());
    assert_eq!(count, 2);
    assert!(recover(2048, null_mut).is_null());
}
