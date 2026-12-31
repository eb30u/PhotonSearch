//! ProtonSearch v2 Tauri shell. OWNER: L0 (lead).
//!
//! Wires the Rust engine to the WebView UI, owns window/hotkey/tray lifecycle
//! and executes structured actions. No shell string interpolation and no
//! network access live here.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod plugin_store;
mod plugins;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

mod monitors;

use ps_core::{Engine, EngineConfig};
use ps_ipc::{
    ActionSpec, ActivityItem, ActivityQuery, 
    EngineStatus, IndexCommand, LauncherMode, MonitorInfo, NativeCommand,
    OpenOutcome, SearchRequest, SearchResponse, Settings, SettingsPatch,
};
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, WebviewWindow, WebviewWindowBuilder,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

const ISLAND_LABEL: &str = "island";
const ISLAND_DEFAULT_WIDTH: f64 = 520.0;
const ISLAND_DEFAULT_HEIGHT: f64 = 66.0;
/// Transparent room around the island surface so the V9 layered shadow is not
/// clipped by native window edges (design G0-B gap: L0).
const ISLAND_SHADOW_PAD: f64 = 112.0;

/// Performance instrumentation is opt-in (zero cost when unset). Used by the
/// benchmark harness to split Win32-visible, first-pixel and paint timings.
static PERF_INVOKE_EPOCH_MS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
/// Cancels a pending island safety-hide when the island is re-summoned.
static ISLAND_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn perf_hooks_enabled() -> bool {
    std::env::var("PROTONSEARCH_PERF_HOOKS")
        .map(|value| value == "1")
        .unwrap_or(false)
}

fn epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn perf_log_app(app: &AppHandle, label: &str, epoch: i64) {
    if !perf_hooks_enabled() {
        return;
    }
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    let path = state.data_dir.join("perf-marks.jsonl");
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        use std::io::Write;
        let _ = writeln!(
            file,
            r#"{{"label":"{label}","epochMs":{epoch},"writtenAt":{}}}"#,
            epoch_ms()
        );
    }
}

/// Perf-hook-only watchdog: posts a no-op to the UI thread every 10 ms and writes a
/// `ui-stall-<ms>ms` mark (>= 30 ms) so blocking commands show up in perf-marks.jsonl.
fn start_ui_stall_probe(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let pending = Arc::new(std::sync::atomic::AtomicBool::new(false));
        loop {
            std::thread::sleep(std::time::Duration::from_millis(10));
            if pending.load(std::sync::atomic::Ordering::SeqCst) {
                continue;
            }
            pending.store(true, std::sync::atomic::Ordering::SeqCst);
            let sent = std::time::Instant::now();
            let (flag, handle) = (pending.clone(), app.clone());
            if app
                .run_on_main_thread(move || {
                    let ms = sent.elapsed().as_millis() as i64;
                    flag.store(false, std::sync::atomic::Ordering::SeqCst);
                    if ms >= 30 {
                        perf_log_app(&handle, &format!("ui-stall-{ms}ms"), epoch_ms());
                    }
                })
                .is_err()
            {
                break;
            }
        }
    });
}

#[tauri::command]
fn perf_mark(app: AppHandle, label: String, epoch_ms: i64) -> Result<(), String> {
    perf_log_app(&app, &label, epoch_ms);
    Ok(())
}
struct AppState {
    engine: Arc<Engine>,
    data_dir: PathBuf,
}

/// How much to shrink the UI so it fits a small screen: 1.0 on a work area of at least
/// 1536 x 864 logical pixels, down to 0.85 below that. Never enlarges: Windows' display
/// scaling already sizes the UI for big and high-DPI screens.
fn ui_scale(logical_width: f64, logical_height: f64) -> f64 {
    (logical_width / 1536.0).min(logical_height / 864.0).clamp(0.85, 1.0)
}

fn place_island(app: &AppHandle, win: &WebviewWindow, width: f64, height: f64) {
    let settings = app.state::<AppState>().engine.settings();
    let placement = settings.launcher.island.placement.clone();
    let monitors = monitors::enumerate();
    let monitor = monitors
        .iter()
        .find(|m| placement.monitor.as_deref() == Some(m.id.as_str()))
        .or_else(|| monitors.iter().find(|m| m.primary))
        .or_else(|| monitors.first());
    let (mx, my, mw, mh, scale) = match monitor {
        Some(m) => (
            m.work_x as f64,
            m.work_y as f64,
            m.work_width as f64,
            m.work_height as f64,
            m.scale_factor,
        ),
        None => {
            let cursor = app.cursor_position().unwrap_or(PhysicalPosition::new(0.0, 0.0));
            (
                0.0,
                0.0,
                cursor.x.max(1920.0),
                (cursor.y + 1080.0).max(1080.0),
                1.0,
            )
        }
    };
    let pad = ISLAND_SHADOW_PAD;
    // The page is zoomed to the monitor's UI scale (same apparent size on every screen);
    // width/height and the clamps below are page pixels, the window is zoom times larger.
    let zoom = ui_scale(mw / scale, mh / scale);
    let _ = win.set_zoom(zoom);
    // The surface keeps its V9 size; the native window adds transparent padding
    // around it so the shadow renders instead of being cut at the window edge.
    // Clamp the surface into the monitor so an oversized card cannot escape.
    let max_surface_w = (mw / scale / zoom - 16.0).max(240.0);
    let max_surface_h = (mh / scale / zoom - 16.0).max(40.0);
    let surface_w = width.clamp(240.0, max_surface_w);
    let surface_h = height.clamp(40.0, max_surface_h);
    let pw = surface_w * zoom * scale;
    let ph = surface_h * zoom * scale;
    let (fx, fy) = match placement.anchor {
        ps_ipc::IslandAnchor::TopLeft => (0.0, 0.0),
        ps_ipc::IslandAnchor::TopCenter => (0.5, 0.0),
        ps_ipc::IslandAnchor::TopRight => (1.0, 0.0),
        ps_ipc::IslandAnchor::CenterLeft => (0.0, 0.5),
        ps_ipc::IslandAnchor::Center => (0.5, 0.5),
        ps_ipc::IslandAnchor::CenterRight => (1.0, 0.5),
        ps_ipc::IslandAnchor::BottomLeft => (0.0, 1.0),
        ps_ipc::IslandAnchor::BottomCenter => (0.5, 1.0),
        ps_ipc::IslandAnchor::BottomRight => (1.0, 1.0),
    };
    let off_x = placement.offset_x as f64 * scale;
    let off_y = placement.offset_y as f64 * scale;
    let mut surface_x = mx + ((mw - pw) * fx) + off_x;
    let mut surface_y = my + ((mh - ph) * fy) + off_y;
    // Always keep the surface reachable: with keepInWorkArea the taskbar is
    // excluded; without it the monitor bounds still apply (never unreachable).
    let margin = if placement.keep_in_work_area { 8.0 } else { 0.0 };
    let min_x = mx + margin;
    let max_x = (mx + mw - pw - margin).max(min_x);
    let min_y = my + margin;
    let max_y = (my + mh - ph - margin).max(min_y);
    surface_x = surface_x.clamp(min_x, max_x);
    surface_y = surface_y.clamp(min_y, max_y);
    let pad_px = pad * zoom * scale;
    let window_w = (surface_w + pad * 2.0) * zoom;
    let window_h = (surface_h + pad * 2.0) * zoom;
    let _ = win.set_size(LogicalSize::new(window_w, window_h));
    let _ = win.set_position(PhysicalPosition::new(
        (surface_x - pad_px) as i32,
        (surface_y - pad_px) as i32,
    ));
}

