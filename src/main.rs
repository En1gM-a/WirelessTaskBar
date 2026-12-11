#![cfg_attr(not(test), windows_subsystem = "windows")]

mod devices;
mod icon;
mod state;
mod tray;
mod updater;
mod win32;

use std::mem::size_of;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::HumanInterfaceDevice::HIDP_VALUE_CAPS;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

use devices::aula::{aula_sum, is_aula_reply};
use devices::bluetooth::{
    AUDIO_CLASS, BLUETOOTH_CLASS, BtNode, KEYBOARD_CLASS, MEDIA_CLASS, MOUSE_CLASS, pick_bluetooth,
};
use devices::generic_hid::{hid_percent, path_base};
use devices::logitech::{is_logi_reply, logi_kind, logi_voltage, parse_logi_battery};
use devices::razer::{razer_kind, razer_percent, razer_req, razer_xor};
use devices::shark::parse_shark;
use state::DeviceKind;
use updater::{CURRENT_VERSION, SemVer, parse_release_json, sha256_bytes, validate_download_url};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--selftest") {
        std::process::exit(if self_test() { 0 } else { 1 });
    }
    let no_update = args.iter().any(|a| a == "--no-update");
    let updated = args.iter().any(|a| a == "--updated");

    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let retry_ms = if updated { 3_000 } else { 0 };
    let Some(instance_mutex) = win32::acquire_single_instance(retry_ms) else {
        return;
    };

    let current_exe = std::env::current_exe().ok();
    if let Some(ref exe) = current_exe {
        win32::cleanup_old_exe(exe);
    }

    let Some(_gdip) = icon::GdiplusGuard::init() else {
        return;
    };

    let store = Arc::new(state::ReadingStore::new());
    let initial_balloon =
        updated.then(|| format!("Updated WirelessTaskBar to v{CURRENT_VERSION}"));
    let on_check_update: Arc<dyn Fn(bool, isize) + Send + Sync> = Arc::new(|manual, hwnd| {
        updater::spawn_update_check(manual, hwnd);
    });
    let store_for_coord = Arc::clone(&store);
    let relaunch = tray::run_tray_loop(
        store,
        initial_balloon,
        no_update,
        on_check_update,
        move |hwnd| {
            let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                if hwnd != 0 {
                    unsafe {
                        PostMessageW(hwnd as HWND, tray::WM_APP_SYNC, 0, 0);
                    }
                }
            });
            devices::DeviceCoordinator::start(store_for_coord, notify)
        },
    );
    let swapped = updater::finish_for_exit();

    if relaunch || swapped {
        drop(_gdip);
        drop(instance_mutex);
        if let Some(ref exe) = current_exe {
            let _ = relaunch_after_update(exe);
        }
    }
}

fn relaunch_after_update(exe: &Path) -> bool {
    relaunch_with(
        exe,
        win32::spawn_exe,
        updater::rollback_executable,
        std::thread::sleep,
    )
}

fn relaunch_with<S, R, W>(exe: &Path, mut spawn: S, mut rollback: R, mut sleep: W) -> bool
where
    S: FnMut(&Path, &str) -> bool,
    R: FnMut(&Path) -> std::io::Result<()>,
    W: FnMut(Duration),
{
    const MAX_ATTEMPTS: usize = 5;
    const RETRY_DELAY: Duration = Duration::from_millis(100);

    for attempt in 0..MAX_ATTEMPTS {
        if spawn(exe, "--updated") {
            return true;
        }
        if attempt + 1 < MAX_ATTEMPTS {
            sleep(RETRY_DELAY);
        }
    }

    if rollback(exe).is_ok() {
        return spawn(exe, "");
    }
    false
}

fn self_test_shark() -> bool {
    parse_shark(&[0x03, 0xB1, 0x40, 0x01, 0x4E]) == Some((78, false))
        && parse_shark(&[0x03, 0xE5, 0x40, 0x03, 0x64]) == Some((100, true))
        && parse_shark(&[0x03, 0xE5, 0x01, 0x00, 0x00]).is_none()
        && parse_shark(&[0x03, 0xB1, 0x40, 0x01, 0x65]).is_none()
        && parse_shark(&[0x03, 0xB1, 0x40]).is_none()
}

