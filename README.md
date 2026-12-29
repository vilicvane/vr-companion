<p align="center">
  <img src="assets/icon-256.png" width="96" height="96" alt="VR Companion icon" />
</p>

<h1 align="center">VR Companion</h1>

<p align="center">
  <strong>Lightweight Windows tray companion for Surface / 2-in-1 laptops paired with VR/AR display glasses.</strong>
</p>

<p align="center">
  <a href="https://github.com/vilicvane/vr-companion/actions/workflows/ci.yml"><img src="https://github.com/vilicvane/vr-companion/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/vilicvane/vr-companion/releases"><img src="https://img.shields.io/github/v/release/vilicvane/vr-companion?include_prereleases&label=release" alt="Release" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License" /></a>
  <img src="https://img.shields.io/badge/platform-Windows%20x64%20%7C%20ARM64-0078D6" alt="Windows x64 | ARM64" />
</p>

<p align="center">
  English | <a href="README.zh-CN.md">简体中文</a>
</p>

---

When using a Surface or touchscreen laptop with USB-C VR/AR display glasses (XREAL, Rokid, RayNeo, Viture, etc.) in **Second screen only** mode, two everyday annoyances pop up:

1. **Accidental touches on the blank internal screen** — Windows turns off the display panel, yet the touchscreen digitizer often remains active. Resting a hand or sleeve on the screen triggers stray clicks inside your VR workspace.
2. **Scanning QR codes while wearing glasses** — Logging into apps or paying via phone requires lifting the glasses or temporarily switching Windows display topology just to show a QR code to your phone camera.

**VR Companion** is a single-binary (~1.3 MB) native Rust + Win32 tray utility built to solve both seamlessly.

## Features

### 1. Auto-Disable Touchscreen in VR Mode
- **Smart VR-mode detection**: Monitors Windows Display Configuration (`QueryDisplayConfig`), power broadcasts, and device changes to detect when the internal panel is off while an external display is active.
- **Finger-touch only**: Targets strictly the HID finger touchscreen collection (`UsagePage = 0x0D`, `Usage = 0x04`) via SetupAPI / CfgMgr32 — leaving your **stylus/pen**, **touchpad**, and **keyboard** completely untouched.
- **Fail-safe automatic recovery**: Keeps touch disabled during temporary QR casting, and automatically re-enables it when returning to the internal display, unplugging the glasses, exiting, signing out, or recovering from an unexpected shutdown (via persisted device IDs in `state.json`).

### 2. Screen QR Code Detection & Internal-Screen Cast
- **Instant trigger**: Left-click the tray icon or press the global hotkey (default **`Win+Shift+Q`**, customizable in Settings; falls back to `Ctrl+Alt+Q` if occupied).
- **Robust dual-engine decoding**: Runs `rqrr` + `rxing` across multi-pass grayscale/contrast/upscale pipelines, reliably detecting dark-mode, low-contrast, dense, and logo-embedded QR codes.
- **Unobstructed selection overlay**: Highlights every detected QR code with a clean luminous cutout frame and a top-right circular Cast button so centered brand logos are never covered. Clicking Cast does **not** steal focus, keeping ephemeral browser/app QR popups open.
- **Non-intrusive internal display wake**:
  - Temporarily enables the built-in screen via `SetDisplayConfig` without writing to Windows' display database (`SDC_SAVE_TO_DATABASE` omitted).
  - Keeps your VR glasses as the primary display, clips the mouse cursor inside the VR display so it cannot stray onto the internal screen, and restores window positions if Windows shifts them on topology exit.
  - Re-encodes and renders a crisp, high-contrast QR code at matching physical size on the internal panel (avoiding oversized codes readable from afar).
- **Live tracking & auto-exit**: Marks the source QR on your VR screen with a click-through animated border and an in-place Close (`×`) badge, continuously re-syncs refreshing/expiring QR codes at the same location, and automatically shuts down the internal screen once the QR disappears.

