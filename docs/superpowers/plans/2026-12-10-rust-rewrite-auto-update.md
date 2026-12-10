# WirelessTaskBar Rust Rewrite & Auto-Updater Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Rewrite WirelessTaskBar in Rust directly on Win32 to cut RAM/CPU/binary footprint, fix background polling waste, and add a silent GitHub Releases auto-updater with SHA-256 verification and post-relaunch taskbar notification.

**Architecture:** Single-dependency (`windows-sys = "0.59"`) native Windows binary using an invisible top-level `WS_OVERLAPPED` message window (`WM_DEVICECHANGE`, `WM_SETTINGCHANGE`, `WM_DPICHANGED`, `TaskbarCreated`, `WM_POWERBROADCAST`, dynamic one-shot stale timer), Windows' built-in `gdiplus.dll` flat API for pixel-grid tray icons, overlapped HID I/O coordinated by a single topology-driven `DeviceCoordinator` (1 Attack Shark thread when plugged + 1 shared USB/BT poller thread), and native `winhttp.dll` + `bcrypt.dll` for silent auto-updates.

**Tech Stack:** Rust (2021 edition, `x86_64-pc-windows-gnu` or `x86_64-pc-windows-msvc`), `windows-sys = "0.59"`, Win32 (`user32`, `shell32`, `advapi32`, `cfgmgr32`, `hid`, `kernel32`, `gdiplus`, `winhttp`, `bcrypt`).

**Spec:** [2026-12-10-rust-rewrite-auto-update-design.md](../specs/2026-12-10-rust-rewrite-auto-update-design.md)

## Global Constraints

