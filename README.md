# WirelessTaskBar

See the battery level of your wireless mice, keyboards and headsets on the Windows taskbar.

Each device gets its own tray icon: the device's shape with a battery bar under or beside it. Hover an icon for the device name and exact %. No vendor software needed.

## What the icons mean

| Icon | Meaning |
|---|---|
| mouse, keyboard or headset shape | which device it is (anything else shows a USB plug) |
| bar under or beside the shape | battery level: the fuller the bar, the more charge |
| green / red / blue bar | normal / 20 % or less / charging |
| gray icon | no recent reading: the device is asleep or off |
| gray Bluetooth logo, no bar | no device is reporting battery right now |

Right-click any icon → **Check for updates** or **Exit**. On Windows 11 the icons pin themselves to the taskbar, so they never hide behind the **^** arrow. On Windows 10, choose them in *Settings → Personalization → Taskbar → Select which icons appear on the taskbar*.

## Supported devices

| Devices | Connection | Tested on real hardware |
|---|---|---|
| Anything Windows shows a battery % for in *Settings → Bluetooth & devices* (headsets, earbuds, mice, keyboards…) | Bluetooth | not yet |
| Attack Shark mice | 2.4 GHz receiver `1D57:FA60` | yes |
| Aula keyboards | 2.4 GHz receiver `3554:FA09` | yes |
| Logitech mice, keyboards and headsets (HID++ 2.0) | Unifying, Bolt or Lightspeed receiver, or cable | not yet |
| Razer mice, keyboards and headsets | receiver or cable | not yet |
| Any other USB device that reports the standard HID battery level | USB | not yet |

Not supported yet:
- SteelSeries, Corsair, HyperX and other brands that use a different protocol for each model
- older Logitech devices that only speak HID++ 1.0
- game controllers, which get the USB plug icon