fn hide_island_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(ISLAND_LABEL) {
        set_webview_memory_level(&win, true);
        let _ = win.hide();
        let _ = win.emit("island:hidden", ());
    }
}

fn show_island_window(app: &AppHandle) {
    let win = match ensure_island_window(app) {
        Ok(win) => win,
        Err(err) => {
            eprintln!("[window] failed to create island: {err}");
            return;
        }
    };
    ISLAND_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let scale = win.scale_factor().unwrap_or(1.0);
    let window_size = win
        .inner_size()
        .map(|s| (s.width as f64 / scale, s.height as f64 / scale))
        .unwrap_or((
            ISLAND_DEFAULT_WIDTH + ISLAND_SHADOW_PAD * 2.0,
            ISLAND_DEFAULT_HEIGHT + ISLAND_SHADOW_PAD * 2.0,
        ));
    place_island(
        app,
        &win,
        (window_size.0 - ISLAND_SHADOW_PAD * 2.0).max(240.0),
        (window_size.1 - ISLAND_SHADOW_PAD * 2.0).max(40.0),
    );
    set_webview_memory_level(&win, false);
    let _ = win.show();
    // Mark the Win32-visible instant before focus bookkeeping.
    let invoke = PERF_INVOKE_EPOCH_MS.load(std::sync::atomic::Ordering::SeqCst);
    if perf_hooks_enabled() {
        perf_log_app(app, "island-window-shown", epoch_ms());
        let _ = win.emit(
            "perf:show",
            serde_json::json!({ "mode": "island", "invokeEpochMs": invoke }),
        );
    }
    focus_window(&win);
    let _ = win.emit("island:shown", ());
}

fn toggle_island(app: &AppHandle) {
    let Ok(win) = ensure_island_window(app) else {
        return;
    };
    let visible = win.is_visible().unwrap_or(false);
    let focused = win.is_focused().unwrap_or(false);
    if visible && focused {
        dismiss_island(&win);
    } else {
        show_island_window(app);
    }
}

/// Ask the island to play its exit animation; the frontend then calls hide_island.
/// Safety net: if the renderer is wedged the window must still disappear, but
/// never hide an island that was re-summoned in the meantime.
fn dismiss_island(win: &WebviewWindow) {
    let _ = win.emit("island:dismiss", ());
    let generation = ISLAND_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let handle = win.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(600));
        if ISLAND_GENERATION.load(std::sync::atomic::Ordering::SeqCst) == generation {
            set_webview_memory_level(&handle, true);
            let _ = handle.hide();
            let _ = handle.emit("island:hidden", ());
        }
    });
}

/// Bring a window to the front and put keyboard focus inside its webview.
/// WebView2 does not take focus from the window's own WM_SETFOCUS until it has
/// been clicked once, so a freshly started app showed its search box but ignored
/// typing and never reported losing focus. Focusing wry's container child hands
/// real Win32 focus to the webview.
fn focus_window(win: &WebviewWindow) {
    let _ = win.set_focus();
    #[cfg(windows)]
    if let Ok(hwnd) = win.hwnd() {
        let raw = hwnd.0 as isize;
        let _ = win.run_on_main_thread(move || unsafe {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
            use windows::Win32::UI::WindowsAndMessaging::{GetWindow, GW_CHILD};
            let top = HWND(raw as _);
            // Only when focus is stuck on the frame: re-focusing a webview that
            // already has it would bounce focus and read as a focus loss.
            if GetFocus() == top {
                if let Ok(child) = GetWindow(top, GW_CHILD) {
                    let _ = SetFocus(child);
                }
            }
        });
    }
}

fn toggle_primary_launcher(app: &AppHandle) {
    PERF_INVOKE_EPOCH_MS.store(epoch_ms(), std::sync::atomic::Ordering::SeqCst);
    toggle_island(app);
}

fn show_primary_launcher(app: &AppHandle) {
    show_island_window(app);
}

static WINDOW_BUILD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn dispatch_window_action(app: &AppHandle, action: fn(&AppHandle)) {
    let app = app.clone();
    std::thread::spawn(move || action(&app));
}

/// The embedded app icon (PNG). Used for both windows so the title bar and
/// taskbar entries are never blank, independent of bundle icon resolution.
fn window_icon() -> tauri::Result<tauri::image::Image<'static>> {
    tauri::image::Image::from_bytes(include_bytes!("../icons/32x32.png"))
        .map_err(|err| tauri::Error::AssetNotFound(err.to_string()))
}

/// WebView2 switches for every window (WebView2 requires the same set on all of them).
/// Memory: the WebView2 GPU process alone held 300-700 MB while the island was open
/// (graphics device, shader caches and per-effect buffers), measured card by card.
/// The island and main window are small and static, so drawing them on the CPU costs
/// ~15 MB instead, keeps 120 fps card switches, transparency and the WebGL P.AI wave
/// (software WebGL). Capping Chromium's GPU memory budget instead made no difference.
fn cdp_browser_args() -> Option<String> {
    // Tauri's defaults, which passing any switches replaces.
    let mut args = String::from(
        "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --disable-gpu --disable-gpu-compositing --js-flags=--optimize-for-size --num-raster-threads=1 --default-tile-width=128 --default-tile-height=128",
    );
    // Debug builds only: a release binary must never expose a CDP socket.
    if cfg!(debug_assertions) {
        if let Some(port) = std::env::var("PROTONSEARCH_CDP_PORT")
            .ok()
            .filter(|port| port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty())
        {
            args.push_str(&format!(" --remote-debugging-port={port}"));
        }
    }
    Some(args)
}

/// When PROTONSEARCH_DATA_DIR is set (portable install / E2E sandbox), keep
/// WebView2 profile inside it instead of %LOCALAPPDATA%\<identifier>.
fn webview_data_dir() -> Option<PathBuf> {
    std::env::var_os("PROTONSEARCH_DATA_DIR")
        .filter(|dir| !dir.is_empty())
        .map(|dir| PathBuf::from(dir).join("webview2"))
}