- Output binary must be named `WirelessTaskBar.exe` (`#![windows_subsystem = "windows"]`, 64-bit Windows 10/11, PerMonitorV2 DPI aware).
- Version in `Cargo.toml` must start at `2.0.0` (strictly newer than GitHub's `v1.0.3` C# release so it never downgrades).
- Single Cargo dependency only: `windows-sys = "0.59"`. No async runtimes, HTTP/TLS crates, JSON crates, or tray/image crates.
- Size-optimized release profile: `opt-level = "z"`, `lto = true`, `codegen-units = 1`, `panic = "abort"`, `strip = true`.
- Preserve all 6 device sources (Windows Bluetooth, Attack Shark `1D57:FA60`, Aula `3554:FA09`, Logitech HID++ 2.0 `046D`, Razer `1532`, Generic HID Battery Strength `0x06:0x20`), all existing `--selftest` checks (exit `0`/`1`), exact GDI+ pixel-grid icon rendering, and Win11 `NotifyIconSettings` pinning.
- Update trust boundary: HTTPS-only via Windows TLS (`winhttp.dll`), strict host checks (`api.github.com`, `github.com`, `objects.githubusercontent.com`, `release-assets.githubusercontent.com`), 150 MB size cap, `MZ` PE header check, mandatory SHA-256 verification via `bcrypt.dll` when GitHub provides asset `digest`, atomic exe swap with rollback on failure, and silent balloon post-relaunch via `--updated`.
- Right-click menu has two items only: **Check for updates** and **Exit**. No settings UI, no Start-with-Windows toggle, no CI workflow.
- Known shortcuts carry a `// shortcut: <limit>, <when to upgrade>` comment.

## Review Focus

- **Unchanged passive reports waking the UI:** Attack Shark sends identical battery frames every ~2 s; `ReadingStore::report()` must refresh `seen` without requesting a UI redraw, except when recovering from stale (asleep) back to fresh, where it must trigger a redraw. *(Pinned in Task 1.)*
- **Non-USB / malformed / mixed-case HID paths:** Bluetooth HID paths (`\\?\hid#{00001812...}`), truncated paths, and uppercase `VID_046D&PID_C52B&COL02` must never panic on string slicing and must normalize identically to lowercase. *(Pinned in Task 3.)*
- **Non-ASCII / emoji Bluetooth names exceeding 127 UTF-16 code units:** Truncating tooltips into `[u16; 128]` must never split a UTF-16 surrogate pair or drop the trailing NUL. *(Pinned in Task 1.)*
- **Adversarial or multi-asset GitHub release JSON:** Escaped quotes in release body mentioning `"tag_name"` or `"WirelessTaskBar.exe"`, `WirelessTaskBar.exe` appearing as a non-first asset, `"draft": true`, `"prerelease": true`, or missing `"digest"` must parse accurately without false matches. *(Pinned in Task 5.)*
- **Failed exe swap rollback & untrusted download rejection:** A failed move of `.new` → current `.exe` after renaming current `.exe` → `.old` must restore `.old` → current `.exe`; non-HTTPS URLs, foreign redirect hosts, non-`MZ` payloads, and SHA-256 mismatches must abort without modifying the current `.exe`. *(Pinned in Task 5.)*

---

## File Map

| File | Responsibility |
|---|---|
| `Cargo.toml` | Crate metadata (`WirelessTaskBar` v`2.0.0`), minimal `windows-sys` feature list, release size profile |
| `src/state.rs` | `DeviceKind`, `BarColor`, `Reading`, `IconDesc`, `ReadingStore`, `describe()`, `tray_uid()`, `encode_tip_128()` |
| `src/win32.rs` | RAII `Handle`, UTF-16 helpers, `cfgmgr32`/`hid`/overlapped I/O/registry/mutex/process-spawn wrappers |
| `src/devices/mod.rs` | `DeviceCoordinator` (single HID scan on topology change, Attack Shark stream thread, single USB/BT poller thread) |
| `src/devices/bluetooth.rs` | Windows `cfgmgr32` Bluetooth battery poll & `pick_bluetooth()` container merging |
| `src/devices/shark.rs` | Attack Shark `1D57:FA60` passive overlapped stream reader & `parse_shark()` |
| `src/devices/aula.rs` | Aula `3554:FA09` overlapped poll, `aula_sum()`, `is_aula_reply()` |
| `src/devices/logitech.rs` | Logitech HID++ 2.0 overlapped poll & battery/voltage/kind parsers |
| `src/devices/razer.rs` | Razer 91-byte feature report poll & XOR/percent/kind helpers |
| `src/devices/generic_hid.rs` | `usb_vid()`, `usb_ids()`, `path_base()`, `is_hid_battery()`, `hid_percent()`, `GenericHidCache` |
| `src/icon.rs` | GDI+ flat API RAII token, `fit()` pixel-grid layout, `render_tray_icon()` → `HICON` |
| `src/tray.rs` | Invisible `WS_OVERLAPPED` window, `Shell_NotifyIconW`, Win32 events & timers, 2-item popup menu, Win11 pinning |
| `src/updater.rs` | `SemVer`, minimal JSON release parser, URL validator, `bcrypt.dll` SHA-256, `winhttp.dll` downloader, atomic swap + rollback |
| `src/main.rs` | Entry point, DPI awareness, `--selftest`/`--no-update`/`--updated`, mutex & `.old` cleanup, wiring |
| `.gitignore`, `README.md` | Ignore `/target`, document Rust build & auto-update, remove legacy `.cs`/`.csproj` files |

---

### Task 1: Toolchain Setup, Cargo Scaffold & Core State

**Files:**
- Create: `Cargo.toml`
- Create: `src/state.rs`
- Create: `src/main.rs` (minimal stub declaring `mod state;` until Task 6)

**Interfaces:**
- Consumes: standard library only.
- Produces (`src/state.rs`):
  - `pub enum DeviceKind { Device, Mouse, Keyboard, Headset, Bluetooth }` with `pub fn glyph(self) -> char` (`\u{E88E}`, `\u{E962}`, `\u{E765}`, `\u{E95B}`, `\u{E702}`)
  - `pub enum BarColor { Green, Red, Blue, Gray }` with `pub fn argb(self) -> u32` (`0xFF32CD32`, `0xFFFF0000`, `0xFF1E90FF`, `0xFF808080`)
  - `pub struct Reading { pub name: String, pub kind: DeviceKind, pub percent: u8, pub charging: bool, pub seen: Instant, pub fresh: Duration }`
  - `pub struct IconDesc { pub kind: DeviceKind, pub percent: i32, pub bar: BarColor, pub tip: String }`
  - `pub struct ReadingStore` (`new`, `report(&self, key: &str, name: String, kind: DeviceKind, percent: u8, charging: bool, fresh: Duration, now: Instant) -> bool`, `forget(&self, key: &str) -> bool`, `replace_prefix(&self, prefix: &str, entries: HashMap<String, Reading>, now: Instant) -> bool`, `snapshot(&self, now: Instant) -> (Vec<(String, IconDesc)>, Option<Duration>)`)
  - `pub fn describe(r: &Reading, now: Instant) -> IconDesc`
  - `pub fn tray_uid(key: &str) -> u32` (`"none" => 1`, deterministic FNV-1a 32-bit for others, never `0` or `1`)
  - `pub fn encode_tip_128(s: &str) -> [u16; 128]` (NUL-terminated, max 127 UTF-16 units, never splits surrogate pairs)

- [ ] **Step 1: Install Rust toolchain if missing**

Check `cargo --version`. If missing, install `rustup` via `winget install --id Rustlang.Rustup -e --source winget --accept-source-agreements --accept-package-agreements` (or `rustup-init.exe -y --default-host x86_64-pc-windows-gnu --profile minimal`) and ensure `x86_64-pc-windows-gnu` is the active default toolchain (since VS C++ Build Tools are not installed on this PC). Verify `cargo --version` and `rustc --version` succeed.

- [ ] **Step 2: Create `Cargo.toml` and minimal `src/main.rs` stub**

Create `Cargo.toml` with package `name = "wireless_taskbar"` (avoids snake_case lint warnings), `version = "2.0.0"`, `edition = "2021"`, `[[bin]] name = "WirelessTaskBar"` + `path = "src/main.rs"`, `windows-sys = { version = "0.59", features = [...] }` covering the 17 Win32 features (`Win32_Foundation`, `Win32_Devices_DeviceAndDriverInstallation`, `Win32_Devices_HumanInterfaceDevice`, `Win32_Devices_Properties`, `Win32_Graphics_Gdi`, `Win32_Graphics_GdiPlus`, `Win32_Networking_WinHttp`, `Win32_Security_Cryptography`, `Win32_Storage_FileSystem`, `Win32_System_IO`, `Win32_System_LibraryLoader`, `Win32_System_Power`, `Win32_System_Registry`, `Win32_System_Threading`, `Win32_UI_HiDpi`, `Win32_UI_Shell`, `Win32_UI_WindowsAndMessaging`), and the release profile (`opt-level = "z"`, `lto = true`, `codegen-units = 1`, `panic = "abort"`, `strip = true`). Create `src/main.rs` with `mod state; fn main() {}`.

- [ ] **Step 3: Write failing unit tests in `src/state.rs`**

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_colors_and_stale() {
        let t0 = Instant::now();
        let fresh = Duration::from_secs(60);
        let mk = |pct, chg| Reading {
            name: "Mouse".into(), kind: DeviceKind::Mouse,
            percent: pct, charging: chg, seen: t0, fresh,
        };
        assert_eq!(describe(&mk(80, false), t0).bar, BarColor::Green);
        assert_eq!(describe(&mk(20, false), t0).bar, BarColor::Red);
        assert_eq!(describe(&mk(15, true), t0).bar, BarColor::Blue);
        assert_eq!(describe(&mk(15, true), t0).tip, "Mouse: 15%, charging");
        let stale = describe(&mk(80, false), t0 + Duration::from_secs(61));
        assert_eq!(stale.bar, BarColor::Gray);
        assert_eq!(stale.tip, "Mouse: asleep (last 80%)");
    }

    #[test]
    fn report_skips_sync_when_unchanged_but_syncs_on_stale_recovery() {
        let store = ReadingStore::new();
        let t0 = Instant::now();
        let fresh = Duration::from_secs(60);
        assert!(store.report("shark", "M".into(), DeviceKind::Mouse, 78, false, fresh, t0));
        // Same value while fresh: refreshes `seen`, no UI redraw needed
        assert!(!store.report("shark", "M".into(), DeviceKind::Mouse, 78, false, fresh, t0 + Duration::from_secs(2)));
        // Changed percent: must redraw
        assert!(store.report("shark", "M".into(), DeviceKind::Mouse, 77, false, fresh, t0 + Duration::from_secs(4)));
        // Same value AFTER going stale: must redraw to restore color from gray
        assert!(store.report("shark", "M".into(), DeviceKind::Mouse, 77, false, fresh, t0 + Duration::from_secs(70)));
    }

    #[test]
    fn snapshot_fallback_and_earliest_stale_deadline() {
        let store = ReadingStore::new();
        let t0 = Instant::now();
        let (items, next) = store.snapshot(t0);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].0, "none");
        assert_eq!(items[0].1.percent, -1);
        assert_eq!(items[0].1.bar, BarColor::Gray);
        assert!(next.is_none());

        store.report("a", "A".into(), DeviceKind::Mouse, 50, false, Duration::from_secs(60), t0);
        store.report("b", "B".into(), DeviceKind::Keyboard, 90, false, Duration::from_secs(180), t0);
        let (items, next) = store.snapshot(t0 + Duration::from_secs(10));
        assert_eq!(items.len(), 2);
        assert_eq!(next, Some(Duration::from_secs(50)));
    }

    #[test]
    fn tray_uid_deterministic_and_non_reserved() {
        assert_eq!(tray_uid("none"), 1);
        let a = tray_uid("shark");
        let b = tray_uid("aula");
        assert_eq!(a, tray_uid("shark"));
        assert_ne!(a, b);
        assert!(a >= 2 && b >= 2);
    }

    #[test]
    fn encode_tip_128_preserves_utf16_surrogate_boundaries() {
        // 126 ASCII chars + 1 emoji (2 UTF-16 code units = 128 > 127) must drop the whole emoji, not split it
        let s = format!("{}🎧", "a".repeat(126));
        let buf = encode_tip_128(&s);
        assert_eq!(buf[126], 0);
        assert_eq!(buf[127], 0);
        assert_eq!(String::from_utf16(&buf[..126]).unwrap(), "a".repeat(126));
    }
}
```

- [ ] **Step 4: Run `cargo test state` to verify it fails**

Run: `cargo test state`
Expected: FAIL (unresolved symbols in `src/state.rs`).

- [ ] **Step 5: Implement `src/state.rs`**

Implement `DeviceKind`, `BarColor`, `Reading`, `IconDesc`, `ReadingStore`, `describe`, `tray_uid`, and `encode_tip_128`. In `ReadingStore::report`, check whether the prior entry existed, whether `now.saturating_duration_since(prev.seen) > prev.fresh`, and whether `(name, kind, percent, charging)` changed; always update `seen` and `fresh`. In `snapshot`, sort keys for stable ordering, return `"none"` fallback (`"WirelessTaskBar: no device is reporting battery"`) when empty, and return the minimum remaining duration until `seen + fresh` across all currently-fresh readings.

- [ ] **Step 6: Run `cargo test state` to verify all pass**

Run: `cargo test state`
Expected: PASS (5 tests).

- [ ] **Step 7: Commit**

```powershell
git add Cargo.toml Cargo.lock src/main.rs src/state.rs
git commit -m "feat: scaffold Rust crate and core reading state"
```

---

### Task 2: Win32 Wrapper Layer (`src/win32.rs`)

**Files:**
- Create: `src/win32.rs`
- Modify: `src/main.rs` (add `mod win32;`)

**Interfaces:**
- Consumes: `windows-sys`.
- Produces (`src/win32.rs`):
  - `pub struct Handle(pub HANDLE)` with `Drop` (`CloseHandle`) and `is_valid()`
  - `pub fn to_wide(s: &str) -> Vec<u16>` (NUL-terminated) and `pub fn from_wide(buf: &[u16]) -> String`
  - `pub fn split_multi_sz(buf: &[u16]) -> Vec<String>`
  - `pub fn hid_paths() -> Vec<String>` (`CM_Get_Device_Interface_List_SizeW` + `CM_Get_Device_Interface_ListW` for `{4D1E55B2-F16F-11CF-88CB-001111000030}`)
  - `pub fn device_ids(class_guid: Option<&str>) -> Option<Vec<String>>` (`CM_GETIDLIST_FILTER_PRESENT`, `| CM_GETIDLIST_FILTER_CLASS` when `Some`)
  - `pub fn locate_devnode(id: &str) -> Option<u32>` and `pub fn devnode_prop(dev: u32, key: &DEVPROPKEY) -> Option<Vec<u8>>`
  - `pub fn open_hid(path: &str, access: u32, overlapped: bool) -> Option<Handle>` (`FILE_SHARE_READ | FILE_SHARE_WRITE`, `OPEN_EXISTING`, optional `FILE_FLAG_OVERLAPPED`)
  - `pub fn hid_caps(h: HANDLE) -> Option<HIDP_CAPS>` and `pub fn hid_product_string(h: HANDLE, fallback: &str) -> String`
  - `pub fn create_event(manual_reset: bool) -> Option<Handle>` and `pub fn set_event(h: HANDLE)`
  - `pub fn read_file_overlapped(h: HANDLE, buf: &mut [u8], io_event: HANDLE, stop_event: Option<HANDLE>, timeout_ms: u32) -> ReadStatus` (`ReadStatus::Bytes(usize) | ReadStatus::Timeout | ReadStatus::Stopped | ReadStatus::Error`)
  - `pub fn write_file_overlapped(h: HANDLE, buf: &[u8], io_event: HANDLE, timeout_ms: u32) -> bool`
  - `pub fn is_light_theme() -> bool` (`HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\SystemUsesLightTheme == 1`)
  - `pub fn pin_to_taskbar(exe_suffix: &str) -> bool` (sets `IsPromoted = 1` on `HKCU\Control Panel\NotifyIconSettings\*` matching `ExecutablePath` ending with `exe_suffix`, case-insensitive; returns `true` if at least one matching key exists and all matching keys are now promoted)
  - `pub fn acquire_single_instance(retry_ms: u32) -> Option<Handle>` (`CreateMutexW` on `Local\WirelessTaskBar_SingleInstance`; retries every 50 ms up to `retry_ms` on `ERROR_ALREADY_EXISTS`)
  - `pub fn cleanup_old_exe(current_exe: &Path)` (removes `<current_exe>.old`, retrying briefly up to 1 s)
  - `pub fn spawn_exe(exe: &Path, args: &str) -> bool` (`CreateProcessW` with properly quoted path + args)

- [ ] **Step 1: Write failing unit tests in `src/win32.rs`**

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;
    use windows_sys::Win32::Devices::HumanInterfaceDevice::HIDP_VALUE_CAPS;

    #[test]
    fn hidp_value_caps_is_72_bytes() {
        assert_eq!(size_of::<HIDP_VALUE_CAPS>(), 72);
    }

    #[test]
    fn multi_sz_and_wide_roundtrip() {
        let wide = to_wide("WH-1000XM4");
        assert_eq!(*wide.last().unwrap(), 0);
        assert_eq!(from_wide(&wide), "WH-1000XM4");
        let multi: Vec<u16> = "one\0two\0\0".encode_utf16().collect();
        assert_eq!(split_multi_sz(&multi), vec!["one", "two"]);
    }

    #[test]
    fn hid_paths_and_device_ids_succeed_on_windows() {
        assert!(device_ids(None).is_some());
        let _ = hid_paths(); // must not crash
    }
}
```

