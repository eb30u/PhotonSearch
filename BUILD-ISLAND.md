# Building PhotonSearch for Windows x64

Independent fork of Pranshul Soni's ProtonSearch 2.0.1 (MIT).
https://github.com/PranshulSoni/protonsearch/tree/b0b508e343c5a2e9044409d9ab69109ea21909c3

Use PowerShell in the extracted folder with Rust stable MSVC, VS 2022 C++ tools, Windows SDK and Node 24 installed.
Run the following commands.

    Set-Location apps/desktop
    npm.cmd ci --ignore-scripts --no-audit --no-fund
    npm.cmd run build
    Set-Location ../..
    $env:CARGO_PROFILE_RELEASE_LTO="false"
    $env:CARGO_PROFILE_RELEASE_OPT_LEVEL="1"
    $env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS="16"
    cargo build --release --locked -p protonsearch-v2 -j 8

Run target/release/ProtonSearchIsland.exe. Requires WebView2. Pass --autostart to stay hidden until Alt+Space. Exit any competing launcher that uses Alt+Space first. No tray or manager window is built. The original Dynamic Island component is the only surface. The shell imports configured folders, layout, privacy, density and theme from ProtonSearch v2 at first launch. It seeds the filename and applications caches, then updates its independent profile under %APPDATA%/ProtonSearchIsland/v2. It opens existing ProtonSearch v2 document text read-only when available. Regenerate document text in the original app if needed. The Island profile maintains separate notes and reminders.

Use Alt+Space to summon or dismiss, Ctrl+Up/Down to switch cards, Escape to go back, F5 to refresh filenames and Ctrl+Q to exit while visible. Clipboard history and OCR remain disabled. To adjust appearance or cards before startup edit the Island profile settings.json while the process is stopped. The shortcut is fixed in src-tauri/src/main.rs and crates/ps-ipc/src/lib.rs.

On login the launcher creates its invisible WebView2 early. Its existing idle policy can reclaim unused resident pages while hidden. Rendering uses one raster thread and 128px tiles. Active search memory varies with content and recent use. There is no hard memory cap.

The compact pill skips blank requests and rejects stale replies. The launcher asks its local WebView2 to collect unused JavaScript allocations once the interface settles. It opens no debugging port. The four built-in cards are Search, Media, Reminders and Notes. Browser history and Git indexing are disabled. The desktop executable no longer links ps-agent. The upstream workspace includes unused components. Build only the specified desktop package. The OCR crate is not in its dependency tree. Clipboard history capture and OCR workers have been removed from the engine. Windows copy and paste still work.

    cargo test --release -p ps-index -p ps-core --lib