/// DISABLED (hang fix): calling WebView2 `SetMemoryUsageTargetLevel` through
/// wry's `with_webview` around window creation/show can block the UI thread
/// before the controller is ready, leaving the window "Not Responding" on the
/// first launch. Keep the call site for a future safe implementation that runs
/// only after the page loads and off the main thread.
fn set_webview_memory_level(_win: &WebviewWindow, _low: bool) {}

/// Release builds have no console: when a window cannot be created (WebView2
/// failing to start is the usual cause) say so once, instead of leaving a tray
/// icon whose hotkey only spins the cursor.
fn report_window_failure(err: &tauri::Error) {
    static REPORTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if REPORTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let err_str = err.to_string();
    let text = if err_str.contains("0x800700AA") || err_str.contains("requested resource is in use") {
        format!(
            "ProtonSearch could not open its window.\n\n{err}\n\nAnother instance of ProtonSearch is already running in the background and holding the profile lock. Please open Task Manager, end any running ProtonSearch processes, and launch again."
        )
    } else {
        format!(
            "ProtonSearch could not open its window.\n\n{err}\n\nThis usually means WebView2 cannot write its profile, for example when ProtonSearch.exe runs from a sandboxed (low-integrity) folder. Copy it to a normal folder or install it, then start it again."
        )
    };
    // Own thread: the message box is modal and callers must not block on it.
    #[cfg(windows)]
    std::thread::spawn(move || unsafe {
        use windows::core::{w, HSTRING};
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let _ = MessageBoxW(
            None,
            &HSTRING::from(text),
            w!("ProtonSearch"),
            MB_OK | MB_ICONERROR,
        );
    });
}

fn build_island_window(app: &AppHandle) -> tauri::Result<WebviewWindow> {
    let cdp = cdp_browser_args();
    let webview_dir = webview_data_dir();
    let mut builder =
        WebviewWindowBuilder::new(app, ISLAND_LABEL, tauri::WebviewUrl::App("index.html".into()))
            .title("ProtonSearch Island")
            .inner_size(
                ISLAND_DEFAULT_WIDTH + ISLAND_SHADOW_PAD * 2.0,
                ISLAND_DEFAULT_HEIGHT + ISLAND_SHADOW_PAD * 2.0,
            )
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .resizable(false)
            .visible(false)
            .focused(false);
    if let Some(args) = &cdp {
        builder = builder.additional_browser_args(args);
    }
    if let Some(dir) = &webview_dir {
        builder = builder.data_directory(dir.clone());
    }
    let island = builder.build()?;
    let _ = island.set_icon(window_icon()?);
    set_webview_memory_level(&island, true);
    place_island(app, &island, ISLAND_DEFAULT_WIDTH, ISLAND_DEFAULT_HEIGHT);
    let app_for_focus = app.clone();
    let island_for_focus = island.clone();
    island.on_window_event(move |event| {
        if let tauri::WindowEvent::Focused(false) = event {
            let hide = app_for_focus
                .try_state::<AppState>()
                .map(|state| state.engine.settings().launcher.island.hide_on_focus_loss)
                .unwrap_or(true);
            if hide {
                // Animated like every other dismissal instead of vanishing.
                dismiss_island(&island_for_focus);
            }
        }
    });
    Ok(island)
}

fn ensure_island_window(app: &AppHandle) -> tauri::Result<WebviewWindow> {
    let _guard = WINDOW_BUILD_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    if let Some(window) = app.get_webview_window(ISLAND_LABEL) {
        return Ok(window);
    }
    build_island_window(app).inspect_err(report_window_failure)
}

/// One working-set trim per hidden session. Track the generation as well as
/// visibility so a quick summon between samples is not missed.
#[cfg(windows)]
fn trim_idle_memory_loop(app: AppHandle) {
    std::thread::spawn(move || {
        let mut last = 0;
        let mut ticks = 0u8;
        loop {
            std::thread::sleep(std::time::Duration::from_secs(2));
            let generation = ISLAND_GENERATION.load(Ordering::SeqCst);
            if generation == 0 { continue; }
            if last != generation {
                ticks = 0;
                last = generation;
            }
            if ticks >= 4 { continue; }
            if app.webview_windows().values().any(|win| win.is_visible().unwrap_or(true)) {
                ticks = 0;
            } else {
                ticks += 1;
                if ticks == 4 { trim_process_tree(); }
            }
        }
    });
}

#[cfg(windows)]
fn trim_process_tree() {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_SET_QUOTA};
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return };
        let mut pairs = Vec::new();
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                pairs.push((entry.th32ProcessID, entry.th32ParentProcessID));
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
        let mut tree = vec![std::process::id()];
        let mut index = 0;
        while index < tree.len() {
            let parent = tree[index];
            for &(pid, ppid) in &pairs {
                if ppid == parent && !tree.contains(&pid) {
                    tree.push(pid);
                }
            }
            index += 1;
        }
        for pid in tree {
            if let Ok(handle) = OpenProcess(PROCESS_SET_QUOTA | PROCESS_QUERY_INFORMATION, false, pid) {
                let _ = K32EmptyWorkingSet(handle);
                let _ = CloseHandle(handle);
            }
        }
    }
}

fn engine_config(data_dir: PathBuf) -> EngineConfig {
    let legacy = ps_core::paths::legacy_data_dir().join("file_index.db");
    EngineConfig {
        data_dir,
        legacy_db: if legacy.exists() { Some(legacy) } else { None },
        version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

/// Run blocking native/IO work off the UI thread. Sync Tauri commands execute on the
/// main thread, so anything touching Windows APIs, SQLite or child processes must go
/// through here or it freezes every window (BUG-R3-02).
async fn run_blocking<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(job)
        .await
        .map_err(|e| format!("background task failed: {e}"))
}

/// Native controls (Core Audio, DDC/CI, WLAN, radios) were implicitly serialized by the UI
/// thread; keep them one-at-a-time now that they run on the blocking pool.
static NATIVE_CONTROLS: Mutex<()> = Mutex::new(());

async fn run_native<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    run_blocking(move || {
        let _guard = NATIVE_CONTROLS.lock().unwrap_or_else(|e| e.into_inner());
        job()
    })
    .await
}

#[tauri::command]
async fn search(state: tauri::State<'_, AppState>, req: SearchRequest) -> Result<SearchResponse, String> {
    let engine = state.engine.clone();
    let response = tauri::async_runtime::spawn_blocking(move || engine.search(&req))
        .await
        .map_err(|e| format!("search task failed: {e}"))?;
    Ok(response)
}

