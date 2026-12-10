// Attack Shark receiver (USB 1D57:FA60) pushes "03 xx 40 <state> <level>" on interface 2 every ~2 s.
// Format from gitlab.com/gabriel17166/Attack-Shark-Battery-KDE (MIT); byte 1 differs per mouse, so it is not checked.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{GENERIC_READ, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};

use crate::state::{DeviceKind, ReadingStore};
use crate::win32::{self, Handle, ReadStatus};

const SHARK_FRESH: Duration = Duration::from_secs(60);
const SHARK_RETRY_MS: u32 = 5000;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionExit {
    Stopped,
    Retry,
}

struct RestartOnDrop<'a>(&'a AtomicBool);

impl Drop for RestartOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn live_shark_paths() -> Vec<String> {
    win32::hid_paths()
        .into_iter()
        .filter(|p| is_shark_path(p))
        .collect()
}

fn run_hid_session(
    path: &str,
    io_event: HANDLE,
    stop_ev: Option<HANDLE>,
    store: &ReadingStore,
    notify: &dyn Fn(),
    needs_restart: &AtomicBool,
) -> SessionExit {
    let Some(h) = win32::open_hid(path, GENERIC_READ, true) else {
        return SessionExit::Retry;
    };
    let Some(caps) = win32::hid_caps(h.0) else {
        return SessionExit::Retry;
    };
    let len = caps.InputReportByteLength as usize;
    if len < 5 {
        return SessionExit::Retry;
    }

    needs_restart.store(false, Ordering::Release);
    let mut buf = vec![0u8; len];
    loop {
        match win32::read_file_overlapped(h.0, &mut buf, io_event, stop_ev, INFINITE) {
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
            ReadStatus::Stopped => return SessionExit::Stopped,
            ReadStatus::Timeout | ReadStatus::Error => {
                needs_restart.store(true, Ordering::Release);
                return SessionExit::Retry;
            }
        }
    }
}

fn run_shark_loop<R, S>(
    paths: Vec<String>,
    stop: &Handle,
    store: &ReadingStore,
    notify: &dyn Fn(),
    needs_restart: &AtomicBool,
    retry_ms: u32,
    mut refresh_paths: R,
    mut session: S,
) where
    R: FnMut() -> Vec<String>,
    S: FnMut(&str, &AtomicBool) -> SessionExit,
{
    let _drop_guard = RestartOnDrop(needs_restart);
    let stop_ev = Some(stop.0);
    let mut active_paths: Vec<String> = paths.into_iter().filter(|p| is_shark_path(p)).collect();
    if active_paths.is_empty() {
        if !super::is_stopped(stop_ev) && store.forget("shark") {
            notify();
        }
        return;
    }

    loop {
        for path in &active_paths {
            if super::is_stopped(stop_ev) {
                return;
            }
            if session(path, needs_restart) == SessionExit::Stopped {
                return;
            }
        }

        needs_restart.store(true, Ordering::Release);
        if super::is_stopped(stop_ev) {
            return;
        }
        if store.forget("shark") {
            notify();
        }
        if unsafe { WaitForSingleObject(stop.0, retry_ms) } == WAIT_OBJECT_0 {
            return;
        }
        active_paths = refresh_paths()
            .into_iter()
            .filter(|p| is_shark_path(p))
            .collect();
        if active_paths.is_empty() {
            return;
        }
    }
}

pub(crate) fn spawn_shark_reader_monitored(
    paths: Vec<String>,
    stop: Arc<Handle>,
    store: Arc<ReadingStore>,
    notify: Arc<dyn Fn() + Send + Sync>,
    needs_restart: Arc<AtomicBool>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let Some(io_event) = win32::create_event(true) else {
            needs_restart.store(true, Ordering::Release);
            return;
        };
        let stop_ev = Some(stop.0);
        run_shark_loop(
            paths,
            &stop,
            &store,
            &*notify,
            &needs_restart,
            SHARK_RETRY_MS,
            live_shark_paths,
            |path, restart_flag| {
                run_hid_session(path, io_event.0, stop_ev, &store, &*notify, restart_flag)
            },
        );
    })
}

