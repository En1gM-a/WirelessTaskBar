# WirelessTaskBar — Rust Rewrite, Event-Driven Optimization & Auto-Updater

**Date:** 2026-12-10
**Repo:** `En1gM-a/WirelessTaskBar`

## 1. Intent & Why

WirelessTaskBar displays one Windows taskbar tray icon per wireless peripheral (shape + battery bar + hover tooltip) without vendor bloatware.

Today's C# / .NET 10 WinForms implementation already uses raw Win32 P/Invoke for nearly all device logic, yet pays a heavy runtime tax for a tiny tray UI:

- **~10.2 MB working set / ~15.3 MB private RAM** and **11 threads** while idle.
- **116.1 MB** standalone GitHub Release binary (`v1.0.3`), because it bundles .NET 10 + WinForms.
- **Unnecessary background wakeups:** 4 independent threads scan all HID paths every 60 s even for unplugged brands; `GenericHid` re-opens every non-vendor USB HID interface every 60 s; the UI timer wakes every 2 s to read the Windows theme from the registry; `Aula` and `Logitech` spawn throwaway reader threads every minute (with an unjoined thread race in `Aula.cs`).
- **No auto-updater:** users must manually exit the app and download `WirelessTaskBar.exe` from GitHub Releases.

Rewriting WirelessTaskBar in Rust directly on Win32 cuts RAM to ~1.5–3 MB, threads to ~2–3, idle CPU to near 0%, and the release `.exe` to ~300–600 KB (~200× smaller), making silent background auto-updates finish in under a second.

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **Full device parity** across all 6 existing sources:
  1. Windows Bluetooth battery (`cfgmgr32` device properties, multi-node container merging, connected flag filtering).
  2. Attack Shark 2.4 GHz mouse (`1D57:FA60`, interface `mi_02`, passive listen).
  3. Aula / MCHOSE 2.4 GHz keyboard (`3554:FA09`, usage page `0xFF02`/`0xFF04`, usage `0x02`, `13 4A` request/reply with up to 3 tries, 1.3 s apart, 60 s interval).
  4. Logitech HID++ 2.0 (`046D`, usage page `0xFF00`, usage `0x02`, 20-byte long reports, direct `0xFF` and receiver slots `1..6`, features `0x1004`/`0x1000`/`0x1001` and `0x0005`).
  5. Razer (`1532`, 91-byte feature reports, command class `0x07`, commands `0x80` battery & `0x84` charging across transaction IDs `[0x1F, 0x3F, 0xFF, 0x08, 0x9F]`).
  6. Generic USB HID Battery Strength (usage page `0x06`, usage `0x20`, feature then input reports, skipping the 4 vendor VIDs).
- **Exact visual & behavioral parity** with current icons (Segoe Fluent Icons on Win11 / Segoe MDL2 Assets on Win10, pixel-grid alignment from commit `3ffbd13`, green/red/blue/gray bar rules, 127-char tooltip cap, fallback gray Bluetooth icon when no device reports, Windows 11 auto-pinning via `NotifyIconSettings`).
- **Event-driven efficiency:** zero 2 s UI polling loop, zero 60 s scanning for unplugged vendors, zero per-poll throwaway thread spawning, and single-instance protection.
- **Silent background auto-updater** against `En1gM-a/WirelessTaskBar` GitHub Releases with a silent taskbar balloon notification (`NIF_INFO`), SHA-256 verification via GitHub's asset `digest`, atomic exe swap + clean relaunch, plus a manual **Check for updates** menu item.
- **Keep `--selftest` CLI parity** (exits `0` on pass, `1` on fail) plus Rust unit tests (`cargo test`).
- **Minimal, ponytail codebase:** single crate dependency (`windows-sys`), flat clean modules, no async runtime, no HTTP/TLS/JSON crate bloat.