#[tauri::command]
async fn open_result(state: tauri::State<'_, AppState>, action: ActionSpec) -> Result<OpenOutcome, String> {
    let engine = state.engine.clone();
    Ok(
        tauri::async_runtime::spawn_blocking(move || engine.execute_action(action))
            .await
            .map_err(|e| format!("action task failed: {e}"))?,
    )
}

/// Second step of the destructive-action confirmation handshake. The engine
/// only accepts the command it asked about within 15 seconds.
#[tauri::command]
fn confirm_native_action(state: tauri::State<'_, AppState>, command: NativeCommand) -> OpenOutcome {
    state.engine.confirm_destructive(command)
}

static DISK_JOB: AtomicUsize = AtomicUsize::new(0);

#[tauri::command]
fn stop_disk_search() {
    DISK_JOB.fetch_add(1, Ordering::SeqCst);
}

#[tauri::command]
async fn disk_search(
    state: tauri::State<'_, AppState>, query: String, scope: ps_ipc::SearchScope,
    updates: tauri::ipc::Channel<Vec<ps_ipc::SearchResult>>,
) -> Result<(), String> {
    let engine = state.engine.clone();
    let job = DISK_JOB.fetch_add(1, Ordering::SeqCst) + 1;
    tauri::async_runtime::spawn_blocking(move || {
        let cancelled = || DISK_JOB.load(Ordering::SeqCst) != job;
        engine.disk_search(&query, scope, cancelled, |rows| !cancelled() && updates.send(rows).is_ok()).map_err(|e|e.to_string())
    }).await.map_err(|e|e.to_string())?
}

#[tauri::command]
fn index_revision(state: tauri::State<'_, AppState>) -> i64 {
    state.engine.index_revision()
}

#[tauri::command]
async fn get_status(state: tauri::State<'_, AppState>) -> Result<EngineStatus, String> {
    let engine = state.engine.clone();
    tauri::async_runtime::spawn_blocking(move || engine.status())
        .await
        .map_err(|e| format!("status task failed: {e}"))
}

#[tauri::command]
fn get_settings(state: tauri::State<'_, AppState>) -> Settings {
    state.engine.settings()
}

fn validate_settings(settings: &Settings) -> Result<(), String> {
    use std::collections::HashSet;
    let island = &settings.launcher.island;
    // Every known card exactly once (the list grows as cards are added).
    if island.cards.len() != ps_ipc::default_island_cards().iter().filter(|c| c.id != ps_ipc::IslandCardId::Clipboard).count() {
        return Err("The island card list is incomplete.".into());
    }
    let mut seen = HashSet::new();
    for card in &island.cards {
        if !seen.insert(card.id) {
            return Err("Duplicate island card in the card order.".into());
        }
    }
    if !island
        .cards
        .iter()
        .any(|card| card.id == island.default_card && card.enabled)
    {
        return Err("The default island card must be enabled.".into());
    }
    if island.placement.offset_x.abs() > 2000 || island.placement.offset_y.abs() > 2000 {
        return Err("Island offsets must stay within +/-2000 px.".into());
    }
    let clipboard = &settings.clipboard;
    if clipboard.retention_days > 3650 {
        return Err("Clipboard retention must be 0-3650 days.".into());
    }
    if clipboard.max_items < 10 || clipboard.max_items > 100_000 {
        return Err("Clipboard history must keep between 10 and 100000 items.".into());
    }
    Ok(())
}

#[tauri::command]
async fn update_settings(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    patch: SettingsPatch,
) -> Result<Settings, String> {
    let previous = state.engine.settings();
    let mut candidate = previous.clone();
    candidate.apply(&patch);
    validate_settings(&candidate)?;
    let settings = state.engine.update_settings(patch).map_err(|e| e.to_string())?;

    // The island window is prewarmed and keeps its own copy; it re-reads on this event.
    let _ = app.emit("settings:changed", settings.clone());
    // Settings may change roots/depth/pause; restarting is idempotent.
    if !settings.indexing.paused {
        std::sync::Arc::clone(&state.engine).spawn_background();
    }
    // Launcher mode / island placement changes take effect without a restart.
    if previous.launcher != settings.launcher {
        if let Some(win) = app.get_webview_window(ISLAND_LABEL) {
            let scale = win.scale_factor().unwrap_or(1.0);
            let size = win
                .inner_size()
                .map(|s| (s.width as f64 / scale, s.height as f64 / scale))
                .unwrap_or((
                    ISLAND_DEFAULT_WIDTH + ISLAND_SHADOW_PAD * 2.0,
                    ISLAND_DEFAULT_HEIGHT + ISLAND_SHADOW_PAD * 2.0,
                ));
            place_island(
                &app,
                &win,
                (size.0 - ISLAND_SHADOW_PAD * 2.0).max(240.0),
                (size.1 - ISLAND_SHADOW_PAD * 2.0).max(40.0),
            );
        }
    }
    Ok(settings)
}

#[tauri::command]
async fn get_activity(
    state: tauri::State<'_, AppState>,
    query: Option<ActivityQuery>,
) -> Result<Vec<ActivityItem>, String> {
    let engine = state.engine.clone();
    let query = query.unwrap_or(ActivityQuery {
        limit: 50,
        since: None,
        kinds: Vec::new(),
    });
    tauri::async_runtime::spawn_blocking(move || engine.activity(query))
        .await
        .map_err(|e| format!("activity task failed: {e}"))
}

#[tauri::command]
async fn pick_folder(app: AppHandle) -> Result<Option<String>, String> {
    let owner = app
        .get_webview_window(ISLAND_LABEL)
        .and_then(|w| w.hwnd().ok())
        .map(|h| h.0 as isize)
        .unwrap_or(0);
    run_blocking(move || unsafe {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        };
        use windows::Win32::UI::Shell::{
            FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
        };
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let result = (|| -> windows::core::Result<Option<String>> {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
            if dialog.Show(HWND(owner as _)).is_err() {
                return Ok(None); // cancelled
            }
            let raw = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = raw.to_string().ok();
            CoTaskMemFree(Some(raw.0 as _));
            Ok(path)
        })();
        if init {
            CoUninitialize();
        }
        result.map_err(|e| e.to_string())
    })
    .await?
}

/// Opens Windows language settings, where the OCR language for Windows OCR is added.
#[tauri::command]
fn index_command(state: tauri::State<'_, AppState>, command: IndexCommand) -> Result<(), String> {
    state.engine.index_command(command).map_err(|e| e.to_string())?;
    if matches!(
        command,
        IndexCommand::Resume
            | IndexCommand::Rebuild
            | IndexCommand::RebuildContent
            | IndexCommand::RebuildOcr
            | IndexCommand::Refresh
    ) {
        std::sync::Arc::clone(&state.engine).spawn_background();
    }
    Ok(())
}