fn self_test_bluetooth() -> bool {
    let now = Instant::now();
    let bt_node = |container: &str, name: &str, class: u128, disconnected: bool, battery: i32| {
        BtNode {
            container: container.into(),
            name: name.into(),
            class,
            disconnected,
            battery,
        }
    };

    let headset = [
        bt_node("c1", "WH-1000XM4", BLUETOOTH_CLASS, false, -1),
        bt_node("c1", "WH-1000XM4 Hands-Free AG", MEDIA_CLASS, false, 80),
        bt_node("c1", "Headphones", AUDIO_CLASS, false, -1),
    ];
    let shown = pick_bluetooth(&headset, now);
    if shown.len() != 1 {
        return false;
    }
    let Some(h) = shown.get("win:c1") else {
        return false;
    };
    if h.name != "WH-1000XM4" || h.kind != DeviceKind::Headset || h.percent != 80 {
        return false;
    }

    let headset_off = [
        bt_node("c1", "WH-1000XM4", BLUETOOTH_CLASS, true, -1),
        bt_node("c1", "WH-1000XM4 Hands-Free AG", MEDIA_CLASS, false, 80),
    ];
    if !pick_bluetooth(&headset_off, now).is_empty() {
        return false;
    }

    let mouse_with_keys = [
        bt_node("c2", "MX Master 3", BLUETOOTH_CLASS, false, 60),
        bt_node("c2", "HID Keyboard Device", KEYBOARD_CLASS, false, -1),
        bt_node("c2", "HID-compliant mouse", MOUSE_CLASS, false, -1),
    ];
    let shown = pick_bluetooth(&mouse_with_keys, now);
    let Some(m) = shown.get("win:c2") else {
        return false;
    };
    if m.kind != DeviceKind::Mouse || m.percent != 60 {
        return false;
    }

    let other = [bt_node("c3", "Pen", BLUETOOTH_CLASS, false, 50)];
    let shown = pick_bluetooth(&other, now);
    shown
        .get("win:c3")
        .is_some_and(|r| r.kind == DeviceKind::Bluetooth && r.percent == 50)
}

fn self_test_aula() -> bool {
    let mut real_reply = [0u8; 20];
    real_reply[..7].copy_from_slice(&[0x13, 0x4A, 0x01, 0x00, 0x02, 0x64, 0x01]);
    real_reply[19] = 0xC5;

    let mut echoed_req = [0u8; 20];
    echoed_req[0] = 0x13;
    echoed_req[1] = 0x4A;
    echoed_req[19] = 0x5D;

    let mut bad_sum = real_reply;
    bad_sum[19] = 0xC6;

    let mut mchose_reply = real_reply;
    mchose_reply[19] = 0x00;

    aula_sum(&real_reply) == 0xC5
        && aula_sum(&echoed_req) == 0x5D
        && is_aula_reply(&real_reply)
        && !is_aula_reply(&echoed_req)
        && !is_aula_reply(&bad_sum)
        && is_aula_reply(&mchose_reply)
}

fn self_test_logitech() -> bool {
    parse_logi_battery(0x1004, &[0x11, 0xFF, 5, 0x1D, 73, 0, 1]) == Some((73, true))
        && parse_logi_battery(0x1004, &[0x11, 0xFF, 5, 0x1D, 0, 4, 0]) == Some((50, false))
        && parse_logi_battery(0x1000, &[0x11, 0xFF, 5, 0x0D, 40, 0, 4]) == Some((40, true))
        && parse_logi_battery(0x1001, &[0x11, 0xFF, 5, 0x0D, 0x10, 0x68, 0x80])
            == Some((100, true))
        && logi_voltage(4200) == 100
        && logi_voltage(3400) == 0
        && logi_kind(0) == DeviceKind::Keyboard
        && logi_kind(4) == DeviceKind::Mouse
        && logi_kind(8) == DeviceKind::Headset
        && logi_kind(1) == DeviceKind::Device
        && is_logi_reply(&[0x11, 0xFF, 5, 0x1D, 1, 0, 0], &[0x11, 0xFF, 5, 0x1D])
        && !is_logi_reply(&[0x11, 0x01, 5, 0x1D, 1, 0, 0], &[0x11, 0xFF, 5, 0x1D])
}

fn self_test_razer() -> bool {
    let req = razer_req(0x3F, 0x84);
    razer_req(0x1F, 0x80)[89] == 0x85
        && razer_xor(&req) == req[89]
        && razer_percent(255) == 100
        && razer_percent(128) == 50
        && razer_kind("Razer BlackWidow V3") == DeviceKind::Keyboard
        && razer_kind("Razer Kraken") == DeviceKind::Headset
        && razer_kind("Razer DeathAdder") == DeviceKind::Mouse
}

fn self_test_hid_and_layout() -> bool {
    hid_percent(50, 0, 100) == 50
        && hid_percent(200, 0, 255) == 78
        && hid_percent(300, 0, 100) == 100
        && hid_percent(0, 1, 5) == 0
        && size_of::<HIDP_VALUE_CAPS>() == 72
        && icon::fit(13.0, 16.0, 16.0, 16, 2) == (false, -1, 0)
        && icon::fit(16.0, 13.0, 11.0, 16, 2) == (true, 0, -1)
        && path_base(r"\\?\hid#vid_046d&pid_c52b&mi_02&col02#8&1#{x}")
            == r"\\?\hid#vid_046d&pid_c52b&mi_02#8&1#{x}"
}

