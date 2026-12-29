<div align="center">
  <img src="Mono-Icon.svg" width="100" alt="PhotonSearch icon">
  <h1>PhotonSearch</h1>
  <p>A keyboard-first search launcher for Windows 11.</p>
</div>

Press **Alt + Space** to open the floating search bar. Type to find files, folders and apps. Use **Ctrl + Up** or **Ctrl + Down** to switch between Search, Media, Reminders and Notes.

## Download for Windows x64

[Download PhotonSearch for Windows](https://github.com/eb30u/PhotonSearch/releases/latest/download/PhotonSearch-Windows-x64.exe) or [view the release notes and SHA-256 checksum](https://github.com/eb30u/PhotonSearch/releases/latest).

Run the EXE directly with Microsoft Edge WebView2 Runtime installed. This build is unsigned. Close any other launcher using Alt + Space before starting PhotonSearch.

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

The startup flag launches the app hidden. It does not register a Windows startup entry. Close any other launcher using Alt + Space first. Press **Ctrl + Q** while the island is visible to exit.

[Build and configuration details](BUILD-ISLAND.md) cover the tested build settings and data locations. The executable and local profile keep their original Island names for compatibility. Use the desktop package above to build this edition. The inherited scripts and other workspace packages include tools for the upstream distribution.

## What changed

- A monochrome icon and a four-card interface with the original window transitions.
- No manager window, system tray, clipboard capture, OCR worker or agent runtime in the desktop build. Browser history and Git indexing are disabled.
- Blank queries skip search requests. The launcher asks WebView2 to reclaim unused allocations after interaction settles.

## Credits

PhotonSearch is an independent fork of [ProtonSearch 2.0.1 by Pranshul Soni](https://github.com/PranshulSoni/protonsearch/tree/b0b508e343c5a2e9044409d9ab69109ea21909c3). See the [MIT license](LICENSE) and [third-party notices](THIRD_PARTY_NOTICES.md).