#[tauri::command]
fn quit_app(app: AppHandle, state: tauri::State<'_, AppState>) {
    let _ = state.engine.index_command(IndexCommand::Shutdown);
    app.exit(0);
}

#[tauri::command]
async fn get_media_status() -> Result<serde_json::Value, String> {
    run_native(|| {
        let media = ps_windows::media_session();
        let capability = match &media {
            Ok(_) => ps_ipc::ControlCapability::supported(),
            Err(error) => ps_ipc::ControlCapability::unsupported(&format!("{error:#}")),
        };
        serde_json::json!({
            "mediaCapability": capability,
            "media": media.ok().flatten().map(media_info),
            "audioOutputs": ps_windows::list_audio_outputs().unwrap_or_default().into_iter()
                .map(|d| ps_ipc::AudioDeviceInfo { id: d.id, name: d.name, is_default: d.is_default })
                .collect::<Vec<_>>(),
            "defaultAudioId": ps_windows::default_audio_output().ok().map(|d| d.id)
        })
    }).await
}

fn media_info(session: ps_windows::MediaSession) -> ps_ipc::MediaSessionInfo {
    ps_ipc::MediaSessionInfo {
        title: session.title,
        artist: session.artist,
        album: session.album,
        artwork_data_url: session.artwork_data_url,
        playing: session.playing,
        position_ms: session.position_ms,
        duration_ms: session.duration_ms,
        can_seek: session.can_seek,
        can_shuffle: false,
        shuffle: false,
        can_repeat: false,
        repeat: false,
        app_id: session.app_id,
    }
}

/// Windows' live notification feed merged with ProtonSearch's own stored
/// notifications, newest first. System entries carry a "win:" id so dismissing
/// one goes back to Windows; they are read through, never stored.
fn notification_feed(db_path: &std::path::Path, limit: usize) -> Vec<ps_ipc::AppNotification> {
    let mut items: Vec<ps_ipc::AppNotification> = ps_windows::system_notifications(limit)
        .unwrap_or_default()
        .into_iter()
        .map(|entry| ps_ipc::AppNotification {
            id: format!("win:{}", entry.id),
            title: entry.title,
            body: entry.body,
            source: if entry.app.is_empty() {
                "Windows".to_string()
            } else {
                entry.app
            },
            created_at: entry.created_ms,
            read: false,
        })
        .collect();
    items.extend(
        ps_sources::notifications::list(db_path, limit, false)
            .into_iter()
            .map(|entry| ps_ipc::AppNotification {
                id: entry.id.to_string(),
                title: entry.title,
                body: entry.body,
                source: entry.source,
                created_at: entry.timestamp_ms,
                read: entry.read,
            }),
    );
    items.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    items.truncate(limit);
    items
}

#[tauri::command]
async fn get_media_session() -> Result<Option<ps_ipc::MediaSessionInfo>, String> {
    run_blocking(|| {
        ps_windows::media_session()
            .map(|session| session.map(media_info))
            .map_err(|error| format!("{error:#}"))
    })
    .await?
}

#[tauri::command]
fn plugins_list(state: tauri::State<'_, AppState>) -> Vec<plugins::PluginInfo> {
    plugins::list(&state.data_dir)
}

#[tauri::command]
fn plugin_source(state: tauri::State<'_, AppState>, id: String, file: String) -> Result<String, String> {
    plugins::source(&state.data_dir, &id, &file)
}

/// Serves a plugin's card page at http://pscard.localhost/<id>/<file>. It gets its own
/// strict policy: inline script and style only, no network, no other origins. The island
/// shows it in an iframe sandboxed without same-origin, so it can't reach the app.
fn plugin_card_response(app: &AppHandle, path: &str) -> tauri::http::Response<Vec<u8>> {
    let mut parts = path.trim_start_matches('/').splitn(2, '/');
    let (id, file) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let page = if file.ends_with(".html") {
        app.try_state::<AppState>().ok_or_else(|| "starting".to_string()).and_then(|state| plugins::source(&state.data_dir, id, file))
    } else {
        Err("not a card".to_string())
    };
    match page {
        Ok(html) => tauri::http::Response::builder()
            .header("Content-Type", "text/html; charset=utf-8")
            .header(
                "Content-Security-Policy",
                "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; font-src data:",
            )
            .body(html.into_bytes())
            .unwrap(),
        Err(error) => tauri::http::Response::builder().status(404).body(error.into_bytes()).unwrap(),
    }
}

/// Every window reloads its plugins on plugins:changed.
fn plugins_changed(app: &AppHandle, result: Result<Vec<plugins::PluginInfo>, String>) -> Result<Vec<plugins::PluginInfo>, String> {
    if result.is_ok() {
        let _ = app.emit("plugins:changed", ());
    }
    result
}

#[tauri::command]
fn plugin_set_enabled(app: AppHandle, state: tauri::State<'_, AppState>, id: String, enabled: bool) -> Result<Vec<plugins::PluginInfo>, String> {
    plugins_changed(&app, plugins::set_enabled(&state.data_dir, &id, enabled))
}

