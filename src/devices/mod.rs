pub mod aula;
pub mod bluetooth;
pub mod generic_hid;
pub mod logitech;
pub mod razer;
pub mod shark;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    INFINITE, WaitForMultipleObjects, WaitForSingleObject,
};

use crate::state::ReadingStore;
use crate::win32::{self, Handle};

const BT_POLL_INTERVAL: Duration = Duration::from_secs(30);
const USB_POLL_INTERVAL: Duration = Duration::from_secs(60);

pub(crate) fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    n.is_empty() || h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

pub(crate) fn stop_opt(stop: HANDLE) -> Option<HANDLE> {
    (!stop.is_null() && stop != INVALID_HANDLE_VALUE).then_some(stop)
}

pub(crate) fn is_stopped(stop: Option<HANDLE>) -> bool {
    stop.is_some_and(|h| unsafe { WaitForSingleObject(h, 0) } == WAIT_OBJECT_0)
}

pub(crate) fn forget_prefix_not_in<F>(
    store: &ReadingStore,
    prefix: &str,
    keep: F,
    notify: &dyn Fn(),
) where
    F: Fn(&str) -> bool,
{
    let (items, _) = store.snapshot(Instant::now());
    let mut changed = false;
    for (key, _) in items {
        if key.starts_with(prefix) && !keep(&key) && store.forget(&key) {
            changed = true;
        }
    }
    if changed {
        notify();
    }
}

struct SharkWorker {
    paths: Vec<String>,
    stop: Arc<Handle>,
    needs_restart: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

impl SharkWorker {
    fn shutdown(self) {
        win32::set_event(self.stop.0);
        let _ = self.handle.join();
    }
}

struct CoordinatorState {
    shark_worker: Option<SharkWorker>,
    generic_cache: generic_hid::GenericHidCache,
    aula_paths: Vec<String>,
    logi_paths: Vec<String>,
    razer_paths: Vec<String>,
    bt_present: bool,
    bt_topology_retry: bool,
    next_bt_poll: Option<Instant>,
    next_usb_poll: Option<Instant>,
}

impl CoordinatorState {
    fn new() -> Self {
        Self {
            shark_worker: None,
            generic_cache: generic_hid::GenericHidCache::new(),
            aula_paths: Vec::new(),
            logi_paths: Vec::new(),
            razer_paths: Vec::new(),
            bt_present: false,
            bt_topology_retry: false,
            next_bt_poll: None,
            next_usb_poll: None,
        }
    }

    fn has_usb_polled(&self) -> bool {
        !self.aula_paths.is_empty()
            || !self.logi_paths.is_empty()
            || !self.razer_paths.is_empty()
            || !self.generic_cache.matching_paths().is_empty()
    }

    fn reconcile_topology(
        &mut self,
        force_restart: bool,
        store: &Arc<ReadingStore>,
        notify: &Arc<dyn Fn() + Send + Sync>,
    ) {
        let all_paths = win32::hid_paths();

        let mut new_shark: Vec<String> = all_paths
            .iter()
            .filter(|p| shark::is_shark_path(p))
            .cloned()
            .collect();
        new_shark.sort();
        let mut new_aula: Vec<String> = all_paths
            .iter()
            .filter(|p| aula::is_aula_path(p))
            .cloned()
            .collect();
        new_aula.sort();
        let mut new_logi: Vec<String> = all_paths
            .iter()
            .filter(|p| generic_hid::usb_vid(p).as_deref() == Some("046d"))
            .cloned()
            .collect();
        new_logi.sort();
        let mut new_razer: Vec<String> = all_paths
            .iter()
            .filter(|p| generic_hid::usb_vid(p).as_deref() == Some("1532"))
            .cloned()
            .collect();
        new_razer.sort();

        self.reconcile_shark(new_shark, force_restart, store, notify);

        let prev_generic = self.generic_cache.matching_paths().to_vec();
        self.generic_cache.reconcile(&all_paths, store, &**notify);
        let generic_arrived = !self.generic_cache.matching_paths().is_empty()
            && self.generic_cache.matching_paths() != prev_generic.as_slice();

        if new_aula.is_empty() && store.forget("aula") {
            notify();
        }
        logitech::forget_gone(&new_logi, store, &**notify);
        razer::forget_gone(&new_razer, store, &**notify);

        let vendor_arrived = (!new_aula.is_empty() && new_aula != self.aula_paths)
            || (!new_logi.is_empty() && new_logi != self.logi_paths)
            || (!new_razer.is_empty() && new_razer != self.razer_paths);

        self.aula_paths = new_aula;
        self.logi_paths = new_logi;
        self.razer_paths = new_razer;

        let now = Instant::now();
        if !self.has_usb_polled() {
            self.next_usb_poll = None;
        } else if force_restart || vendor_arrived || generic_arrived || self.next_usb_poll.is_none()
        {
            self.next_usb_poll = Some(now);
        }

        let new_bt = bluetooth::has_bluetooth_devices();
        self.reconcile_bt(new_bt, now, store, &**notify);
    }

