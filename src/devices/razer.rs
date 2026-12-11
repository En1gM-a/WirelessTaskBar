// Razer devices (USB VID 1532): 91-byte OpenRazer feature report protocol.
// shortcut: untested on real Razer hardware.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::HumanInterfaceDevice::{HidD_GetFeature, HidD_SetFeature};
use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::WaitForSingleObject;

use crate::devices::generic_hid::{usb_ids, usb_vid};
use crate::state::{DeviceKind, ReadingStore};
use crate::win32;

const RAZER_TRANSACTIONS: [u8; 5] = [0x1F, 0x3F, 0xFF, 0x08, 0x9F];
const RAZER_FRESH: Duration = Duration::from_secs(180);
const RAZER_REPLY_DELAY_MS: u32 = 40;

struct Stopped;

fn wait_delay_or_stop(stop_ev: Option<HANDLE>, ms: u32) -> Result<(), Stopped> {
    match stop_ev {
        Some(ev) => {
            if unsafe { WaitForSingleObject(ev, ms) } == WAIT_OBJECT_0 {
                Err(Stopped)
            } else {
                Ok(())
            }
        }
        None => {
            std::thread::sleep(Duration::from_millis(u64::from(ms)));
            Ok(())
        }
    }
}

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

fn razer_ask(
    h: HANDLE,
    tid: u8,
    id: u8,
    stop_ev: Option<HANDLE>,
) -> Result<Option<[u8; 91]>, Stopped> {
    let req = razer_req(tid, id);
    for _ in 0..3 {
        if super::is_stopped(stop_ev) {
            return Err(Stopped);
        }
        if unsafe { HidD_SetFeature(h, req.as_ptr().cast(), 91) } == 0 {
            return Ok(None);
        }
        wait_delay_or_stop(stop_ev, RAZER_REPLY_DELAY_MS)?;
        let mut r = [0u8; 91];
        if unsafe { HidD_GetFeature(h, r.as_mut_ptr().cast(), 91) } == 0 {
            return Ok(None);
        }
        if r[1] != 1 {
            return Ok((r[1] == 2 && r[2] == tid && r[7] == 7 && r[8] == id).then_some(r));
        }
    }
    Ok(None)
}

pub(crate) fn forget_gone(live_paths: &[String], store: &ReadingStore, notify: &dyn Fn()) {
    let live_ids: HashSet<String> = live_paths
        .iter()
        .filter(|p| usb_vid(p).as_deref() == Some("1532"))
        .filter_map(|p| usb_ids(p))
        .collect();
    if store.retain_prefix("razer:", |k| {
        k.strip_prefix("razer:")
            .is_some_and(|id| live_ids.contains(id))
    }) {
        notify();
    }
}

pub fn poll_razer(paths: &[String], stop: HANDLE, store: &ReadingStore, notify: &dyn Fn()) {
    let stop_ev = super::stop_opt(stop);
    let mut answered = HashSet::new();
    for path in paths {
        if usb_vid(path).as_deref() != Some("1532") {
            continue;
        }
        if super::is_stopped(stop_ev) {
            return;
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
            match razer_ask(h.0, tid, 0x80, stop_ev) {
                Ok(Some(level)) => {
                    let name = win32::hid_product_string(h.0, "Razer device");
                    let kind = razer_kind(&name);
                    let pct = razer_percent(level[10]);
                    let charging = match razer_ask(h.0, tid, 0x84, stop_ev) {
                        Ok(res) => res.is_some_and(|c| c[10] == 1),
                        Err(Stopped) => return,
                    };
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
                Ok(None) => {}
                Err(Stopped) => return,
            }
        }
    }
    if !super::is_stopped(stop_ev) {
        forget_gone(paths, store, notify);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::DeviceKind;
    use std::ptr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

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
        let notified = AtomicBool::new(false);
        poll_razer(&[], ptr::null_mut(), &store, &|| {
            notified.store(true, Ordering::Relaxed);
        });
        assert!(notified.load(Ordering::Relaxed));
        assert_eq!(store.snapshot(now).0[0].0, "none");
    }

    #[test]
    fn poll_razer_and_wait_interrupt_immediately_on_stop_event() {
        let stop = Arc::new(win32::create_event(true).unwrap());
        let stop_clone = Arc::clone(&stop);
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            win32::set_event(stop_clone.0);
        });
        let start = Instant::now();
        assert!(wait_delay_or_stop(Some(stop.0), 5_000).is_err());
        stopper.join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(1));

        // When already signaled, poll_razer exits early without wiping existing readings.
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
        let notified = AtomicBool::new(false);
        poll_razer(&[], stop.0, &store, &|| {
            notified.store(true, Ordering::Relaxed);
        });
        assert!(!notified.load(Ordering::Relaxed));
        assert_eq!(store.snapshot(now).0[0].0, "razer:vid_1532&pid_00ab");
    }
}