- [ ] **Step 2: Run `cargo test win32` to verify it fails**

Run: `cargo test win32`
Expected: FAIL (module/functions missing).

- [ ] **Step 3: Implement `src/win32.rs`**

Implement all listed wrappers cleanly using `windows-sys`. For `read_file_overlapped`, pass an `OVERLAPPED` with `hEvent = io_event`; if `ReadFile` fails with `ERROR_IO_PENDING`, wait with `WaitForMultipleObjects` on `[io_event, stop_event]` (or `WaitForSingleObject(io_event, timeout_ms)`); on timeout or stop, call `CancelIoEx(h, &ov)` and `GetOverlappedResult(h, &ov, ..., TRUE)` before returning so the stack `OVERLAPPED` and `buf` are never accessed by the kernel after return! Apply the same cancel+drain discipline to `write_file_overlapped`.

- [ ] **Step 4: Run `cargo test win32` to verify all pass**

Run: `cargo test win32`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```powershell
git add src/main.rs src/win32.rs
git commit -m "feat: add safe Win32 cfgmgr32, HID overlapped I/O, and registry wrappers"
```

---

### Task 3: Device Protocol Modules & Coordinator (`src/devices/*.rs`)

**Files:**
- Create: `src/devices/generic_hid.rs`
- Create: `src/devices/bluetooth.rs`
- Create: `src/devices/shark.rs`
- Create: `src/devices/aula.rs`
- Create: `src/devices/logitech.rs`
- Create: `src/devices/razer.rs`
- Create: `src/devices/mod.rs`
- Modify: `src/main.rs` (add `mod devices;`)