    fn reconcile_bt(
        &mut self,
        bt_present: Option<bool>,
        now: Instant,
        store: &ReadingStore,
        notify: &dyn Fn(),
    ) {
        match bt_present {
            Some(true) => {
                self.bt_present = true;
                self.bt_topology_retry = false;
                self.next_bt_poll = Some(now);
            }
            Some(false) => {
                bluetooth::forget_all(store, notify);
                self.bt_present = false;
                self.bt_topology_retry = false;
                self.next_bt_poll = None;
            }
            None => {
                // Transient PnP race: keep prior bt_present and "win:" readings,
                // and ensure a retry poll stays scheduled.
                self.bt_topology_retry = true;
                if self.next_bt_poll.is_none() {
                    self.next_bt_poll = Some(now + BT_POLL_INTERVAL);
                }
            }
        }
    }

    fn run_bt_tick_with<H, P>(
        &mut self,
        now: Instant,
        store: &ReadingStore,
        notify: &dyn Fn(),
        has_bt: H,
        poll_bt: P,
    ) where
        H: FnOnce() -> Option<bool>,
        P: FnOnce(&ReadingStore, &dyn Fn()) -> bool,
    {
        if !self.next_bt_poll.is_some_and(|due| now >= due) {
            return;
        }
        if self.bt_topology_retry {
            self.reconcile_bt(has_bt(), now, store, notify);
            if self.bt_topology_retry {
                self.next_bt_poll = Some(Instant::now() + BT_POLL_INTERVAL);
                return;
            }
        }
        if self.next_bt_poll.is_some_and(|due| now >= due) {
            poll_bt(store, notify);
            self.next_bt_poll = self.bt_present.then(|| Instant::now() + BT_POLL_INTERVAL);
        }
    }

    fn reconcile_shark(
        &mut self,
        new_shark: Vec<String>,
        force_restart: bool,
        store: &Arc<ReadingStore>,
        notify: &Arc<dyn Fn() + Send + Sync>,
    ) {
        if let Some(worker) = self.shark_worker.take() {
            let dead_or_errored =
                worker.handle.is_finished() || worker.needs_restart.load(Ordering::Acquire);
            if !force_restart
                && !dead_or_errored
                && worker.paths == new_shark
                && !new_shark.is_empty()
            {
                self.shark_worker = Some(worker);
                return;
            }
            worker.shutdown();
        }

        if new_shark.is_empty() {
            if store.forget("shark") {
                notify();
            }
            return;
        }

        if let Some(shark_stop) = win32::create_event(true) {
            let shark_stop = Arc::new(shark_stop);
            let needs_restart = Arc::new(AtomicBool::new(false));
            let handle = shark::spawn_shark_reader_monitored(
                new_shark.clone(),
                Arc::clone(&shark_stop),
                Arc::clone(store),
                Arc::clone(notify),
                Arc::clone(&needs_restart),
            );
            self.shark_worker = Some(SharkWorker {
                paths: new_shark,
                stop: shark_stop,
                needs_restart,
                handle,
            });
        }
    }