#[tauri::command]
fn plugin_set_config(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    id: String,
    values: std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<Vec<plugins::PluginInfo>, String> {
    plugins_changed(&app, plugins::set_config(&state.data_dir, &id, values))
}

/// Installs or updates a plugin from a folder the user picked.
#[tauri::command]
fn plugin_install(app: AppHandle, state: tauri::State<'_, AppState>, folder: String) -> Result<Vec<plugins::PluginInfo>, String> {
    plugins_changed(&app, plugins::install(&state.data_dir, Path::new(&folder)))
}

#[tauri::command]
async fn plugin_store_list(state: tauri::State<'_, AppState>) -> Result<Vec<plugin_store::Listing>, String> {
    let data_dir = state.data_dir.clone();
    run_blocking(move || plugin_store::list(&data_dir)).await?
}

#[tauri::command]
async fn plugin_store_install(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    id: String,
    approval: String,
) -> Result<Vec<plugins::PluginInfo>, String> {
    let data_dir = state.data_dir.clone();
    let result = run_blocking(move || plugin_store::install(&data_dir, &id, &approval)).await?;
    plugins_changed(&app, result)
}

#[tauri::command]
fn plugin_uninstall(app: AppHandle, state: tauri::State<'_, AppState>, id: String) -> Result<Vec<plugins::PluginInfo>, String> {
    plugins_changed(&app, plugins::uninstall(&state.data_dir, &id))
}

#[tauri::command]
async fn control_set_audio_output(device_id: String) -> Result<(), String> {
    run_blocking(move || {
        ps_windows::set_audio_output(&device_id)
            .map_err(|_| "Couldn't switch the audio output device.".to_string())
    })
    .await?
}

#[tauri::command]
async fn control_media(action: ps_ipc::MediaAction, position_ms: Option<u64>) -> Result<(), String> {
    let command = match action {
        ps_ipc::MediaAction::Play => ps_windows::MediaCommand::Play,
        ps_ipc::MediaAction::Pause => ps_windows::MediaCommand::Pause,
        ps_ipc::MediaAction::PlayPause => ps_windows::MediaCommand::PlayPause,
        ps_ipc::MediaAction::Next => ps_windows::MediaCommand::Next,
        ps_ipc::MediaAction::Previous => ps_windows::MediaCommand::Previous,
        ps_ipc::MediaAction::Seek => ps_windows::MediaCommand::Seek(
            position_ms.ok_or_else(|| "Seeking needs a position.".to_string())?,
        ),
        ps_ipc::MediaAction::Shuffle | ps_ipc::MediaAction::Repeat => {
            return Err("Shuffle and repeat can't be changed from here.".to_string());
        }
    };
    run_blocking(move || ps_windows::media_command(command).map_err(|error| format!("{error:#}"))).await?
}

#[tauri::command]
async fn show_local_toast(
    state: tauri::State<'_, AppState>,
    title: String,
    body: String,
) -> Result<(), String> {
    let data_dir = state.data_dir.clone();
    run_blocking(move || {
        let db_path = data_dir.join("index.db");
        ps_sources::notifications::add_and_maybe_toast(&db_path, &title, &body, "ProtonSearch", "local")
            .map(|_| ())
            .map_err(|_| "Couldn't store the notification.".to_string())
    })
    .await?
}

#[tauri::command]
async fn notifications_list(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<ps_ipc::AppNotification>, String> {
    let data_dir = state.data_dir.clone();
    run_blocking(move || notification_feed(&data_dir.join("index.db"), 50)).await
}

#[tauri::command]
async fn notifications_dismiss(
    state: tauri::State<'_, AppState>,
    notification_id: String,
) -> Result<(), String> {
    if let Some(system_id) = notification_id.strip_prefix("win:") {
        let id: u32 = system_id
            .parse()
            .map_err(|_| "Unknown notification.".to_string())?;
        return run_blocking(move || {
            ps_windows::dismiss_system_notification(id)
                .map_err(|_| "Windows couldn't dismiss that notification.".to_string())
        })
        .await?;
    }
    let id: i64 = notification_id
        .parse()
        .map_err(|_| "Unknown notification.".to_string())?;
    let data_dir = state.data_dir.clone();
    run_blocking(move || {
        let db_path = data_dir.join("index.db");
        let _ = ps_sources::notifications::dismiss(&db_path, id);
    })
    .await
}

#[tauri::command]
async fn notifications_clear(state: tauri::State<'_, AppState>) -> Result<(), String> {
    let data_dir = state.data_dir.clone();
    run_blocking(move || {
        let db_path = data_dir.join("index.db");
        let _ = ps_sources::notifications::clear(&db_path);
        let _ = ps_windows::clear_system_notifications();
    })
    .await
}

#[tauri::command]
async fn get_preview(
    state: tauri::State<'_, AppState>,
    req: ps_ipc::PreviewRequest,
) -> Result<ps_ipc::PreviewPayload, String> {
    let permit = PreviewPermit::try_acquire()?;
    let engine = state.engine.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _permit = permit;
        engine.preview(&req)
    })
    .await
    .map_err(|e| format!("Preview task failed: {e}"))
}
const MAX_CONCURRENT_PREVIEWS: usize = 2;
static ACTIVE_PREVIEWS: AtomicUsize = AtomicUsize::new(0);
struct PreviewPermit;
impl PreviewPermit {
    fn try_acquire() -> Result<Self, String> {
        let mut active = ACTIVE_PREVIEWS.load(Ordering::Acquire);
        loop {
            if active >= MAX_CONCURRENT_PREVIEWS {
                return Err(
                    "Preview capacity is busy; wait for a preview to finish and try again.".to_string(),
                );
            }
            match ACTIVE_PREVIEWS.compare_exchange_weak(
                active,
                active + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(Self),
                Err(current) => active = current,
            }
        }
    }
}
impl Drop for PreviewPermit {
    fn drop(&mut self) {
        ACTIVE_PREVIEWS.fetch_sub(1, Ordering::AcqRel);
    }
}

