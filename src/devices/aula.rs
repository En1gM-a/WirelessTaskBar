// Aula keyboards on the 2.4 GHz receiver USB 3554:FA09 (MCHOSE boards share it).
// Request: "13 4A <0|1> 00.. <sum>" on FF02/FF04:0002; reply: byte 5 = %, byte 6 high nibble 1 = charging.
// Up to 3 attempts, 1.3 s apart, so a dozing keyboard can wake and respond.

use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE};

use crate::state::{DeviceKind, ReadingStore};
use crate::win32::{self, ReadStatus};

const AULA_FRESH: Duration = Duration::from_secs(30 * 60);
const AULA_TIMEOUT_MS: u64 = 1300;

pub(crate) fn is_aula_path(path: &str) -> bool {
    super::contains_ignore_ascii_case(path, "vid_3554&pid_fa09")
}

pub fn aula_sum(f: &[u8]) -> u8 {
    if f.len() < 19 {
        return 0;
    }
    f[..19].iter().fold(0u8, |acc, &b| acc.wrapping_add(b))
}

// Match command, non-zero payload, checksum (or MCHOSE zero-checksum reply), and 1..=100%.
pub fn is_aula_reply(f: &[u8]) -> bool {
    f.len() >= 20
        && f[0] == 0x13
        && (f[1] & 0x7F) == 0x4A
        && f[4..19].iter().any(|&b| b != 0)
        && (f[19] == aula_sum(f) || (f[19] == 0 && f[2] == 1 && f[3] == 0))
        && (1..=100).contains(&f[5])
}

pub fn poll_aula(paths: &[String], stop: HANDLE, store: &ReadingStore, notify: &dyn Fn()) {
    let stop_ev = super::stop_opt(stop);
    let mut found_collection = false;

    for path in paths {
        if !is_aula_path(path) {
            continue;
        }
        if super::is_stopped(stop_ev) {
            return;
        }
        let Some(reader) = win32::open_hid(path, GENERIC_READ | GENERIC_WRITE, true) else {
            continue;
        };
        let Some(caps) = win32::hid_caps(reader.0) else {
            continue;
        };
        if !matches!(caps.UsagePage, 0xFF02 | 0xFF04)
            || caps.Usage != 2
            || caps.InputReportByteLength < 20
            || caps.OutputReportByteLength < 20
        {
            continue;
        }
        let Some(writer) = win32::open_hid(path, GENERIC_READ | GENERIC_WRITE, true) else {
            continue;
        };
        let (Some(read_ev), Some(write_ev)) = (win32::create_event(true), win32::create_event(true))
        else {
            continue;
        };

        found_collection = true;
        let mut buf = vec![0u8; caps.InputReportByteLength as usize];
        'tries: for sent in 0..3u8 {
            if super::is_stopped(stop_ev) {
                return;
            }
            let mut req = vec![0u8; caps.OutputReportByteLength as usize];
            req[0] = 0x13;
            req[1] = 0x4A;
            req[2] = sent & 1;
            req[19] = aula_sum(&req);
            if !win32::write_file_overlapped(writer.0, &req, write_ev.0, 1000) {
                break;
            }

            let deadline = Instant::now() + Duration::from_millis(AULA_TIMEOUT_MS);
            loop {
                let rem_ms = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .min(u32::MAX as u128) as u32;
                if rem_ms == 0 {
                    break;
                }
                match win32::read_file_overlapped(reader.0, &mut buf, read_ev.0, stop_ev, rem_ms) {
                    ReadStatus::Bytes(n) => {
                        let frame = &buf[..n];
                        if is_aula_reply(frame) {
                            let percent = frame[5];
                            let charging = (frame[6] >> 4) == 1;
                            if store.report(
                                "aula",
                                "Aula keyboard (2.4G)".into(),
                                DeviceKind::Keyboard,
                                percent,
                                charging,
                                AULA_FRESH,
                                Instant::now(),
                            ) {
                                notify();
                            }
                            return;
                        }
                    }
                    ReadStatus::Timeout => break,
                    ReadStatus::Stopped => return,
                    ReadStatus::Error => break 'tries,
                }
            }
        }
    }

    if !found_collection && !super::is_stopped(stop_ev) && store.forget("aula") {
        notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn hex_bytes(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn is_aula_reply_matches_csharp_selftest_and_mchose() {
        let real_reply = hex_bytes(&format!("134A0100026401{}C5", "0".repeat(24)));
        assert!(is_aula_reply(&real_reply));

        let echoed_req = hex_bytes(&format!("134A00{}5D", "0".repeat(32)));
        assert!(!is_aula_reply(&echoed_req));

        let bad_sum = hex_bytes(&format!("134A0100026401{}C6", "0".repeat(24)));
        assert!(!is_aula_reply(&bad_sum));

        let mchose_reply = hex_bytes(&format!("134A0100026401{}00", "0".repeat(24)));
        assert!(is_aula_reply(&mchose_reply));

        assert_eq!(aula_sum(&echoed_req), 0x5D);
        assert_eq!(aula_sum(&real_reply), 0xC5);
    }

    #[test]
    fn poll_aula_forgets_reading_when_no_receiver_present() {
        let store = ReadingStore::new();
        let now = Instant::now();
        store.report(
            "aula",
            "Aula keyboard (2.4G)".into(),
            DeviceKind::Keyboard,
            90,
            false,
            AULA_FRESH,
            now,
        );
        let notified = AtomicBool::new(false);
        poll_aula(&[], ptr::null_mut(), &store, &|| {
            notified.store(true, Ordering::Relaxed);
        });
        assert!(notified.load(Ordering::Relaxed));
        assert_eq!(store.snapshot(now).0[0].0, "none");
    }
}