    fn next_wait_ms(&self, now: Instant) -> u32 {
        let next_due = match (self.next_bt_poll, self.next_usb_poll) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        match next_due {
            None => INFINITE,
            Some(due) if due <= now => 0,
            Some(due) => {
                let ms = due.duration_since(now).as_millis().max(1);
                ms.min((INFINITE - 1) as u128) as u32
            }
        }
    }
}

pub struct DeviceCoordinator {
    topology_dirty: Arc<AtomicBool>,
    poll_now: Arc<AtomicBool>,
    wake_event: Arc<Handle>,
    stop_event: Arc<Handle>,
    poller: Option<JoinHandle<()>>,
}

impl DeviceCoordinator {
    pub fn start(store: Arc<ReadingStore>, notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        let topology_dirty = Arc::new(AtomicBool::new(true));
        let poll_now = Arc::new(AtomicBool::new(false));
        let wake_event = Arc::new(win32::create_event(false).expect("wake_event"));
        let stop_event = Arc::new(win32::create_event(true).expect("stop_event"));

        let dirty_flag = Arc::clone(&topology_dirty);
        let poll_flag = Arc::clone(&poll_now);
        let wake_clone = Arc::clone(&wake_event);
        let stop_clone = Arc::clone(&stop_event);

        let poller = std::thread::spawn(move || {
            let mut state = CoordinatorState::new();
            let handles = [wake_clone.0, stop_clone.0];
            let stop_h = stop_clone.0;

            loop {
                if is_stopped(Some(stop_h)) {
                    break;
                }
                let dirty = dirty_flag.swap(false, Ordering::AcqRel);
                let force_poll = poll_flag.swap(false, Ordering::AcqRel);
                if dirty || force_poll {
                    state.reconcile_topology(force_poll, &store, &notify);
                }
                if is_stopped(Some(stop_h)) {
                    break;
                }

                let now = Instant::now();
                state.run_bt_tick_with(
                    now,
                    &store,
                    &*notify,
                    bluetooth::has_bluetooth_devices,
                    bluetooth::poll_windows_battery,
                );
                if is_stopped(Some(stop_h)) {
                    break;
                }

                if state.next_usb_poll.is_some_and(|due| now >= due) {
                    if !state.aula_paths.is_empty() {
                        aula::poll_aula(&state.aula_paths, stop_h, &store, &*notify);
                    }
                    if is_stopped(Some(stop_h)) {
                        break;
                    }
                    if !state.logi_paths.is_empty() {
                        logitech::poll_logi(&state.logi_paths, stop_h, &store, &*notify);
                    }
                    if is_stopped(Some(stop_h)) {
                        break;
                    }
                    if !state.razer_paths.is_empty() {
                        razer::poll_razer(&state.razer_paths, &store, &*notify);
                    }
                    if is_stopped(Some(stop_h)) {
                        break;
                    }
                    if !state.generic_cache.matching_paths().is_empty() {
                        state.generic_cache.poll(&store, &*notify);
                    }
                    state.next_usb_poll = state
                        .has_usb_polled()
                        .then(|| Instant::now() + USB_POLL_INTERVAL);
                }

                if is_stopped(Some(stop_h)) {
                    break;
                }
                let timeout_ms = state.next_wait_ms(Instant::now());
                let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout_ms) };
                if wait == WAIT_OBJECT_0 || wait == WAIT_TIMEOUT {
                    continue;
                }
                break;
            }

            if let Some(worker) = state.shark_worker.take() {
                worker.shutdown();
            }
        });

        Self {
            topology_dirty,
            poll_now,
            wake_event,
            stop_event,
            poller: Some(poller),
        }
    }

    pub fn on_device_change(&self) {
        self.topology_dirty.store(true, Ordering::Release);
        win32::set_event(self.wake_event.0);
    }

    pub fn on_power_resume(&self) {
        self.poll_now.store(true, Ordering::Release);
        self.topology_dirty.store(true, Ordering::Release);
        win32::set_event(self.wake_event.0);
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        win32::set_event(self.stop_event.0);
        if let Some(h) = self.poller.take() {
            let _ = h.join();
        }
    }
}

impl Drop for DeviceCoordinator {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ReadingStore;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn coordinator_lifecycle_starts_notifies_and_stops_cleanly() {
        let store = Arc::new(ReadingStore::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = Arc::clone(&calls);
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            calls_clone.fetch_add(1, Ordering::Relaxed);
        });