**Interfaces:**
- Consumes: `crate::state::{DeviceKind, Reading, ReadingStore}`, `crate::win32::*`.
- Produces:
  - `devices::generic_hid`: `usb_vid(&str) -> Option<String>`, `usb_ids(&str) -> Option<String>`, `path_base(&str) -> String`, `is_hid_battery(&HIDP_VALUE_CAPS) -> bool`, `hid_percent(u32, i32, i32) -> u8`, `GenericHidCache` (`reconcile(&mut self, paths: &[String], store: &ReadingStore, notify: &dyn Fn())`, `poll(&self, store: &ReadingStore, notify: &dyn Fn())`)
  - `devices::bluetooth`: `BtNode`, `pick_bluetooth(&[BtNode], Instant) -> HashMap<String, Reading>`, `has_bluetooth_devices() -> bool`, `poll_windows_battery(&ReadingStore, &dyn Fn()) -> bool`
  - `devices::shark`: `parse_shark(&[u8]) -> Option<(u8, bool)>`, `spawn_shark_reader(paths: Vec<String>, stop: Arc<Handle>, store: Arc<ReadingStore>, notify: Arc<dyn Fn() + Send + Sync>) -> JoinHandle<()>`
  - `devices::aula`: `aula_sum(&[u8]) -> u8`, `is_aula_reply(&[u8]) -> bool`, `poll_aula(paths: &[String], stop: HANDLE, store: &ReadingStore, notify: &dyn Fn())`
  - `devices::logitech`: `is_logi_reply(&[u8], &[u8]) -> bool`, `parse_logi_battery(u16, &[u8]) -> Option<(u8, bool)>`, `logi_voltage(u16) -> u8`, `logi_kind(u8) -> DeviceKind`, `poll_logi(paths: &[String], stop: HANDLE, store: &ReadingStore, notify: &dyn Fn())`
  - `devices::razer`: `razer_req(u8, u8) -> [u8; 91]`, `razer_xor(&[u8]) -> u8`, `razer_percent(u8) -> u8`, `razer_kind(&str) -> DeviceKind`, `poll_razer(paths: &[String], store: &ReadingStore, notify: &dyn Fn())`
  - `devices::DeviceCoordinator`: `start(store: Arc<ReadingStore>, notify: Arc<dyn Fn() + Send + Sync>) -> Self`, `on_device_change(&self)`, `on_power_resume(&self)`, `stop(self)`

- [ ] **Step 1: Write failing protocol unit tests across `src/devices/*.rs`**

Port every single C# `--selftest` protocol assertion verbatim as unit tests in their owning modules, plus Review Focus #2 (non-USB / short / uppercase HID paths):
- `shark.rs`: `[0x03, 0xB1, 0x40, 0x01, 0x4E] => Some((78, false))`, `[0x03, 0xE5, 0x40, 0x03, 0x64] => Some((100, true))`, wrong msg type `0x01 => None`, `101% => None`, 3-byte frame `=> None`.
- `bluetooth.rs`: `headset` (3 nodes → 1 entry `"WH-1000XM4"`, `Headset`, `80`), `headsetOff` (Bluetooth node disconnected → 0 entries), `mouseWithKeys` (mouse + keyboard nodes → `Mouse`, `60`), `other` (`"Pen"` → `Bluetooth`, `50`).
- `aula.rs`: real captured hex `134A0100026401` + 24 zeros + `C5` (`true`), echoed request `134A00` + 32 zeros + `5D` (`false`), bad checksum `...C6` (`false`), MCHOSE zero-checksum reply (`f[19]==0 && f[2]==1 && f[3]==0` → `true`).
- `logitech.rs`: `0x1004` (`73%` charging & level flag `4` → `50%`), `0x1000` (`40%` charging), `0x1001` (`4200 mV` → `100%` charging), `logi_voltage(4200)==100`, `logi_voltage(3400)==0`, `logi_kind` (`0=>Keyboard`, `4=>Mouse`, `8=>Headset`, `1=>Device`), `is_logi_reply` match & mismatch.
- `razer.rs`: `razer_req(0x1F, 0x80)[89] == 0x85`, `razer_xor(&razer_req(0x3F, 0x84)) == razer_req(0x3F, 0x84)[89]`, `razer_percent(255)==100`, `razer_percent(128)==50`, `razer_kind` for `"Razer BlackWidow V3"`, `"Razer Kraken"`, `"Razer DeathAdder"`.
- `generic_hid.rs`: `hid_percent(50,0,100)==50`, `(200,0,255)==78`, `(300,0,100)==100`, `(0,1,5)==0`; `path_base(r"\\?\hid#vid_046d&pid_c52b&mi_02&col02#8&1#{x}") == r"\\?\hid#vid_046d&pid_c52b&mi_02#8&1#{x}"`; **Review Focus #2:** `usb_vid(r"\\?\HID#VID_046D&PID_C52B&COL02#...") == Some("046d")`, `usb_vid(r"\\?\hid#{00001812-0000-1000-8000-00805f9b34fb}") == None`, `usb_vid("short") == None`, `usb_ids("short") == None`, `path_base(r"\\?\HID#VID_046D&COL02#x")` drops `&COL02` case-insensitively without regex dependency.