### 3. Native Windows 11 Craftsmanship
- **Zero runtime overhead**: Pure Rust + Win32 (`x64` & `ARM64`), no WebView2 / Electron / .NET runtime, 0% idle CPU.
- **Adaptive tray icon**: Per-Monitor V2 DPI-sharp frameless visor icon that adapts automatically to Windows 11 Dark/Light taskbars and lights up green whenever VR glasses mode is active.
- **Built-in Settings & i18n**: IBM Carbon dark-themed Settings window with smooth animated controls, live hotkey recorder, English / 简体中文 UI (auto-detects OS language), manual touch restore, and quick log access.
- **One-click UAC-free install & upgrade**: Installs to `%LOCALAPPDATA%\Programs\vr-companion\vr-companion.exe`, creates a Start Menu shortcut, and registers a battery-friendly elevated logon scheduled task (`VRCompanion`) so touchscreen toggling never prompts UAC again. Launching a newer downloaded `.exe` offers seamless in-place upgrade.

## Download & Installation

1. Download the binary for your architecture from [**GitHub Releases**](https://github.com/vilicvane/vr-companion/releases):
   - **`vr-companion-windows-x64.exe`** — Intel / AMD 64-bit PCs
   - **`vr-companion-windows-arm64.exe`** — Snapdragon / ARM64 devices (e.g., Surface Pro 11)
2. Double-click the downloaded `.exe`.
   - On first run, VR Companion prompts to install itself to `%LOCALAPPDATA%\Programs\vr-companion` with a UAC-free elevated logon task (recommended, since disabling HID touchscreen devnodes requires Administrator privileges).
   - You can also decline and run in portable mode (QR casting works without elevation; automatic touchscreen disabling requires Administrator privileges).
3. To uninstall later, open **Settings → Uninstall** (or run `vr-companion.exe --uninstall-self`).

> **Note on Windows SmartScreen / Defender**: Release binaries are not yet Authenticode-signed. Windows Defender SmartScreen or antivirus heuristics may show a warning on first download/run; you can verify the binary against `SHA256SUMS.txt` on the release page or build from source below.

## Compatibility & Notes

- **OS**: Windows 10 (1903+) / Windows 11 (`x64` and `ARM64`).
- **Displays**: Works with any laptop/2-in-1 having a built-in internal display (`INTERNAL` / `eDP` / `LVDS`) paired with an external DP/USB-C display or VR/AR glasses.
- **Touchscreen control**: Requires Administrator privileges (`CM_Disable_DevNode` / `CM_Enable_DevNode`) and a standard HID-compliant finger touch screen (`HID_DEVICE_UP:000D_U:0004`).
- **Temporary display wake**: Some fullscreen exclusive apps or window managers may briefly react when Windows adds/removes a secondary monitor during QR casting; VR Companion automatically snapshots and restores top-level window positions on cast exit.

## Configuration, Logs & CLI

All user data lives under **`%LOCALAPPDATA%\vr-companion\`**:

| File | Purpose |
| --- | --- |
| `config.json` | Language (`auto` / `en` / `zh-CN`), auto-disable touch toggle, global hotkey, QR sync polling interval (`qr_poll_interval_ms`, default `250`) and miss threshold (`qr_miss_threshold`, default `4`). |
| `state.json` | Persisted HID touchscreen device instance IDs currently disabled by VR Companion for crash-safe recovery. |
| `vr-companion.log` | Runtime diagnostics (also accessible via **Settings → Open Logs**). |

### CLI Flags

| Flag | Description |
| --- | --- |
| `--install-self` | Copy binary to `%LOCALAPPDATA%\Programs\vr-companion\vr-companion.exe`, create Start Menu shortcut, register the elevated `VRCompanion` logon scheduled task, and launch the installed copy. |
| `--uninstall-self` | Restore touchscreen, remove the scheduled task and Start Menu shortcut, and delete the installed binary. |
| `--restore-touch` | Force-enable any HID touchscreen device previously disabled by VR Companion. |
| `--replace` | Gracefully close an existing running instance and take over. |
| `--allow-capture` | Skip `WDA_EXCLUDEFROMCAPTURE` on overlays/cast windows (and replace any running instance) so screen-recording software can record demos. |

## Build from Source

Requires the [Rust toolchain](https://rustup.rs/) (`edition = "2024"`, Rust 1.85+) and Visual Studio Build Tools (C++ workload; add the MSVC ARM64 build tools component for ARM64 cross-compilation).

```powershell
# Format check, lint, and unit tests
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets --locked

# Build Windows x64 release binary
cargo build --release --locked --target x86_64-pc-windows-msvc

# Cross-compile Windows ARM64 release binary (e.g. Surface Pro 11)
rustup target add aarch64-pc-windows-msvc
cargo build --release --locked --target aarch64-pc-windows-msvc
```

## License

MIT © [Vilic Vane](LICENSE)