        let coord = DeviceCoordinator::start(store, notify);
        coord.on_device_change();
        coord.on_power_resume();
        coord.stop();
    }

    #[test]
    fn coordinator_state_next_wait_ms_returns_infinite_when_idle() {
        let mut st = CoordinatorState::new();
        let now = Instant::now();
        assert_eq!(st.next_wait_ms(now), INFINITE);

        st.next_bt_poll = Some(now + Duration::from_secs(30));
        st.next_usb_poll = Some(now + Duration::from_secs(60));
        let ms = st.next_wait_ms(now);
        assert!(ms > 29_000 && ms <= 30_000);

        st.next_usb_poll = Some(now + Duration::from_micros(250));
        assert_eq!(st.next_wait_ms(now), 1);

        st.next_usb_poll = Some(now);
        assert_eq!(st.next_wait_ms(now), 0);

        st.next_usb_poll = Some(now - Duration::from_secs(1));
        assert_eq!(st.next_wait_ms(now), 0);
    }

    #[test]
    fn reconcile_bt_none_preserves_state_and_schedules_retry() {
        let store = ReadingStore::new();
        let notify_calls = AtomicUsize::new(0);
        let notify = || {
            notify_calls.fetch_add(1, Ordering::Relaxed);
        };
        let now = Instant::now();
        store.report(
            "win:c1",
            "WH-1000XM4".into(),
            crate::state::DeviceKind::Headset,
            85,
            false,
            Duration::from_secs(120),
            now,
        );

        let mut st = CoordinatorState::new();
        st.bt_present = true;
        st.next_bt_poll = Some(now + BT_POLL_INTERVAL);

        // Transient PnP failure (None) keeps bt_present=true, keeps existing "win:" readings,
        // does not fire notify(), and leaves next_bt_poll scheduled.
        st.reconcile_bt(None, now, &store, &notify);
        assert!(st.bt_present);
        assert!(st.bt_topology_retry);
        assert!(st.next_bt_poll.is_some());
        assert_eq!(notify_calls.load(Ordering::Relaxed), 0);
        let (items, _) = store.snapshot(now);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].0, "win:c1");

        // Even when bt_present started false and next_bt_poll was None, None schedules a retry.
        let mut cold = CoordinatorState::new();
        cold.reconcile_bt(None, now, &store, &notify);
        assert!(!cold.bt_present);
        assert!(cold.bt_topology_retry);
        assert_eq!(cold.next_bt_poll, Some(now + BT_POLL_INTERVAL));

        // When the retry tick runs and BT is still transiently unavailable, it keeps waiting without wiping readings.
        let due = cold.next_bt_poll.unwrap();
        let mut polled = false;
        cold.run_bt_tick_with(
            due,
            &store,
            &notify,
            || None,
            |_, _| {
                polled = true;
                true
            },
        );
        assert!(!polled);
        assert!(cold.bt_topology_retry);
        assert!(cold.next_bt_poll.is_some());
        assert_eq!(store.snapshot(now).0.len(), 1);

        // When the next retry succeeds with Some(true), it clears bt_topology_retry and polls immediately.
        let due2 = cold.next_bt_poll.unwrap();
        cold.run_bt_tick_with(
            due2,
            &store,
            &notify,
            || Some(true),
            |_, _| {
                polled = true;
                true
            },
        );
        assert!(polled);
        assert!(cold.bt_present);
        assert!(!cold.bt_topology_retry);
        assert!(cold.next_bt_poll.is_some());

        // Explicit Some(false) clears bt_present, stops polling, and forgets "win:" readings.
        cold.reconcile_bt(Some(false), now, &store, &notify);
        assert!(!cold.bt_present);
        assert!(!cold.bt_topology_retry);
        assert!(cold.next_bt_poll.is_none());
        assert_eq!(notify_calls.load(Ordering::Relaxed), 1);
        assert_eq!(store.snapshot(now).0[0].0, "none");
    }

    #[test]
    fn reconcile_shark_replaces_dying_or_forced_worker_even_when_paths_match() {
        let store = Arc::new(ReadingStore::new());
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let path = r"\\?\hid#vid_1d57&pid_fa60&mi_02#test#{x}".to_string();

        let make_waiting_worker = |needs_restart_val: bool| -> SharkWorker {
            let stop = Arc::new(win32::create_event(true).unwrap());
            let stop_clone = Arc::clone(&stop);
            let needs_restart = Arc::new(AtomicBool::new(needs_restart_val));
            let handle = std::thread::spawn(move || {
                unsafe { WaitForSingleObject(stop_clone.0, INFINITE) };
            });
            SharkWorker {
                paths: vec![path.clone()],
                stop,
                needs_restart,
                handle,
            }
        };

        let mut st = CoordinatorState::new();

        // Healthy worker with matching paths and force_restart=false is retained
        st.shark_worker = Some(make_waiting_worker(false));
        let orig_stop = Arc::clone(&st.shark_worker.as_ref().unwrap().stop);
        st.reconcile_shark(vec![path.clone()], false, &store, &notify);
        assert!(Arc::ptr_eq(&orig_stop, &st.shark_worker.as_ref().unwrap().stop));

        // Healthy worker with force_restart=true (power resume) is replaced cleanly
        st.reconcile_shark(vec![path.clone()], true, &store, &notify);
        let restarted_stop = Arc::clone(&st.shark_worker.as_ref().unwrap().stop);
        assert!(!Arc::ptr_eq(&orig_stop, &restarted_stop));
        st.shark_worker.take().unwrap().shutdown();

        // Worker marked needs_restart=true (failed ReadFile before thread exit) is NOT retained
        let dying = make_waiting_worker(true);
        let dying_stop = Arc::clone(&dying.stop);
        st.shark_worker = Some(dying);
        st.reconcile_shark(vec![path.clone()], false, &store, &notify);
        let fresh_stop = Arc::clone(&st.shark_worker.as_ref().unwrap().stop);
        assert!(!Arc::ptr_eq(&dying_stop, &fresh_stop));
        st.shark_worker.take().unwrap().shutdown();
    }
}