### Non-Goals (explicitly skipped unless asked later)
- **Start with Windows** menu toggle or settings window/config file (keep `README.md`'s one-line `shell:startup` instructions).
- GitHub Actions CI workflow (releases can keep using `gh release create` / manual upload; GitHub automatically populates asset `digest`).
- New device brands (SteelSeries, Corsair, HyperX, HID++ 1.0) or custom icon themes.
- Code signing (same unsigned `.exe` distribution model as today).

### Anti-Goals (failure even if it compiles)
- Adding heavy Rust dependencies (`tokio`, `reqwest`, `rustls`, `serde`, `tray-icon`, `image`) that bloat binary size, compile time, or thread count.
- Breaking live hardware reading on the user's real Attack Shark mouse (`1D57:FA60`) or Aula keyboard (`3554:FA09`).
- Leaving the user without a working `WirelessTaskBar.exe` if an auto-update fails mid-download or mid-swap.
- Regressing visual crispness of the 16 px / HiDPI tray icons (blurry/smeared 1 px lines).
- Auto-downgrading from the new version to the existing C# `v1.0.3` release on GitHub.

## 3. Constraints

- **Platform:** 64-bit Windows 10 and Windows 11 (`#![windows_subsystem = "windows"]`).
- **Local toolchain (current machine):** Neither `rustc`/`cargo` nor MSVC C++ Build Tools are currently installed. Code must remain standard portable Windows Rust (`windows-sys`), buildable with `x86_64-pc-windows-gnu` (self-contained via `rustup`, no multi-GB VS C++ workload needed) as well as `x86_64-pc-windows-msvc`.
- **Release naming compatibility:** Output binary must be named `WirelessTaskBar.exe`, matching the existing GitHub Release asset name.
- **Versioning:** Start the Rust rewrite at `2.0.0` in `Cargo.toml` so it is strictly newer than GitHub's `v1.0.3` and never downgrades.
- **Trust boundaries (never cut):** HTTPS-only update requests using Windows system CA validation (`winhttp.dll`), strict host validation on API and download redirects, mandatory SHA-256 verification whenever GitHub returns an asset `digest` field, PE `MZ` header check, download size cap, and rollback on file-swap failure.

## 4. Approaches Considered

1. **Rust + pure Win32 (`windows-sys`, native `gdiplus` + `winhttp` + `bcrypt`) — Selected**
   - ~1.5–3 MB RAM, ~300–600 KB single `.exe`, ~2–3 threads, near-0% idle CPU, sub-second auto-updates, exact GDI+ pixel-grid icon parity, single Cargo dependency.
   - Trade-off: Full rewrite (~900–1,200 LOC) and installing `rustup` locally.
2. **Pure-Win32 C# NativeAOT (drop WinForms)**
   - ~3–6 MB RAM, ~4–6 MB `.exe`, ~4–6 threads. Still requires installing MSVC C++ Build Tools and rewriting all WinForms UI to Win32—nearly the same effort as Rust for a heavier result.
3. **Optimize existing C# + WinForms in-place**
   - Cuts idle CPU via Win32 events with zero new tooling, but RAM stays ~12–15 MB and every auto-update downloads a ~116 MB `.exe`.

## 5. Architecture & Detailed Design

### 5.1 Repository Layout
Replace the C# project files (`WirelessTaskBar.csproj`, `Program.cs`, `Aula.cs`, `Logitech.cs`, `Razer.cs`, `GenericHid.cs`) with a minimal Cargo crate (git history preserves the C# version) and update `README.md` and `.gitignore`:

- `Cargo.toml` — package `WirelessTaskBar`, `version = "2.0.0"`, `[[bin]] name = "WirelessTaskBar"`, single dependency `windows-sys`, size-optimized release profile (`opt-level = "z"`, `lto = true`, `codegen-units = 1`, `panic = "abort"`, `strip = true`).
- `src/main.rs` — entry point, CLI flags (`--selftest`, `--no-update`, `--updated`), single-instance mutex, `.old` cleanup, shared reading state (`Mutex<HashMap<String, Reading>>`), wiring between UI window, device coordinator, and updater.
- `src/win32.rs` — thin, safe wrappers around `cfgmgr32`, `hid`, `kernel32` overlapped I/O, and registry helpers.
- `src/tray.rs` — invisible top-level message window, `Shell_NotifyIconW` lifecycle, deterministic `uID` per device key, GDI+ flat API icon renderer + `Fit`, `WM_SETTINGCHANGE`/`WM_DPICHANGED`/`TaskbarCreated`/`WM_POWERBROADCAST`/`WM_DEVICECHANGE`, right-click popup menu (**Check for updates**, **Exit**), Windows 11 `PinToTaskbar` helper.
- `src/devices/` — one small focused file per device source:
  - `mod.rs` — `DeviceCoordinator` (single HID enumeration per topology change, manages Attack Shark stream thread and single USB/BT poller thread).
  - `bluetooth.rs` — Windows `cfgmgr32` Bluetooth battery + `pick_bluetooth` merging.
  - `shark.rs` — Attack Shark `1D57:FA60` overlapped stream reader + `parse_shark`.
  - `aula.rs` — Aula `3554:FA09` overlapped poll + `aula_sum` / `is_aula_reply`.
  - `logitech.rs` — Logitech HID++ 2.0 overlapped poll + parsers.
  - `razer.rs` — Razer 91-byte feature report poll + XOR/parsers.
  - `generic_hid.rs` — Standard HID Battery Strength (`0x06:0x20`) discovery cache + poll.
- `src/updater.rs` — GitHub Releases checker/downloader (`winhttp.dll`), minimal JSON field extractor, SemVer comparison, SHA-256 verification (`bcrypt.dll`), atomic `.exe` swap + relaunch.

### 5.2 Shared State & Event-Driven UI Loop (`tray.rs`)
- **Top-level invisible window** (`WS_OVERLAPPED`, never shown — **not** `HWND_MESSAGE`, because message-only windows do not receive `WM_SETTINGCHANGE`, `TaskbarCreated`, or broadcast `WM_DEVICECHANGE`).
- **Single-instance mutex:** `Local\WirelessTaskBar_SingleInstance`. On normal launch, if `ERROR_ALREADY_EXISTS`, exit `0` immediately. When launched with `--updated`, retry acquiring the mutex every 50 ms for up to 3 s so the exiting old version has time to release it, and once the first tray icon is added, show a silent balloon (`NIF_INFO | NIIF_INFO | NIIF_NOSOUND`): `"Updated WirelessTaskBar to v<CURRENT_VERSION>"`.
- **Startup cleanup:** Remove `<current_exe>.old` if present (retrying briefly for up to 1 s if the old process is still releasing its image mapping).
- **Change-driven `report()`:** Updating a reading in `Readings` updates `seen` in memory under the lock, and posts `WM_APP_SYNC` to the UI window **only** when the device is new, transitioning from stale back to fresh, or any rendered field (`name`, `kind`, `percent`, `charging`) changed. Passive 2 s Attack Shark packets with unchanged battery % cause zero UI thread wakeups.
- **Timers on the UI window (no 2 s polling):**
  - `TIMER_STALE`: single one-shot timer scheduled strictly to the earliest `seen + fresh` deadline among currently fresh readings (minimum 1 s). On fire, checks whether any reading actually expired; if refreshed in the meantime, simply reschedules to the next deadline without touching icons.
  - `TIMER_PIN`: armed only when a new tray icon is added (retries at +1 s, +5 s, +15 s, stopping early once all active icons' `NotifyIconSettings` entries have `IsPromoted = 1`).
  - `TIMER_DEVCHANGE`: 500 ms debounce timer armed by `WM_DEVICECHANGE` (registered via `RegisterDeviceNotificationW` for `GUID_DEVINTERFACE_HID`) so composite USB receivers arriving trigger one reconciliation pass instead of several.
  - `TIMER_UPDATE`: armed once at +15 s after startup, then rescheduled every 24 h (unless `--no-update` is passed).
- **System events:**
  - `WM_SETTINGCHANGE` (`ImmersiveColorSet`): re-reads `SystemUsesLightTheme` and syncs icons immediately.
  - `WM_DPICHANGED` / `WM_DISPLAYCHANGE`: re-reads `SM_CXSMICON` and redraws icons if icon pixel size changed.
  - `TaskbarCreated` (`RegisterWindowMessageW`): re-adds all visible tray icons (`NIM_ADD`) and arms `TIMER_PIN`.
  - `WM_POWERBROADCAST` (`PBT_APMRESUMEAUTOMATIC`): wakes the device coordinator immediately to refresh battery readings after sleep.
- **Deterministic tray icon `uID`:** Stable `u32` derived from device key (e.g., `"none" = 1`, FNV-1a 32-bit hash for device keys, avoiding `0` and `1`), so Windows 11 preserves pinned icon state across restarts and auto-updates.
- **Icon rendering:** Uses Windows' `gdiplus.dll` flat API (`GdiplusStartup` once at launch, `GdiplusShutdown` on exit) with the exact `GraphicsPath` + `GenericTypographic` + `PixelOffsetModeHalf` + `SmoothingModeAntiAlias` (glyph) / `SmoothingModeNone` (bar) + `Fit()` pixel-grid math from `Program.cs`. Always calls `DestroyIcon` on replaced or removed `HICON`s.
- **Context menu:** Right-clicking any tray icon opens a Win32 popup menu with two items:
  - **Check for updates** — triggers an immediate background check (with balloon feedback if up to date or failed).
  - **Exit** — stops workers, removes all tray icons, destroys `HICON`s, exits cleanly.

### 5.3 Device Coordinator & Thread Model (`devices/mod.rs`)
- **At startup and after each debounced `WM_DEVICECHANGE`:** Enumerate HID interface paths **once** (`CM_Get_Device_Interface_ListW`) and update device presence:
  - **Attack Shark (`vid_1d57&pid_fa60&mi_02`):** Starts a dedicated stream reader thread only when matching path(s) exist; stops it cleanly via an event handle + `CancelIoEx` when unplugged or exiting. Uses `FILE_FLAG_OVERLAPPED` + `WaitForMultipleObjects([io_event, stop_event])`. Zero threads when unplugged.
  - **Single Poller Thread** (waits on a wake/stop event):
    - **Aula (`3554:fa09`), Logitech (`046d`), Razer (`1532`):** Polled every 60 s **only while at least one matching HID path exists**. Aula and Logitech use overlapped `ReadFile` + `WaitForSingleObject` timeout instead of spawning throwaway threads every minute.
    - **Generic HID (non-vendor USB HID paths):** Maintains a cache of inspected paths for the current device list. On arrival, probes new paths **once** for Battery Strength (`0x06:0x20`), records only the paths that support it, and polls only those every 60 s. Removes departed paths and forgets their readings on removal.
    - **Bluetooth (`cfgmgr32`):** Checked at startup and on `WM_DEVICECHANGE`. While any Bluetooth-class device exists (`CM_Get_Device_ID_List(BluetoothClass)` non-empty), polls every 30 s; when no Bluetooth devices exist, pauses completely until the next `WM_DEVICECHANGE`.
    - When no polled USB devices and no Bluetooth devices are present, the poller thread sleeps indefinitely on its wake event (0 wakeups).
- **Resulting steady-state thread count on a PC with Attack Shark + Aula and no Bluetooth:** 3 threads (UI loop, Attack Shark reader, single USB poller) vs. 11 today.

### 5.4 Auto-Updater (`updater.rs`)
- **Trigger:** Background check 15 s after launch, every 24 h thereafter, or manually via **Check for updates**. Skipped for `--selftest` and `--no-update`. Guarded by an `AtomicBool` so only one check runs at a time.
- **Check:** `winhttp.dll` GET `https://api.github.com/repos/En1gM-a/WirelessTaskBar/releases/latest` (`User-Agent: WirelessTaskBar/2.0.0`, `Accept: application/vnd.github+json`, caching `ETag` in memory to send `If-None-Match` on subsequent 24 h checks).
- **Parse & compare:** Minimal hand-written JSON extractor (no external crate) skips `"draft": true` and `"prerelease": true`, reads `"tag_name"`, and parses strict `[v]MAJOR.MINOR.PATCH` SemVer (**our call:** reject any `-...` pre-release suffix by returning `None` so an accidentally unflagged pre-release tag never auto-updates users). Locates the asset where `"name": "WirelessTaskBar.exe"` to extract `"browser_download_url"` and optional `"digest"` (`"sha256:<hex>"`). Proceeds only if `remote_version > CURRENT_VERSION`.
- **Download & verify (silent):**
  - Enforces HTTPS (`WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP`) and checks initial URL starts with `https://github.com/En1gM-a/WirelessTaskBar/releases/download/` and final redirected URL (`WINHTTP_OPTION_URL`) is HTTPS on `github.com`, `objects.githubusercontent.com`, or `release-assets.githubusercontent.com`.
  - Streams to `<exe_dir>\WirelessTaskBar.exe.new` (hard cap 150 MB) while hashing with `bcrypt.dll` SHA-256.
  - Verifies first 2 bytes are `b"MZ"` and, when GitHub provided `digest`, requires exact SHA-256 match. Any failure (including read-only directory) deletes `.new` if created and aborts silently.
- **Atomic swap & relaunch:**
  1. Delete any stale `<current_exe>.old`.
  2. Rename `<current_exe>` → `<current_exe>.old` (`MoveFileExW` with `MOVEFILE_REPLACE_EXISTING`).
  3. Rename `<exe_dir>\WirelessTaskBar.exe.new` → `<current_exe>`. If this fails, roll back `<current_exe>.old` → `<current_exe>` and abort.
  4. Signal UI thread (`WM_APP_RELAUNCH`) to remove tray icons, release the single-instance mutex, spawn `<current_exe> --updated` via `CreateProcessW`, and exit cleanly.
- **Notification timing (our call):** Show the silent tray balloon (`"Updated WirelessTaskBar to vX.Y.Z"`) **after** the new binary starts and adds its tray icon (triggered by `--updated`), rather than pre-swap. On Windows 10/11, `Shell_NotifyIconW(NIM_DELETE)` immediately dismisses active balloons—so a pre-swap `"Updating..."` toast would vanish in under a second on a ~400 KB download or mislead the user if download/checksum verification failed.
- **Error policy:** Background checks/downloads fail completely silently (no popups when offline, rate-limited, or running from a read-only folder). Manual **Check for updates** displays a silent balloon with the outcome (`"Already up to date (vX.Y.Z)."` or `"Update check failed."`; if an update succeeds, the relaunched new binary shows `"Updated WirelessTaskBar to vX.Y.Z"`).

### 5.5 Testing & Verification
- Preserve every existing `--selftest` case (real Attack Shark & Aula frames, Bluetooth container merging & disconnected filtering, Logitech `0x1004`/`0x1000`/`0x1001`/voltage/kind, Razer XOR/percent/kind, Generic HID percent/`HIDP_VALUE_CAPS` 72-byte size, `Fit` glyph math, `PathBase`) and add self-test + `cargo test` unit tests for:
  - SemVer parsing & comparison (including `2.0.0 > 1.0.3`, pre-release rejection, `v` prefix).
  - GitHub release JSON extraction (including escaped quotes, asset selection, `digest` extraction, draft/prerelease skipping).
  - Download URL host/scheme validation and `bcrypt.dll` SHA-256 hashing.
  - File swap & rollback logic on a temp directory.
- Live verification on this PC: run the built `WirelessTaskBar.exe` alongside the real Attack Shark mouse and Aula keyboard, verify crisp icons, tooltips, `--selftest` exit code `0`, and measure actual RAM, thread count, idle CPU, and `.exe` size vs. the C# baseline.

## 6. Left to the Builder

- Exact Rust toolchain installation step (`rustup` with `x86_64-pc-windows-gnu` vs. `msvc` if preferred on this PC).
- Exact `windows-sys` feature list in `Cargo.toml` (keep minimal so compile stays fast).
- Exact internal channel/queue structure between `DeviceCoordinator` and `tray.rs`, and exact helper signatures in `win32.rs`.
- Updating `README.md` build instructions from .NET 10 to Rust (`cargo build --release`) and documenting auto-update behavior.