#[tauri::command]
async fn todos_import(state: tauri::State<'_, AppState>, items: Vec<ps_core::todo::TodoItem>, source: String) -> Result<(), String> {
    let path = state.data_dir.join("index.db");
    run_blocking(move || ps_core::todo::TodoStore::open(&path)?.import(&items, &source))
        .await?
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn todos_list(state: tauri::State<'_, AppState>) -> Result<Vec<ps_core::todo::TodoItem>, String> {
    let path = state.data_dir.join("index.db");
    run_blocking(move || ps_core::todo::TodoStore::open(&path)?.list())
        .await?
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn todos_save(app: AppHandle, state: tauri::State<'_, AppState>, item: ps_core::todo::TodoItem) -> Result<(), String> {
    let path = state.data_dir.join("index.db");
    run_blocking(move || ps_core::todo::TodoStore::open(&path)?.save(&item))
        .await?
        .map_err(|error| error.to_string())?;
    let _ = app.emit("todos:changed", ());
    Ok(())
}

#[tauri::command]
async fn todos_delete(app: AppHandle, state: tauri::State<'_, AppState>, id: String) -> Result<(), String> {
    let path = state.data_dir.join("index.db");
    run_blocking(move || ps_core::todo::TodoStore::open(&path)?.delete(&id))
        .await?
        .map_err(|error| error.to_string())?;
    let _ = app.emit("todos:changed", ());
    Ok(())
}

#[tauri::command]
async fn notes_list(state: tauri::State<'_, AppState>) -> Result<Vec<ps_core::note::NoteItem>, String> {
    let path = state.data_dir.join("index.db");
    run_blocking(move || ps_core::note::NoteStore::open(&path)?.list())
        .await?
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn notes_save(app: AppHandle, state: tauri::State<'_, AppState>, item: ps_core::note::NoteItem) -> Result<(), String> {
    let path = state.data_dir.join("index.db");
    run_blocking(move || ps_core::note::NoteStore::open(&path)?.save(&item))
        .await?
        .map_err(|error| error.to_string())?;
    let _ = app.emit("notes:changed", ());
    Ok(())
}

#[tauri::command]
async fn notes_delete(app: AppHandle, state: tauri::State<'_, AppState>, id: String) -> Result<(), String> {
    let path = state.data_dir.join("index.db");
    run_blocking(move || ps_core::note::NoteStore::open(&path)?.delete(&id))
        .await?
        .map_err(|error| error.to_string())?;
    let _ = app.emit("notes:changed", ());
    Ok(())
}

#[tauri::command]
fn list_monitors() -> Vec<MonitorInfo> {
    monitors::enumerate()
}

#[tauri::command]
async fn show_island(app: AppHandle) {
    show_island_window(&app);
}

#[tauri::command]
fn hide_island(app: AppHandle) {
    hide_island_window(&app);
}

// A local WebView2 call, with no debugging server or external connection.
#[tauri::command]
fn release_island_cache(window: WebviewWindow) {
    #[cfg(windows)]
    if window.label() == ISLAND_LABEL {
        let _ = window.with_webview(|view| {
            use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
            use windows_core::w;
            unsafe {
                if let Ok(core) = view.controller().CoreWebView2() {
                    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
                    let _ = core.CallDevToolsProtocolMethod(w!("HeapProfiler.collectGarbage"), w!("{}"), &done);
                }
            }
        });
    }
}

#[tauri::command]
fn set_island_geometry(app: AppHandle, window: WebviewWindow, width: f64, height: f64) -> Result<(), String> {
    let width = width.clamp(240.0, 900.0);
    let height = height.clamp(40.0, 760.0);
    place_island(&app, &window, width, height);
    Ok(())
}

#[tauri::command]
fn app_info() -> serde_json::Value {
    serde_json::json!({
        "name": "ProtonSearch",
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": ps_ipc::PROTOCOL_VERSION,
        "dataSchema": ps_ipc::DATA_SCHEMA_VERSION,
        "platform": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "perfHooks": perf_hooks_enabled(),
        "deviceTier": ps_windows::device_tier().as_str(),
    })
}

/// Windows account name for the Home greeting, first letter capitalised.
#[tauri::command]
fn os_user_name() -> Option<String> {
    let name = std::env::var("USERNAME").ok()?;
    let mut chars = name.trim().chars();
    let first = chars.next()?;
    Some(first.to_uppercase().chain(chars).collect())
}


mod drive_defaults;

fn seed_island(data: &std::path::Path) -> anyhow::Result<()> {
    let target = data.join("settings.json");
    if std::env::var_os("PROTONSEARCH_DATA_DIR").is_some() { return Ok(()); }
    if target.exists() {
        let Ok(mut existing) = serde_json::from_slice::<Settings>(&std::fs::read(&target)?) else { return Ok(()) };
        let before = existing.indexing.clone();
        drive_defaults::configure(&mut existing, data, false)?;
        if before.roots != existing.indexing.roots || before.excluded_paths != existing.indexing.excluded_paths {
            ps_core::settings::save(&target, &existing)?;
        }
        return Ok(());
    }
    let Some(base) = std::env::var_os("APPDATA") else { return Ok(()); };
    let source = PathBuf::from(base).join("ProtonSearch/v2/settings.json");

    let old = ps_core::settings::load(&source);
    std::fs::create_dir_all(data)?;
    for cache in ["apps-cache.json", "filename-index.bin"] {
        let dest = data.join(cache);
        if !dest.exists() { let _ = std::fs::copy(source.with_file_name(cache),dest); }
    }

    let mut s = Settings::default();
    s.theme = old.theme;
    s.density = old.density;
    s.motion = old.motion;
    s.launcher = old.launcher;
    s.launcher.island.enabled=true;
    s.launcher.primary_mode=LauncherMode::DynamicIsland;
    s.indexing = old.indexing;
    drive_defaults::configure(&mut s, data, true)?;
    s.privacy = old.privacy;
    s.hotkey = "Alt+Space".into();
    s.note_hotkey.clear();
    s.pai_hotkey.clear();
    s.onboarding_complete = true;
    s.legacy_migrated = true;
    s.enforce_lite();
    ps_core::settings::save(&target, &s)
}

#[cfg(windows)]
mod memory_guard;

fn main() {
    if std::env::var_os("RAYON_NUM_THREADS").is_none() { std::env::set_var("RAYON_NUM_THREADS","3"); }
    let builder = tauri::Builder::default()
        .register_uri_scheme_protocol("pscard", |ctx, request| plugin_card_response(ctx.app_handle(), request.uri().path()))
        ;
    let builder = if std::env::var_os("PROTONSEARCH_DATA_DIR").is_some() && perf_hooks_enabled() {
        builder
    } else { builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            dispatch_window_action(app, show_primary_launcher);
        })) };
    builder.plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state() == ShortcutState::Pressed {
                        dispatch_window_action(app, toggle_primary_launcher);
                    }
                })
                .build(),
        )
        .setup(|app| {
            let verbose = std::env::var_os("PROTONSEARCH_VERBOSE").is_some();
            let step = |name: &str| {
                if verbose {
                    eprintln!("[setup] {name}");
                }
            };
            step("engine: opening");
            let data_dir = ps_core::paths::v2_data_dir();
            #[cfg(windows)]
            memory_guard::init(&data_dir, std::env::var_os("PROTONSEARCH_DATA_DIR").is_none());
            seed_island(&data_dir)?;
            plugins::seed_fresh_install(&data_dir);
            let config = engine_config(data_dir.clone());
            let engine = Arc::new(Engine::open(config).map_err(|e| format!("engine init: {e}"))?);
            // Usage stats and the Google Calendar connection were removed in 2.0: delete
            // what earlier builds left in the data folder (counts, the Google sign-in token).
            for leftover in ["usage.json", "google-calendar.json"] {
                let _ = std::fs::remove_file(data_dir.join(leftover));
            }
            app.manage(AppState {
                engine: engine.clone(),
                data_dir,
            });
            if perf_hooks_enabled() {
                start_ui_stall_probe(app.handle());
            }

            let isolated = std::env::var_os("PROTONSEARCH_DATA_DIR").is_some() && perf_hooks_enabled();
            if !isolated {
                if app.global_shortcut().register("Alt+Space").is_err() {
                    eprintln!("Alt+Space is already in use");
                    if !std::env::args().any(|a| a=="--autostart") { std::process::exit(5); }
                    let handle = app.handle().clone();
                    std::thread::spawn(move || {
                        for _ in 0..10 {
                            std::thread::sleep(std::time::Duration::from_secs(1));
                            if handle.global_shortcut().register("Alt+Space").is_ok() { return; }
                        }
                        handle.exit(5);
                    });
                }
            }
            // Prepare the hidden launcher on login, without showing it or acquiring focus.
            if std::env::args().any(|a| a=="--autostart") {
                if ensure_island_window(app.handle()).is_ok() {
                    ISLAND_GENERATION.fetch_add(1, Ordering::SeqCst);
                }
            }
            if isolated && std::env::args().any(|a| a=="--verify-island") {
                let h=app.handle().clone();
                std::thread::spawn(move || {
                    let pause=|ms|std::thread::sleep(std::time::Duration::from_millis(ms));
                    pause(11500);
                    toggle_primary_launcher(&h);
                    pause(3000);
                    if let Some(w)=h.get_webview_window(ISLAND_LABEL) {
                        if std::env::args().any(|a| a=="--verify-live") {
                            let base=std::path::PathBuf::from(std::env::var_os("PROTONSEARCH_DATA_DIR").unwrap());
                            let literal=serde_json::to_string(&format!("\"{}\"",base.join("مسیر نمونه.txt").display())).unwrap();
                            let script = r#"(()=>{
                                const input=document.querySelector('.island-search input');
                                const type=q=>{
                                    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set.call(input,q);
                                    input.dispatchEvent(new Event('input',{bubbles:true}));
                                };
                                const verify=(tag,title)=>window.__TAURI_INTERNALS__.invoke('perf_mark',{
                                    label:tag+'-'+[...document.querySelectorAll('.island-result-row .filename')].some(x=>x.title===title),epochMs:Date.now()});
                                if(location && __DISK__) document.querySelector('.island-disk-search')?.click();
                                type('PhotonLiveCheck');
                                setTimeout(()=>verify('before','PhotonLiveCheck.txt'),550);
                                setTimeout(()=>verify('live-file','PhotonLiveCheck.txt'),3750);
                                setTimeout(()=>verify('live-folder','PhotonLiveCheckFolder'),3800);
                                setTimeout(()=>type(__LITERAL__),4100);
                                setTimeout(()=>verify('direct-path','مسیر نمونه.txt'),5300);
                            })()"#.replace("__LITERAL__", &literal).replace("__DISK__", if std::env::args().any(|a|a=="--verify-disk") {"true"} else {"false"});
                            let _ = w.eval(&script);
                            pause(6500);
                            dismiss_island(&w);
                            return;
                        }
                        let _=w.eval(r#"(()=>{
                            const mark=label=>window.__TAURI_INTERNALS__.invoke('perf_mark',{label,epochMs:Date.now()});
                            const check=()=>mark('heap-'+Math.round(performance.memory.usedJSHeapSize/1048576)+'-focus-'+(document.activeElement?.tagName)+'-card-'+document.querySelector('.island-card-slot')?.dataset.card+'-dots-'+document.querySelectorAll('.island-dot-button').length+'-rows-'+document.querySelectorAll('[role=option]').length);
                            check();
                            const input=document.querySelector('.island-search input');
                            Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set.call(input,'ProtonSearch');
                            input.dispatchEvent(new Event('input',{bubbles:true}));
                            ['Pro','Proton','ProtonSe','ProtonSearch'].forEach((q,i)=>setTimeout(()=>{
                              Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set.call(input,q);
                              input.dispatchEvent(new Event('input',{bubbles:true}));
                            },800+i*240));
                            setTimeout(check,2300);
                            ['Notes','Media','Reminders','Search'].forEach((name,i)=>{
                              setTimeout(()=>document.querySelector('[aria-label="Go to '+name+' card"]')?.click(),3000+1950*i);
                              setTimeout(check,4400+1950*i);
                            });
                        })()"#);
                        pause(11500);
                        dismiss_island(&w);
                        pause(10500);
                        toggle_primary_launcher(&h);
                        pause(2200);
                        dismiss_island(&w);
                    }
                });
            }
            if !std::env::args().any(|a| a=="--autostart") {
                dispatch_window_action(app.handle(),show_island_window);
            }
            #[cfg(windows)]
            trim_idle_memory_loop(app.handle().clone());
            step("setup: complete");

            // Start scanners after windows exist so the launcher is usable while
            // indexing warms up. Never blocks the UI thread.
            let engine_for_bg = engine.clone();
            std::thread::spawn(move || engine_for_bg.spawn_background());

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            search,
            open_result,
            confirm_native_action,
            get_status,
            index_revision,
            disk_search,
            stop_disk_search,
            get_settings,
            update_settings,
            get_activity,
            pick_folder,
            plugins_list,
            plugin_source,
            plugin_set_enabled,
            plugin_set_config,
            plugin_install,
            plugin_store_list,
            plugin_store_install,
            plugin_uninstall,
            index_command,
            list_monitors,
            show_island,
            hide_island,
            set_island_geometry,
            release_island_cache,
            quit_app,
            todos_list,
            todos_import,
            todos_save,
            todos_delete,
            notes_list,
            notes_save,
            notes_delete,
            perf_mark,
            get_preview,
            get_media_status,
            control_set_audio_output,
            control_media,
            get_media_session,
            show_local_toast,
            notifications_list,
            notifications_dismiss,
            notifications_clear,
            app_info,
            os_user_name,
        ])
        .build(tauri::generate_context!())
        .expect("error while building ProtonSearch")
        .run(|_, _| {});
}