#[allow(dead_code)] // Public entrypoint per interface spec; DeviceCoordinator calls spawn_shark_reader_monitored.
pub fn spawn_shark_reader(
    paths: Vec<String>,
    stop: Arc<Handle>,
    store: Arc<ReadingStore>,
    notify: Arc<dyn Fn() + Send + Sync>,
) -> JoinHandle<()> {
    spawn_shark_reader_monitored(
        paths,
        stop,
        store,
        notify,
        Arc::new(AtomicBool::new(false)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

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

    #[test]
    fn shark_loop_recovers_after_transient_error_while_receiver_present() {
        let store = ReadingStore::new();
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
        let stop = win32::create_event(true).unwrap();
        let needs_restart = AtomicBool::new(false);
        let notifications = AtomicUsize::new(0);
        let attempts = AtomicUsize::new(0);
        let path = r"\\?\hid#vid_1d57&pid_fa60&mi_02#8&1#{x}".to_string();

        run_shark_loop(
            vec![path.clone()],
            &stop,
            &store,
            &|| {
                notifications.fetch_add(1, Ordering::Relaxed);
            },
            &needs_restart,
            10,
            || vec![path.clone()],
            |_, restart_flag| {
                let n = attempts.fetch_add(1, Ordering::Relaxed);
                if n == 0 {
                    // Simulate transient ReadStatus::Error before receiver resets
                    restart_flag.store(true, Ordering::Release);
                    SessionExit::Retry
                } else {
                    restart_flag.store(false, Ordering::Release);
                    assert!(!restart_flag.load(Ordering::Acquire));
                    store.report(
                        "shark",
                        "Attack Shark mouse (2.4G)".into(),
                        DeviceKind::Mouse,
                        85,
                        true,
                        SHARK_FRESH,
                        Instant::now(),
                    );
                    SessionExit::Stopped
                }
            },
        );

        assert_eq!(attempts.load(Ordering::Relaxed), 2);
        assert_eq!(notifications.load(Ordering::Relaxed), 1);
        assert!(needs_restart.load(Ordering::Acquire));
        let (items, _) = store.snapshot(Instant::now());
        assert_eq!(items[0].0, "shark");
        assert_eq!(items[0].1.percent, 85);
    }

    #[test]
    fn shark_loop_exits_when_receiver_vanishes_after_error() {
        let store = ReadingStore::new();
        let stop = win32::create_event(true).unwrap();
        let needs_restart = AtomicBool::new(false);
        let path = r"\\?\hid#vid_1d57&pid_fa60&mi_02#8&1#{x}".to_string();

        run_shark_loop(
            vec![path],
            &stop,
            &store,
            &|| {},
            &needs_restart,
            10,
            Vec::new,
            |_, restart_flag| {
                restart_flag.store(true, Ordering::Release);
                SessionExit::Retry
            },
        );

        assert!(needs_restart.load(Ordering::Acquire));
    }

    #[test]
    fn shark_loop_stop_event_cancels_retry_wait_immediately() {
        let store = ReadingStore::new();
        let stop = Arc::new(win32::create_event(true).unwrap());
        let needs_restart = AtomicBool::new(false);
        let path = r"\\?\hid#vid_1d57&pid_fa60&mi_02#8&1#{x}".to_string();

        let stop_clone = Arc::clone(&stop);
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            win32::set_event(stop_clone.0);
        });

        let start = Instant::now();
        run_shark_loop(
            vec![path.clone()],
            &stop,
            &store,
            &|| {},
            &needs_restart,
            5000,
            || vec![path.clone()],
            |_, restart_flag| {
                restart_flag.store(true, Ordering::Release);
                SessionExit::Retry
            },
        );
        stopper.join().unwrap();

        assert!(start.elapsed() < Duration::from_secs(1));
    }
}