See [Adding a device](#adding-a-device).

## Install and run

### Download

1. Download `WirelessTaskBar.exe` from the [latest release](https://github.com/En1gM-a/WirelessTaskBar/releases/latest). It's a single native Windows executable with no runtime to install.
2. Double-click it. The app isn't code-signed, so Windows may show *Windows protected your PC*: click **More info → Run anyway**.

Your devices' icons appear on the taskbar within a few seconds. You need 64-bit Windows 10 or 11.

### Build from source

You need 64-bit Windows 10 or 11; the steps below install everything else. Run the commands in **PowerShell**: press **Start**, type `PowerShell` and press Enter.

#### 1. Install the tools

```powershell
winget install --id Rustlang.Rustup -e --source winget
winget install --id Git.Git -e --source winget
```

The first line installs Rust (`rustup` / `cargo`); the second installs Git (skip Git if you download the code as a ZIP instead).

When they finish, **close PowerShell and open a new window**, then install the self-contained GNU toolchain (no Visual Studio C++ Build Tools workload needed; `x86_64-pc-windows-msvc` also works if you already have MSVC Build Tools):

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu
rustup default stable-x86_64-pc-windows-gnu
```

If PowerShell says `winget` isn't recognised, install *App Installer* from the Microsoft Store and try again, or install Rust from [rustup.rs](https://rustup.rs/) and [Git for Windows](https://git-scm.com/download/win).

#### 2. Get the code

```powershell
git clone https://github.com/En1gM-a/WirelessTaskBar.git
cd WirelessTaskBar
```

Without Git: on this repo's GitHub page click **Code → Download ZIP** and extract it. Then, in PowerShell, `cd` into the extracted `WirelessTaskBar-main` folder.

#### 3. Build and run

```powershell
cargo build --release
.\target\release\WirelessTaskBar.exe
```

Your devices' icons appear on the taskbar within a few seconds.

### After installing

- **Start with Windows:** press **Win + R**, type `shell:startup`, press Enter, and put a shortcut to `WirelessTaskBar.exe` in the folder that opens. Delete the shortcut to stop it.
- **Auto-updates:** `WirelessTaskBar.exe` checks [GitHub Releases](https://github.com/En1gM-a/WirelessTaskBar/releases/latest) over HTTPS (`WinHTTP`) 15 seconds after startup and every 24 hours thereafter, or when you right-click an icon → **Check for updates**. When a newer stable release exists, it validates the download host, verifies the asset's `SHA-256` digest via Windows `BCrypt` (and PE `MZ` header), atomically swaps the `.exe` with rollback on failure, relaunches with `--updated`, and shows a silent tray balloon once finished.
  - Pass `--no-update` to disable scheduled update checks (manual **Check for updates** remains available).
  - For a source build, you can also run `git pull` and repeat step 3.

## Device not showing?

- Check that it's in [Supported devices](#supported-devices) and switched on.
- **2.4 GHz devices:** the receiver must be plugged in and the device set to 2.4 GHz mode, not Bluetooth or cable.
- **Bluetooth devices:** if *Settings → Bluetooth & devices* shows no battery % for it, the device doesn't report one, so the app can't show one either.
- **Aula keyboards** only answer while awake. The app asks every minute, so a keyboard you switch on or wake with a key press shows within a minute.

## Self-test and unit tests

Run the Rust unit tests and the standalone `--selftest` binary check:

```powershell
cargo test
(Start-Process .\target\release\WirelessTaskBar.exe -ArgumentList '--selftest' -Wait -PassThru).ExitCode
```

`0` from `--selftest` means all protocol parsers (including real replies captured from an Attack Shark mouse and an Aula keyboard), Bluetooth container merging, HID layout math, SemVer comparison, release JSON extraction, URL validation, and `BCrypt` SHA-256 checks pass.

## How it works

Native Rust built directly on Win32 APIs via `windows-sys` (`cfgmgr32`, `hid`, `gdiplus`, `winhttp`, `bcrypt`, `kernel32`, `user32`, `shell32`, `advapi32`) with no async runtime or extra runtime dependencies. Tray updates and device topology changes are event-driven (`WM_DEVICECHANGE`, `WM_SETTINGCHANGE`, `WM_DPICHANGED`, `WM_POWERBROADCAST`, `TaskbarCreated`) with zero 2-second UI polling.

| File | Responsibility |
|---|---|
| [src/main.rs](src/main.rs) | Entry point, CLI flags (`--selftest`, `--no-update`, `--updated`), PerMonitorV2 DPI, single-instance mutex, `.old` cleanup |
| [src/state.rs](src/state.rs) | Thread-safe reading store, staleness/bar color rules, deterministic tray `uID`s, UTF-16 tooltip encoding |
| [src/win32.rs](src/win32.rs) | Safe Win32 wrappers for `cfgmgr32`, overlapped HID I/O, named mutex, registry theme/pinning, and process spawning |
| [src/tray.rs](src/tray.rs) | Hidden top-level message window, `Shell_NotifyIconW` lifecycle, DPI/theme/device/power handling, context menu |
| [src/icon.rs](src/icon.rs) | `Gdiplus` pixel-grid icon renderer and glyph/bar `fit()` layout |
| [src/updater.rs](src/updater.rs) | `WinHTTP` GitHub Releases checker/downloader, minimal JSON parser, `BCrypt` SHA-256 verification, atomic `.exe` swap |
| [src/devices/mod.rs](src/devices/mod.rs) | `DeviceCoordinator`: single HID enumeration per topology change, stream lifecycle, single USB/Bluetooth poller |
| [src/devices/bluetooth.rs](src/devices/bluetooth.rs) | Windows Bluetooth battery via `cfgmgr32` properties |
| [src/devices/shark.rs](src/devices/shark.rs) | Attack Shark `1D57:FA60` overlapped reader |
| [src/devices/aula.rs](src/devices/aula.rs) | Aula / MCHOSE `3554:FA09` overlapped poll |
| [src/devices/logitech.rs](src/devices/logitech.rs) | Logitech HID++ 2.0 overlapped poll |
| [src/devices/razer.rs](src/devices/razer.rs) | Razer 91-byte feature report poll |
| [src/devices/generic_hid.rs](src/devices/generic_hid.rs) | Standard HID Battery Strength (`0x06:0x20`) discovery cache and poll |

- **Bluetooth:** while at least one Bluetooth device is present, every 30 s the app reads the battery value Windows keeps for each device, `{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2`. When no Bluetooth device exists, polling pauses until `WM_DEVICECHANGE`.
  - A device with its connected flag (`{83DA6326-97A6-4088-9453-A1923F573B29} 15`) set to false is hidden.
  - A headset shows up in Windows as several parts (audio, hands-free, remote control). The app combines them into one icon named after the Bluetooth entry, and picks the shape from those parts.
- **Attack Shark:** when the receiver is connected, a dedicated overlapped reader listens for `03 xx 40 <state> <level>` about every 2 s (state `03` = charging). The app only listens and wakes the UI thread only when a rendered value changes.
- **Aula:** while the receiver is connected, once a minute the app sends the vendor app's battery request, `13 4A …` plus a checksum, and reads the % from byte 5 and charging from byte 6 of the reply (overlapped I/O with a 1.3 s timeout, up to 3 attempts so a dozing keyboard can wake).
- **Logitech:** HID++ 2.0 on the long HID++ channel, polled every 60 s while Logitech HID devices exist. The app looks up the battery feature (`0x1004`, `0x1000` or `0x1001`) and the name/type feature (`0x0005`). Devices behind a receiver are asked in slots 1–6.
- **Razer:** a 91-byte feature report with command class `07`: `80` for battery, `84` for charging, polled every 60 s while Razer HID devices exist across the transaction IDs that different models answer to.
- **Standard HID:** newly arrived non-vendor USB HID interfaces are inspected once for *Battery Strength* (usage page `0x06`, usage `0x20`) and only matching paths are polled every 60 s.

## Adding a device

1. Find the receiver's USB VID/PID and HID collections (Device Manager → the device → Details → Hardware Ids).
2. Find its battery protocol: an open-source project for the device, or what the vendor's own app sends and receives. Prefer listening, and only ever send a packet the vendor app also sends.
3. Add a focused module under `src/devices/` (like [src/devices/aula.rs](src/devices/aula.rs)) wired into [src/devices/mod.rs](src/devices/mod.rs), with a pure parser, unit tests, and a `--selftest` check in [src/main.rs](src/main.rs).

[BatteryHub's drivers](https://github.com/krisgfx9/Wireless-Device-Battery-Monitor/tree/main/src/drivers) document the protocols of about 100 brands and are the best place to start. BatteryHub is GPL-3.0, so take the protocol facts, not the code.

## Credits

- Attack Shark battery format: [Attack Shark Battery KDE](https://gitlab.com/gabriel17166/Attack-Shark-Battery-KDE) (MIT) by Gabriel Marques Ferrarezi.
- Bluetooth property notes: [nikvoronin/WmiPnp](https://github.com/nikvoronin/WmiPnp).
- Aula, Logitech and Razer protocol facts: [BatteryHub](https://github.com/krisgfx9/Wireless-Device-Battery-Monitor) (GPL-3.0; facts only, no code taken). BatteryHub in turn credits:
  - [PyFlat/Device-Battery-Info](https://github.com/PyFlat/Device-Battery-Info) and [womier-l65-linux](https://github.com/deepan-alve/womier-l65-linux) for Aula
  - [Solaar](https://github.com/pwr-Solaar/Solaar) for Logitech
  - [OpenRazer](https://github.com/openrazer/openrazer) for Razer
