// Attack Shark receiver (USB 1D57:FA60) pushes "03 xx 40 <state> <level>" on interface 2 every ~2 s.
// Format from gitlab.com/gabriel17166/Attack-Shark-Battery-KDE (MIT); byte 1 differs per mouse, so it is not checked.

use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::GENERIC_READ;
use windows_sys::Win32::System::Threading::INFINITE;

use crate::state::{DeviceKind, ReadingStore};
use crate::win32::{self, Handle, ReadStatus};

const SHARK_FRESH: Duration = Duration::from_secs(60);

pub(crate) fn is_shark_path(path: &str) -> bool {
    super::contains_ignore_ascii_case(path, "vid_1d57&pid_fa60&mi_02")
}

pub fn parse_shark(frame: &[u8]) -> Option<(u8, bool)> {
    if frame.len() >= 5 && frame[0] == 0x03 && frame[2] == 0x40 && frame[4] <= 100 {
        Some((frame[4], frame[3] == 0x03))
    } else {
        None
    }
}

pub fn spawn_shark_reader(
    paths: Vec<String>,
    stop: Arc<Handle>,
    store: Arc<ReadingStore>,
    notify: Arc<dyn Fn() + Send + Sync>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let Some(io_event) = win32::create_event(true) else {
            return;
        };
        let stop_ev = Some(stop.0);
        for path in &paths {
            if !is_shark_path(path) || super::is_stopped(stop_ev) {
                continue;
            }
            let Some(h) = win32::open_hid(path, GENERIC_READ, true) else {
                continue;
            };
            let Some(caps) = win32::hid_caps(h.0) else {
                continue;
            };
            let len = caps.InputReportByteLength as usize;
            if len < 5 {
                continue;
            }
            let mut buf = vec![0u8; len];
            loop {
                match win32::read_file_overlapped(h.0, &mut buf, io_event.0, stop_ev, INFINITE) {
                    ReadStatus::Bytes(n) => {
                        if let Some((percent, charging)) = parse_shark(&buf[..n]) {
                            if store.report(
                                "shark",
                                "Attack Shark mouse (2.4G)".into(),
                                DeviceKind::Mouse,
                                percent,
                                charging,
                                SHARK_FRESH,
                                Instant::now(),
                            ) {
                                notify();
                            }
                        }
                    }
                    ReadStatus::Stopped => return,
                    ReadStatus::Timeout | ReadStatus::Error => break,
                }
            }
        }
        if !super::is_stopped(stop_ev) && store.forget("shark") {
            notify();
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn parse_shark_matches_csharp_selftest() {
        assert_eq!(parse_shark(&[0x03, 0xB1, 0x40, 0x01, 0x4E]), Some((78, false)));
        assert_eq!(parse_shark(&[0x03, 0xE5, 0x40, 0x03, 0x64]), Some((100, true)));
        assert_eq!(parse_shark(&[0x03, 0xE5, 0x01, 0x00, 0x00]), None);
        assert_eq!(parse_shark(&[0x03, 0xB1, 0x40, 0x01, 0x65]), None);
        assert_eq!(parse_shark(&[0x03, 0xB1, 0x40]), None);
    }

    #[test]
    fn spawn_shark_reader_forgets_reading_when_no_matching_paths() {
        let store = Arc::new(ReadingStore::new());
        let now = Instant::now();
        store.report(
            "shark",
            "Attack Shark mouse (2.4G)".into(),
            DeviceKind::Mouse,
            78,
            false,
            SHARK_FRESH,
            now,
        );
        let stop = Arc::new(win32::create_event(true).unwrap());
        let notified = Arc::new(AtomicBool::new(false));
        let notified_clone = Arc::clone(&notified);
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            notified_clone.store(true, Ordering::Relaxed);
        });

        let handle = spawn_shark_reader(Vec::new(), stop, Arc::clone(&store), notify);
        handle.join().unwrap();
        assert!(notified.load(Ordering::Relaxed));
        assert_eq!(store.snapshot(now).0[0].0, "none");
    }
}