- [ ] **Step 2: Run `cargo test devices` to verify it fails**

Run: `cargo test devices`
Expected: FAIL (modules/functions not implemented).

- [ ] **Step 3: Implement all 6 device modules + `DeviceCoordinator`**

- `generic_hid.rs`: Case-insensitive ASCII parsing without regex; `GenericHidCache` caches inspected non-vendor USB paths (`not in ["1d57", "3554", "046d", "1532"]`), inspects each newly arrived path **once** to see if any feature/input value cap matches `usage_page == 6 && usage == 0x20`, stores only matching paths, polls only those every 60 s, and forgets vanished paths on topology change. Add `// shortcut: untested on real hardware with this usage; charging is never reported because the usage has no such flag.`
- `bluetooth.rs`: Exact `DEVPKEY` GUIDs/PIDs and setup class GUIDs from `Program.cs`. `poll_windows_battery` checks `device_ids(Some(BLUETOOTH_CLASS))` first, skips full device scan if empty, and updates `store.replace_prefix("win:", ...)`. Add `// shortcut: untested on real Bluetooth hardware on this PC.`
- `shark.rs`: Filters `vid_1d57&pid_fa60&mi_02`, opens with `GENERIC_READ` + `FILE_FLAG_OVERLAPPED`, loops on `read_file_overlapped(..., INFINITE)` interrupted cleanly by `stop` event, calls `store.report("shark", "Attack Shark mouse (2.4G)", Mouse, percent, charging, 60s)` and invokes `notify()` only when `report` returns `true`. On unplug/error, calls `store.forget("shark")`.
- `aula.rs`: Opens matching `vid_3554&pid_fa09` collection (`UsagePage` `0xFF02` or `0xFF04`, `Usage == 2`, in/out len `>= 20`) with `FILE_FLAG_OVERLAPPED`. Sends up to 3 requests (`13 4A <sent&1> ... <sum>`), reading replies with `read_file_overlapped(..., 1300 ms)` (no throwaway thread!), draining frames within each 1.3 s window until `is_aula_reply` matches. Calls `store.report("aula", "Aula keyboard (2.4G)", Keyboard, f[5], f[6] >> 4 == 1, 30 min)`. If no receiver path is present, `store.forget("aula")`.
- `logitech.rs`: Opens `046d` long collection (`UsagePage == 0xFF00`, `Usage == 2`, out `== 20`, in `>= 20`) with `FILE_FLAG_OVERLAPPED` (separate read/write overlapped handles or single overlapped handle), performs 1 s deadline overlapped reads per `ask()` (no throwaway thread!). Probes `0xFF` then slots `1..=6` with `ping`, queries features `0x1004`/`0x1000`/`0x1001` and `0x0005` (name + kind), reports with `3 min` fresh window, forgets departed receivers. Add `// shortcut: untested on real Logitech hardware.`
- `razer.rs`: Matches `1532` with `FeatureReportByteLength == 91`, tries `RAZER_TRANSACTIONS = [0x1F, 0x3F, 0xFF, 0x08, 0x9F]`, 3 retries with 40 ms sleep on busy status `1`, reads `0x80` battery + `0x84` charging, reports with `3 min` fresh window, forgets departed devices. Add `// shortcut: untested on real Razer hardware.`
- `mod.rs` (`DeviceCoordinator`): Maintains an atomic `topology_dirty` flag + wake event + stop event. Runs **one** poller thread that:
  1. On startup or when `topology_dirty` is set: calls `win32::hid_paths()` ONCE, reconciles Attack Shark reader thread (starts only if `1d57:fa60&mi_02` exists and not already running; signals stop if removed), reconciles `GenericHidCache`, checks `has_bluetooth_devices()`, and forgets vanished vendor readings.
  2. Polls only the categories currently present (Bluetooth every 30 s when present; Aula/Logitech/Razer/matching GenericHid every 60 s when present).
  3. Sleeps on `WaitForMultipleObjects([wake_event, stop_event], next_due_ms)` — when nothing needs polling, passes `INFINITE` (zero wakeups!).

- [ ] **Step 4: Run `cargo test devices` to verify all pass**

Run: `cargo test devices`
Expected: PASS (all protocol & path tests green).

- [ ] **Step 5: Commit**

```powershell
git add src/main.rs src/devices/
git commit -m "feat: implement all 6 device readers with overlapped I/O and topology coordinator"
```

---

### Task 4: Pixel-Grid GDI+ Icon Renderer & Event-Driven Tray Window (`src/icon.rs`, `src/tray.rs`)

**Files:**
- Create: `src/icon.rs`
- Create: `src/tray.rs`
- Modify: `src/main.rs` (add `mod icon; mod tray;`)

