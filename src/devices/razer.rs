// Razer devices (USB VID 1532): 91-byte OpenRazer feature report protocol.
// shortcut: untested on real Razer hardware.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::HumanInterfaceDevice::{HidD_GetFeature, HidD_SetFeature};
use windows_sys::Win32::Foundation::HANDLE;

use crate::devices::generic_hid::{usb_ids, usb_vid};
use crate::state::{DeviceKind, ReadingStore};
use crate::win32;

const RAZER_TRANSACTIONS: [u8; 5] = [0x1F, 0x3F, 0xFF, 0x08, 0x9F];
const RAZER_FRESH: Duration = Duration::from_secs(180);

pub fn razer_xor(b: &[u8]) -> u8 {
    b.get(3..89)
        .map_or(0, |slice| slice.iter().fold(0u8, |x, &v| x ^ v))
}

pub fn razer_req(tid: u8, id: u8) -> [u8; 91] {
    let mut b = [0u8; 91];
    b[2] = tid;
    b[6] = 2;
    b[7] = 7;
    b[8] = id;
    b[89] = razer_xor(&b);
    b
}

pub fn razer_percent(raw: u8) -> u8 {
    ((u16::from(raw) * 100 + 127) / 255) as u8
}

pub fn razer_kind(name: &str) -> DeviceKind {
    let lower = name.to_ascii_lowercase();
    if [
        "blackwidow",
        "huntsman",
        "ornata",
        "cynosa",
        "deathstalker",
        "keyboard",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        DeviceKind::Keyboard
    } else if ["kraken", "barracuda", "blackshark", "nari"]
        .iter()
        .any(|kw| lower.contains(kw))
    {
        DeviceKind::Headset
    } else {
        DeviceKind::Mouse
    }
}

fn razer_ask(h: HANDLE, tid: u8, id: u8) -> Option<[u8; 91]> {
    let req = razer_req(tid, id);
    for _ in 0..3 {
        if unsafe { HidD_SetFeature(h, req.as_ptr().cast(), 91) } == 0 {
            return None;
        }
        std::thread::sleep(Duration::from_millis(40));
        let mut r = [0u8; 91];
        if unsafe { HidD_GetFeature(h, r.as_mut_ptr().cast(), 91) } == 0 {
            return None;
        }
        if r[1] != 1 {
            return (r[1] == 2 && r[2] == tid && r[7] == 7 && r[8] == id).then_some(r);
        }
    }
    None
}

pub(crate) fn forget_gone(live_paths: &[String], store: &ReadingStore, notify: &dyn Fn()) {
    let live_ids: HashSet<String> = live_paths
        .iter()
        .filter(|p| usb_vid(p).as_deref() == Some("1532"))
        .filter_map(|p| usb_ids(p))
        .collect();
    super::forget_prefix_not_in(
        store,
        "razer:",
        |k| k.strip_prefix("razer:").is_some_and(|id| live_ids.contains(id)),
        notify,
    );
}

pub fn poll_razer(paths: &[String], store: &ReadingStore, notify: &dyn Fn()) {
    let mut answered = HashSet::new();
    for path in paths {
        if usb_vid(path).as_deref() != Some("1532") {
            continue;
        }
        let Some(device) = usb_ids(path) else {
            continue;
        };
        if answered.contains(&device) {
            continue;
        }
        let Some(h) = win32::open_hid(path, 0, false) else {
            continue;
        };
        let Some(caps) = win32::hid_caps(h.0) else {
            continue;
        };
        if caps.FeatureReportByteLength != 91 {
            continue;
        }
        for tid in RAZER_TRANSACTIONS {
            if let Some(level) = razer_ask(h.0, tid, 0x80) {
                let name = win32::hid_product_string(h.0, "Razer device");
                let kind = razer_kind(&name);
                let pct = razer_percent(level[10]);
                let charging = razer_ask(h.0, tid, 0x84).is_some_and(|c| c[10] == 1);
                let key = format!("razer:{device}");
                if store.report(
                    &key,
                    name,
                    kind,
                    pct,
                    charging,
                    RAZER_FRESH,
                    Instant::now(),
                ) {
                    notify();
                }
                answered.insert(device);
                break;
            }
        }
    }
    forget_gone(paths, store, notify);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::DeviceKind;

    #[test]
    fn razer_helpers_match_csharp_selftest() {
        assert_eq!(razer_req(0x1F, 0x80)[89], 0x85);
        let req = razer_req(0x3F, 0x84);
        assert_eq!(razer_xor(&req), req[89]);
        assert_eq!(razer_percent(255), 100);
        assert_eq!(razer_percent(128), 50);
        assert_eq!(razer_kind("Razer BlackWidow V3"), DeviceKind::Keyboard);
        assert_eq!(razer_kind("Razer Kraken"), DeviceKind::Headset);
        assert_eq!(razer_kind("Razer DeathAdder"), DeviceKind::Mouse);
    }

    #[test]
    fn poll_razer_forgets_departed_devices() {
        let store = ReadingStore::new();
        let now = Instant::now();
        store.report(
            "razer:vid_1532&pid_00ab",
            "Razer DeathAdder".into(),
            DeviceKind::Mouse,
            85,
            false,
            RAZER_FRESH,
            now,
        );
        let notified = std::sync::atomic::AtomicBool::new(false);
        poll_razer(&[], &store, &|| {
            notified.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        assert!(notified.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(store.snapshot(now).0[0].0, "none");
    }
}