fn self_test_updater() -> bool {
    let semver_ok = SemVer::parse(CURRENT_VERSION).is_some()
        && SemVer::parse("v2.0.1") == Some(SemVer(2, 0, 1))
        && SemVer::parse("1.0.3") == Some(SemVer(1, 0, 3))
        && SemVer::parse("v2.0.0") > SemVer::parse("v1.0.3")
        && SemVer::parse("v2.1.0-beta.1").is_none()
        && SemVer::parse("v2.1").is_none()
        && SemVer::parse("not-a-ver").is_none();
    if !semver_ok {
        return false;
    }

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
    let Some(info) = parse_release_json(json) else {
        return false;
    };
    let no_digest = r#"{"tag_name":"v2.0.2","draft":false,"prerelease":false,"assets":[{"name":"WirelessTaskBar.exe","browser_download_url":"https://github.com/En1gM-a/WirelessTaskBar/releases/download/v2.0.2/WirelessTaskBar.exe"}]}"#;
    let json_ok = info.tag == "v2.0.1"
        && info.version == SemVer(2, 0, 1)
        && info.download_url
            == "https://github.com/En1gM-a/WirelessTaskBar/releases/download/v2.0.1/WirelessTaskBar.exe"
        && info.sha256.as_deref()
            == Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        && parse_release_json(&json.replace("\"draft\": false", "\"draft\": true")).is_none()
        && parse_release_json(&json.replace("\"prerelease\": false", "\"prerelease\": true"))
            .is_none()
        && parse_release_json(no_digest).is_some_and(|r| r.sha256.is_none());
    if !json_ok {
        return false;
    }

    let url_ok = validate_download_url(
        "https://github.com/En1gM-a/WirelessTaskBar/releases/download/v2.0.1/WirelessTaskBar.exe",
        false,
    ) && !validate_download_url(
        "http://github.com/En1gM-a/WirelessTaskBar/releases/download/v2.0.1/WirelessTaskBar.exe",
        false,
    ) && !validate_download_url("https://evil.com/WirelessTaskBar.exe", false)
        && validate_download_url(
            "https://objects.githubusercontent.com/github-production-release-asset/123",
            true,
        )
        && validate_download_url("https://release-assets.githubusercontent.com/abc", true)
        && !validate_download_url("https://objects.githubusercontent.com.evil.com/abc", true)
        && !validate_download_url(
            "https://github.com@evil.com/En1gM-a/WirelessTaskBar/releases/download/v2.0.1/WirelessTaskBar.exe",
            true,
        );
    if !url_ok {
        return false;
    }

    sha256_bytes(b"abc").as_deref()
        == Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        && sha256_bytes(b"").as_deref()
            == Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
}

fn self_test() -> bool {
    self_test_shark()
        && self_test_bluetooth()
        && self_test_aula()
        && self_test_logitech()
        && self_test_razer()
        && self_test_hid_and_layout()
        && self_test_updater()
}

#[cfg(test)]
mod tests {
    use super::{relaunch_with, self_test};
    use std::path::Path;
    use std::time::Duration;

    #[test]
    fn selftest_passes_all_cases() {
        assert!(self_test());
    }

    #[test]
    fn relaunch_succeeds_on_retry_without_rollback() {
        let exe = Path::new(r"C:\test\WirelessTaskBar.exe");
        let mut spawn_args = Vec::new();
        let mut sleeps = Vec::new();
        let mut rollbacks = 0usize;

        let ok = relaunch_with(
            exe,
            |path, args| {
                assert_eq!(path, exe);
                spawn_args.push(args.to_string());
                // Fail attempts 0 and 1; succeed on retry #2 (attempt 2).
                spawn_args.len() == 3
            },
            |_| {
                rollbacks += 1;
                Ok(())
            },
            |d| sleeps.push(d),
        );

        assert!(ok);
        assert_eq!(spawn_args, vec!["--updated", "--updated", "--updated"]);
        assert_eq!(
            sleeps,
            vec![Duration::from_millis(100), Duration::from_millis(100)]
        );
        assert_eq!(rollbacks, 0);
    }

    #[test]
    fn relaunch_rolls_back_and_spawns_old_exe_after_five_failures() {
        let exe = Path::new(r"C:\test\WirelessTaskBar.exe");
        let mut spawn_args = Vec::new();
        let mut sleeps = Vec::new();
        let mut rollbacks = 0usize;

        let ok = relaunch_with(
            exe,
            |path, args| {
                assert_eq!(path, exe);
                spawn_args.push(args.to_string());
                args.is_empty()
            },
            |path| {
                assert_eq!(path, exe);
                rollbacks += 1;
                Ok(())
            },
            |d| sleeps.push(d),
        );

        assert!(ok);
        assert_eq!(
            spawn_args,
            vec![
                "--updated",
                "--updated",
                "--updated",
                "--updated",
                "--updated",
                ""
            ]
        );
        assert_eq!(sleeps, vec![Duration::from_millis(100); 4]);
        assert_eq!(rollbacks, 1);

        // If rollback fails, do not attempt spawning the un-rolled-back exe without --updated.
        let mut failed_spawn_args = Vec::new();
        let ok_when_rollback_fails = relaunch_with(
            exe,
            |_, args| {
                failed_spawn_args.push(args.to_string());
                false
            },
            |_| Err(std::io::Error::other("missing .old")),
            |_| {},
        );
        assert!(!ok_when_rollback_fails);
        assert_eq!(failed_spawn_args, vec!["--updated"; 5]);
    }
}