#[cfg(test)]
mod ui_scale_tests {
    use super::ui_scale;

    #[test]
    fn the_ui_looks_the_same_size_on_small_and_big_screens() {
        assert_eq!(ui_scale(1536.0, 864.0), 1.0); // 1080p laptop at 125%
        assert!(ui_scale(1366.0, 768.0) < 1.0); // small laptop: smaller
        assert_eq!(ui_scale(1872.0, 1200.0), 1.0); // 2880x1800 at 150%: as designed, not enlarged
        assert_eq!(ui_scale(2560.0, 1440.0), 1.0); // big monitor: Windows scaling handles it
        assert_eq!(ui_scale(1024.0, 600.0), 0.85); // never tiny
    }
}

#[cfg(test)]
mod window_creation_regression_tests {
    use super::*;
    #[test]
    fn default_settings_pass_validation_with_every_card() {
        // Regression: a hard-coded "8 cards" check rejected every settings save once
        // Weather and P.AI made it 10.
        assert_eq!(validate_settings(&{let mut s=Settings::default();s.enforce_lite();s}), Ok(()));
    }

    #[test]
    fn preview_permits_are_bounded_and_released_after_unwind() {
        let permits: Vec<_> = (0..MAX_CONCURRENT_PREVIEWS)
            .map(|_| PreviewPermit::try_acquire().unwrap())
            .collect();
        assert!(PreviewPermit::try_acquire().is_err());
        drop(permits);
        assert!(PreviewPermit::try_acquire().is_ok());

        let panic_result = std::panic::catch_unwind(|| {
            let _permit = PreviewPermit::try_acquire().unwrap();
            panic!("simulated preview panic");
        });
        assert!(panic_result.is_err());
        assert!(PreviewPermit::try_acquire().is_ok());
    }
}