**Interfaces:**
- Consumes: `crate::state::{BarColor, DeviceKind, IconDesc, ReadingStore, encode_tip_128, tray_uid}`, `crate::win32::*`, `crate::devices::DeviceCoordinator`.
- Produces:
  - `src/icon.rs`:
    - `pub struct GdiplusGuard` (`init() -> Option<Self>`, shuts down on `Drop`)
    - `pub fn fit(right: f32, bottom: f32, height: f32, s: i32, h: i32) -> (bool, i32, i32)`
    - `pub fn render_tray_icon(size: i32, glyph: char, percent: i32, bar: BarColor, light: bool) -> Option<HICON>`
  - `src/tray.rs`:
    - `pub const WM_TRAYICON: u32 = WM_APP + 1;`
    - `pub const WM_APP_SYNC: u32 = WM_APP + 2;`
    - `pub const WM_APP_BALLOON: u32 = WM_APP + 3;`
    - `pub const WM_APP_RELAUNCH: u32 = WM_APP + 4;`
    - `pub fn post_balloon(hwnd: isize, title: String, body: String)`
    - `pub fn post_relaunch(hwnd: isize)`
    - `pub fn run_tray_loop(store: Arc<ReadingStore>, initial_balloon: Option<String>, no_update: bool, on_check_update: Arc<dyn Fn(bool, isize) + Send + Sync>, on_setup_coordinator: impl FnOnce(isize) -> DeviceCoordinator) -> bool` (returns `true` if exiting for update relaunch, `false` on normal Exit)

- [ ] **Step 1: Write failing unit tests in `src/icon.rs`**

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon;

    #[test]
    fn fit_matches_csharp_pixel_grid_cases() {
        // Mouse glyph bounds (x=2, y=0, w=11, h=16 -> right=13, bottom=16) at 16 px, h=2
        assert_eq!(fit(13.0, 16.0, 16.0, 16, 2), (false, -1, 0));
        // Keyboard glyph bounds (x=0, y=2, w=16, h=11 -> right=16, bottom=13) at 16 px, h=2
        assert_eq!(fit(16.0, 13.0, 11.0, 16, 2), (true, 0, -1));
    }

    #[test]
    fn render_tray_icon_produces_valid_hicon() {
        let _gdip = GdiplusGuard::init().expect("GDI+ init");
        let hicon = render_tray_icon(16, DeviceKind::Mouse.glyph(), 78, BarColor::Green, false)
            .expect("render icon");
        assert!(!hicon.is_null());
        unsafe { assert_ne!(DestroyIcon(hicon), 0); }
    }
}
```

- [ ] **Step 2: Run `cargo test icon` to verify it fails**

Run: `cargo test icon`
Expected: FAIL (`src/icon.rs` missing).

- [ ] **Step 3: Implement `src/icon.rs`**

Use `GdiplusStartup` / `GdiplusShutdown`, `GdipCreateFontFamilyFromName("Segoe Fluent Icons")` falling back to `"Segoe MDL2 Assets"` (cached once), `GdipCreatePath` + `GdipAddPathString` with `GdipStringFormatGetGenericTypographic` and emSize `size as f32` (pixels), `GdipGetPathWorldBounds` → `fit()`, `GdipCreateBitmapFromScan0(size, size, 0, PixelFormat32bppARGB, null_mut(), &mut bmp)`, `GdipSetPixelOffsetMode(PixelOffsetModeHalf)`, `GdipSetSmoothingMode(SmoothingModeAntiAlias)` for `GdipFillPath`, `GdipResetWorldTransform`, `GdipSetSmoothingMode(SmoothingModeNone)` for track (`0x78808080`) + fill (`bar.argb()`), and `GdipCreateHICONFromBitmap`. Free every GDI+ object (brushes, graphics, path, format, font family, bitmap) cleanly!

- [ ] **Step 4: Implement `src/tray.rs`**

Create a hidden top-level `WS_OVERLAPPED` window (NOT `HWND_MESSAGE`) registered with `RegisterDeviceNotificationW` for `GUID_DEVINTERFACE_HID` (`DEVICE_NOTIFY_WINDOW_HANDLE`). Track active tray icons in a map `key -> (u32 /*uid*/, HICON, IconDesc, bool /*light*/, i32 /*size*/)`.
- On `WM_APP_SYNC` (and startup): call `store.snapshot(Instant::now())`, remove gone icons (`NIM_DELETE` + `DestroyIcon`), add/update changed icons (`NIM_ADD`/`NIM_MODIFY`, `DestroyIcon` old handle), arm `TIMER_PIN` (+1 s, +5 s, +15 s) when new icons appear, and set one-shot `TIMER_STALE` to `next_stale_delay` (clamped `>= 1000 ms`, killed if `None`). If `initial_balloon` is `Some` on first sync, show it once on the first active icon (`NIF_INFO | NIIF_INFO | NIIF_NOSOUND`).
- On `WM_TRAYICON` (`WM_RBUTTONUP` / `WM_CONTEXTMENU`): show 2-item popup menu (`Check for updates` -> calls `on_check_update(true, hwnd)`, `Exit` -> `PostQuitMessage(0)`), with `SetForegroundWindow` + `PostMessageW(hwnd, WM_NULL, 0, 0)`.
- On `WM_SETTINGCHANGE` (`ImmersiveColorSet`): refresh `light = is_light_theme()` and re-sync.
- On `WM_DPICHANGED` / `WM_DISPLAYCHANGE`: refresh `icon_size = GetSystemMetrics(SM_CXSMICON).max(16)` and re-sync if changed.
- On `TaskbarCreated` (`RegisterWindowMessageW`): re-add all icons via `NIM_ADD` and arm `TIMER_PIN`.
- On `WM_DEVICECHANGE` (`DBT_DEVICEARRIVAL`, `DBT_DEVICEREMOVECOMPLETE`, `DBT_DEVNODES_CHANGED`): arm/reset 500 ms `TIMER_DEVCHANGE` -> calls `coordinator.on_device_change()`.
- On `WM_POWERBROADCAST` (`PBT_APMRESUMEAUTOMATIC`): calls `coordinator.on_power_resume()`.
- On `TIMER_UPDATE`: fires 15 s after startup, reschedules to 24 h (`86_400_000 ms`), calls `on_check_update(false, hwnd)`.
- On `WM_APP_BALLOON`: reads boxed `(title, body)` from `lParam`, displays silent `NIF_INFO` (`NIIF_INFO | NIIF_NOSOUND`) on the first active icon.
- On `WM_APP_RELAUNCH`: sets `relaunch = true` and `PostQuitMessage(0)`.
- On exit: `UnregisterDeviceNotification`, `NIM_DELETE` + `DestroyIcon` every icon, stop coordinator, return `relaunch`.

- [ ] **Step 5: Run `cargo test icon` and `cargo check`**

Run: `cargo test icon`
Expected: PASS (2 tests + clean compile of `tray.rs`).

- [ ] **Step 6: Commit**

```powershell
git add src/main.rs src/icon.rs src/tray.rs
git commit -m "feat: add GDI+ pixel-grid icon renderer and event-driven Win32 tray window"
```

---

### Task 5: Native `winhttp` + `bcrypt` Auto-Updater (`src/updater.rs`)

**Files:**
- Create: `src/updater.rs`
- Modify: `src/main.rs` (add `mod updater;`)

**Interfaces:**
- Consumes: `crate::win32::*`, `crate::tray::{post_balloon, post_relaunch}`.
- Produces (`src/updater.rs`):
  - `pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");`
  - `pub struct SemVer(pub u32, pub u32, pub u32)` with `pub fn parse(tag: &str) -> Option<Self>` (`Ord`)
  - `pub struct ReleaseInfo { pub tag: String, pub version: SemVer, pub download_url: String, pub sha256: Option<String> }`
  - `pub fn parse_release_json(json: &str) -> Option<ReleaseInfo>`
  - `pub fn validate_download_url(url: &str, allow_redirect_hosts: bool) -> bool`
  - `pub fn sha256_bytes(data: &[u8]) -> Option<String>` (lowercase 64-char hex via `bcrypt.dll`)
  - `pub fn swap_executable(current_exe: &Path, new_exe: &Path) -> Result<(), std::io::Error>` (renames `current` → `.old`, moves `new` → `current`, rolls back `.old` → `current` on failure)
  - `pub fn spawn_update_check(manual: bool, hwnd: isize)` (guarded by `AtomicBool`, caches ETag in a `Mutex<Option<String>>`)

