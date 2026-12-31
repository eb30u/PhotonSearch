<div align="center">
  <img src="Mono-Icon.svg" width="76" alt="">
  <h1>PhotonSearch</h1>
  <p>Find files, folders and apps on Windows 11 without leaving the keyboard.</p>
  <a href="https://github.com/eb30u/PhotonSearch/releases/latest/download/PhotonSearch-Setup-x64.exe"><strong>Download for Windows x64</strong></a> · <a href="https://github.com/eb30u/PhotonSearch/releases/latest">Release notes and SHA-256</a> · <a href="BUILD-ISLAND.md">Build guide</a>
</div>

## Find something with Alt + Space

Type part of a file or app name. In the examples below, `arch` finds documents and a folder, while `code` finds Visual Studio Code.

<p align="center">
  <img src="docs/images/file-search.png" width="53%" alt="Search results for arch grouped into documents and folders">
  <img src="docs/images/app-search.png" width="45%" alt="Visual Studio Code in the Apps results">
</p>

*Desktop UI preview with sample files and apps.*

| Shortcut | Action |
| --- | --- |
| **Alt + Space** | Show the floating search bar |
| **Ctrl + Up** or **Ctrl + Down** | Switch cards |
| **F5** | Refresh the file index |
| **Ctrl + Q** | Quit while the launcher is open |

## Download for Windows x64

Download **PhotonSearch-Setup-x64.exe** and run it. If you are using the portable edition, open it and press **Ctrl + Q** before installing.

- Setup installs for your Windows account, adds a Start menu shortcut and launches PhotonSearch in the background.
- PhotonSearch starts automatically when you sign in to Windows. Press **Alt + Space** to open it.
- To disable automatic launch, go to Windows Settings → Apps → Startup.
- To remove PhotonSearch, exit it with **Ctrl + Q** and use Installed apps. Notes, reminders and settings are preserved.

Requires Microsoft Edge WebView2 Runtime. This installer is unsigned and Windows may show a warning. Use the accompanying SHA256SUMS.txt to verify the download.

## Finding files and folders

Paste a local drive path directly, including a quoted path from Explorer. A path can be outside the indexed folders. Exclusions still apply. Network shares, mapped network drives and reparse points are skipped by direct lookup.

Name searches watch enabled folders recursively. New installations index names and paths across all accessible local drive letters, including mounted removable media. Network drives, reparse points, excluded folders and inaccessible paths are skipped. The first scan may take time and use more memory on large drives. Restart PhotonSearch after attaching or removing a drive to refresh the automatic list. Upgrades migrate the previous default folders and preserve custom lists. To change the list, close PhotonSearch and edit `indexing.roots` in `%APPDATA%\ProtonSearchIsland\v2\settings.json`. Use F5 to request a full refresh.

Large indexes use temporary memory-mapped files in the Windows temporary directory. Windows can reclaim file-backed pages under memory pressure. Allow space for both the old and new index during a rebuild. If mapping fails, PhotonSearch falls back to heap storage. A startup scan catches offline changes. Normal updates use filesystem notifications. After notification loss, recovery scans are rate limited, so some changes may take up to 15 minutes plus scan time. Use F5 for an immediate refresh.

## Windows build

Install Rust stable for MSVC, Visual Studio 2022 C++ Build Tools, the Windows SDK, Node.js 24 and WebView2. From PowerShell at the repository root, run the following commands.

```powershell
Set-Location apps/desktop
npm.cmd ci --ignore-scripts --no-audit --no-fund
npm.cmd run build
npx.cmd --no-install vitest run src/island/islandSearch.test.tsx
Set-Location ../..
cargo build --release --locked -p protonsearch-v2
.\target\release\ProtonSearchIsland.exe --autostart
```

When running from source, the startup flag launches the app hidden. Setup registers the Windows startup entry. Close any other launcher using Alt + Space first. Press **Ctrl + Q** while the island is visible to exit.

To package the compiled application with NSIS 3 Unicode, run this command from the repository root with makensis.exe on PATH.

```powershell
.\installer\build.ps1 -Payload .\target\release\ProtonSearchIsland.exe
```

[Build and configuration details](BUILD-ISLAND.md) cover the tested build settings and data locations. Setup installs PhotonSearch.exe. The source build target and local profile keep their Island names for compatibility. Use the desktop package above to build this edition. The inherited scripts and other workspace packages include tools for the upstream distribution.

## What changed

- A monochrome icon and a four-card interface with the original window transitions.
- No manager window, system tray, clipboard capture, OCR worker or agent runtime in the desktop build. Browser history and Git indexing are disabled.
- Blank queries skip search requests. The launcher asks WebView2 to reclaim unused allocations after interaction settles.

## Credits

PhotonSearch is an independent fork of [ProtonSearch 2.0.1 by Pranshul Soni](https://github.com/PranshulSoni/protonsearch/tree/b0b508e343c5a2e9044409d9ab69109ea21909c3). See the [MIT license](LICENSE) and [third-party notices](THIRD_PARTY_NOTICES.md).