- [ ] **Step 1: Write failing unit tests in `src/updater.rs`**

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parses_strict_and_rejects_prerelease() {
        assert_eq!(SemVer::parse("v2.0.1"), Some(SemVer(2, 0, 1)));
        assert_eq!(SemVer::parse("1.0.3"), Some(SemVer(1, 0, 3)));
        assert!(SemVer::parse("v2.0.0").unwrap() > SemVer::parse("v1.0.3").unwrap());
        assert_eq!(SemVer::parse("v2.1.0-beta.1"), None);
        assert_eq!(SemVer::parse("v2.1"), None);
        assert_eq!(SemVer::parse("not-a-ver"), None);
    }

    #[test]
    fn parse_release_json_handles_real_and_adversarial_payloads() {
        // Real shape with escaped quotes in body + non-first matching asset + digest
        let json = r#"{
            "tag_name": "v2.0.1",
            "draft": false,
            "prerelease": false,
            "body": "Fixes \"tag_name\": \"v9.9.9\" and \"WirelessTaskBar.exe\" mentions",
            "assets": [
                {"name": "notes.txt", "browser_download_url": "https://github.com/En1gM-a/WirelessTaskBar/releases/download/v2.0.1/notes.txt"},
                {"name": "WirelessTaskBar.exe", "digest": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef", "browser_download_url": "https://github.com/En1gM-a/WirelessTaskBar/releases/download/v2.0.1/WirelessTaskBar.exe"}
            ]
        }"#;
        let info = parse_release_json(json).expect("valid release");
        assert_eq!(info.version, SemVer(2, 0, 1));
        assert!(info.download_url.ends_with("/WirelessTaskBar.exe"));
        assert_eq!(info.sha256.as_deref(), Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"));

        // Draft and prerelease must return None
        assert!(parse_release_json(&json.replace("\"draft\": false", "\"draft\": true")).is_none());
        assert!(parse_release_json(&json.replace("\"prerelease\": false", "\"prerelease\": true")).is_none());
        // Missing digest is allowed (Option::None)
        let no_digest = r#"{"tag_name":"v2.0.2","draft":false,"prerelease":false,"assets":[{"name":"WirelessTaskBar.exe","browser_download_url":"https://github.com/En1gM-a/WirelessTaskBar/releases/download/v2.0.2/WirelessTaskBar.exe"}]}"#;
        assert_eq!(parse_release_json(no_digest).unwrap().sha256, None);
    }

    #[test]
    fn validate_download_url_enforces_https_and_github_hosts() {
        assert!(validate_download_url("https://github.com/En1gM-a/WirelessTaskBar/releases/download/v2.0.1/WirelessTaskBar.exe", false));
        assert!(!validate_download_url("http://github.com/En1gM-a/WirelessTaskBar/releases/download/v2.0.1/WirelessTaskBar.exe", false));
        assert!(!validate_download_url("https://evil.com/WirelessTaskBar.exe", false));
        assert!(validate_download_url("https://objects.githubusercontent.com/github-production-release-asset/123", true));
        assert!(validate_download_url("https://release-assets.githubusercontent.com/abc", true));
        assert!(!validate_download_url("https://objects.githubusercontent.com.evil.com/abc", true));
    }

    #[test]
    fn bcrypt_sha256_matches_known_vector() {
        assert_eq!(
            sha256_bytes(b"abc").as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
    }

    #[test]
    fn swap_executable_swaps_and_rolls_back_on_missing_new() {
        let dir = std::env::temp_dir().join(format!("wtb_swap_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cur = dir.join("WirelessTaskBar.exe");
        let new = dir.join("WirelessTaskBar.exe.new");
        std::fs::write(&cur, b"MZold").unwrap();

        // Missing new file must fail AND restore original cur
        assert!(swap_executable(&cur, &new).is_err());
        assert_eq!(std::fs::read(&cur).unwrap(), b"MZold");

        // Valid new file replaces cur and leaves .old
        std::fs::write(&new, b"MZnew").unwrap();
        swap_executable(&cur, &new).unwrap();
        assert_eq!(std::fs::read(&cur).unwrap(), b"MZnew");
        assert_eq!(std::fs::read(dir.join("WirelessTaskBar.exe.old")).unwrap(), b"MZold");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
```

- [ ] **Step 2: Run `cargo test updater` to verify it fails**

Run: `cargo test updater`
Expected: FAIL (`src/updater.rs` missing).

- [ ] **Step 3: Implement `src/updater.rs`**

- `SemVer::parse`: strips optional leading `v`, splits on `.` requiring exactly 3 ASCII-digit components (rejecting `-...` or extra parts).
- `parse_release_json`: Proper tiny recursive-descent / cursor JSON scanner (~90 lines) that respects strings, escapes (`\"`, `\\`, `\uXXXX`), nesting depth, arrays, and objects — so top-level `"tag_name"`, `"draft"`, `"prerelease"`, and `"assets"` array elements are extracted structurally without being tricked by text inside `"body"`.
- `validate_download_url`: Checks `https://`, extracts exact host (stopping at `/` or `?` or `:`), checks exact initial prefix `https://github.com/En1gM-a/WirelessTaskBar/releases/download/` when `allow_redirect_hosts == false`, or host in `["github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com"]` when `true`.
- `sha256_bytes` / streaming `Sha256Hasher`: Wraps `BCryptOpenAlgorithmProvider(BCRYPT_SHA256_ALGORITHM)` + `BCryptCreateHash` + `BCryptHashData` + `BCryptFinishHash` with RAII `Drop`.
- `winhttp_get_release` & `winhttp_download_to_file`: Uses `WinHttpOpen` (`WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY`), `WinHttpConnect`, `WinHttpOpenRequest` (`WINHTTP_FLAG_SECURE`), `WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP`, timeouts (10 s connect / 30 s read), sends `If-None-Match` ETag when cached, handles `304 Not Modified` as up-to-date. On download, checks final `WINHTTP_OPTION_URL` with `validate_download_url(..., true)`, streams chunks into `<exe_dir>\WirelessTaskBar.exe.new` capped at `150 * 1024 * 1024` bytes while feeding `Sha256Hasher`, verifies first 2 bytes == `b"MZ"` and exact `sha256` match whenever `info.sha256` is `Some`. Deletes `.new` on any error.
- `swap_executable`: Removes stale `<cur>.old`, moves `cur` → `.old` via `MoveFileExW(..., MOVEFILE_REPLACE_EXISTING)`, moves `new` → `cur`; on error moves `.old` → `cur` before returning `Err`.
- `spawn_update_check(manual, hwnd)`: Guarded by `AtomicBool`; spawns a short-lived thread that checks, downloads, verifies, swaps, and posts `WM_APP_RELAUNCH`. If `manual` is true and already up-to-date or failed, calls `post_balloon` with `"Already up to date (v{CURRENT_VERSION})."` or `"Update check failed."`; background failures stay completely silent.

- [ ] **Step 4: Run `cargo test updater` to verify all pass**

Run: `cargo test updater`
Expected: PASS (5 tests).

- [ ] **Step 5: Commit**

```powershell
git add src/main.rs src/updater.rs
git commit -m "feat: add WinHTTP + BCrypt SHA-256 GitHub Releases auto-updater"
```

---

### Task 6: Main Wiring, `--selftest` Parity, Legacy C# Removal, Docs & Live Verification

**Files:**
- Modify: `src/main.rs`
- Remove: `WirelessTaskBar.csproj`, `Program.cs`, `Aula.cs`, `Logitech.cs`, `Razer.cs`, `GenericHid.cs`
- Modify: `.gitignore`
- Modify: `README.md`

**Interfaces:**
- Consumes: all modules (`state`, `win32`, `devices`, `icon`, `tray`, `updater`).
- Produces: final `WirelessTaskBar.exe` binary supporting `--selftest`, `--no-update`, `--updated`.

- [ ] **Step 1: Implement full `src/main.rs` including `self_test()`**

Add `#![windows_subsystem = "windows"]` at top of `src/main.rs`. Parse CLI args:
- `--selftest`: run all protocol, Bluetooth, `HIDP_VALUE_CAPS` size, `fit`, `path_base`, SemVer, JSON release, URL validation, and `bcrypt` SHA-256 assertions; `std::process::exit(0)` on pass, `1` on fail.
- `--no-update`: disable scheduled update timer.
- `--updated`: pass `retry_ms = 3000` to `acquire_single_instance` and set `initial_balloon = Some(format!("Updated WirelessTaskBar to v{}", updater::CURRENT_VERSION))`.
In normal startup: call `SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)`, acquire single-instance mutex (exiting `0` if already running), call `cleanup_old_exe(&current_exe)`, initialize `GdiplusGuard`, run `tray::run_tray_loop(...)`, and if it returns `true` (update relaunch), drop the single-instance mutex BEFORE calling `win32::spawn_exe(&current_exe, "--updated")`.

- [ ] **Step 2: Remove legacy C# files and update `.gitignore` and `README.md`**

Remove `WirelessTaskBar.csproj`, `Program.cs`, `Aula.cs`, `Logitech.cs`, `Razer.cs`, `GenericHid.cs` (also clean local untracked `bin/` and `obj/` after stopping any old running C# `WirelessTaskBar.exe` once our Rust binary is ready). Update `.gitignore` to add `target/` (keeping `bin/` and `obj/` ignored too). Update `README.md` with Rust build instructions, `--selftest` command (`.\target\release\WirelessTaskBar.exe`), auto-update description, and updated module table.

- [ ] **Step 3: Build release binary & run full automated tests**

Run:
```powershell
cargo test
cargo build --release
(Start-Process .\target\release\WirelessTaskBar.exe -ArgumentList '--selftest' -Wait -PassThru).ExitCode
```
Expected: All `cargo test` unit tests PASS, release binary builds cleanly to `target\release\WirelessTaskBar.exe`, and `--selftest` returns exit code `0`.

- [ ] **Step 4: Live hardware & footprint verification on this PC**

1. Check size of `target\release\WirelessTaskBar.exe` (expected ~300–700 KB vs. 116.1 MB C# release).
2. Stop the old C# `WirelessTaskBar` process (if running), launch `.\target\release\WirelessTaskBar.exe --no-update` (and also verify normal launch without `--no-update` does not downgrade to `v1.0.3`!).
3. Wait ~10 s, verify with `Get-Process WirelessTaskBar` that RAM (working set & private bytes), thread count, and CPU are dramatically lower than the C# baseline (10.2 MB / 15.3 MB / 11 threads).
4. Verify single-instance guard (launching a second instance exits immediately leaving only 1 process).
5. Confirm live Attack Shark mouse & Aula keyboard icons appear cleanly (and ask the user to visually inspect taskbar icon sharpness if desired).

- [ ] **Step 5: Commit**

```powershell
git add -A
git commit -m "feat: complete Rust rewrite of WirelessTaskBar with auto-updater"
```
