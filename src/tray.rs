use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::mem::size_of;
use std::ptr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::HumanInterfaceDevice::GUID_DEVINTERFACE_HID;
use windows_sys::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_NOSOUND, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CREATESTRUCTW, CreatePopupMenu, CreateWindowExW, DBT_DEVICEARRIVAL,
    DBT_DEVICEREMOVECOMPLETE, DBT_DEVNODES_CHANGED, DBT_DEVTYP_DEVICEINTERFACE,
    DEV_BROADCAST_DEVICEINTERFACE_W, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetCursorPos, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, HDEVNOTIFY, HICON, HMENU, KillTimer, MF_STRING, MSG,
    PBT_APMRESUMEAUTOMATIC, PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage,
    RegisterClassExW, RegisterDeviceNotificationW, RegisterWindowMessageW, SM_CXSMICON,
    SPI_SETLOGICALDPIOVERRIDE, SPI_SETNONCLIENTMETRICS, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenuEx, TranslateMessage, UnregisterClassW, UnregisterDeviceNotification, WM_APP,
    WM_CONTEXTMENU, WM_DESTROY, WM_DEVICECHANGE, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_NCCREATE,
    WM_NCDESTROY, WM_NULL, WM_POWERBROADCAST, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER,
    WNDCLASSEXW, WS_OVERLAPPED,
};

use crate::devices::DeviceCoordinator;
use crate::icon::render_tray_icon;
use crate::state::{IconDesc, ReadingStore, encode_utf16_z, tray_uid};
use crate::win32;

pub const WM_TRAYICON: u32 = WM_APP + 1;
pub const WM_APP_SYNC: u32 = WM_APP + 2;
pub const WM_APP_BALLOON: u32 = WM_APP + 3;
pub const WM_APP_RELAUNCH: u32 = WM_APP + 4;

const TIMER_STALE: usize = 1;
const TIMER_PIN: usize = 2;
const TIMER_DEVCHANGE: usize = 3;
const TIMER_UPDATE: usize = 4;
const TIMER_INITIAL_BALLOON: usize = 5;
const TIMER_RETRY_ADD: usize = 6;

const DEVCHANGE_DEBOUNCE_MS: u32 = 500;
const UPDATE_STARTUP_DELAY_MS: u32 = 15_000;
const UPDATE_INTERVAL_MS: u32 = 86_400_000;
const INITIAL_BALLOON_GRACE_MS: u32 = 2_500;
const RETRY_ADD_DELAY_MS: u32 = 2_000;
const MAX_RETRY_ADD_ATTEMPTS: u8 = 15;

const IDM_CHECK_UPDATE: usize = 1001;
const IDM_EXIT: usize = 1002;

struct TrayIconEntry {
    uid: u32,
    hicon: HICON,
    desc: IconDesc,
    light: bool,
    size: i32,
}

impl TrayIconEntry {
    fn apply_modify(&mut self, new_hicon: Option<HICON>, desc: IconDesc, light: bool, size: i32) {
        if let Some(hicon) = new_hicon {
            self.hicon = hicon;
            self.desc = desc;
            self.light = light;
            self.size = size;
        } else {
            self.desc.tip = desc.tip;
        }
    }
}

struct MenuGuard(HMENU);

impl Drop for MenuGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                DestroyMenu(self.0);
            }
        }
    }
}

struct FlagGuard<'a>(&'a Cell<bool>);

impl Drop for FlagGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

pub fn post_balloon(hwnd: isize, title: String, body: String) {
    if hwnd == 0 {
        return;
    }
    let raw = Box::into_raw(Box::new((title, body)));
    let ok = unsafe { PostMessageW(hwnd as HWND, WM_APP_BALLOON, 0, raw as LPARAM) };
    if ok == 0 {
        unsafe {
            drop(Box::from_raw(raw));
        }
    }
}

pub fn post_relaunch(hwnd: isize) {
    if hwnd != 0 {
        unsafe {
            PostMessageW(hwnd as HWND, WM_APP_RELAUNCH, 0, 0);
        }
    }
}

fn clamp_stale_delay_ms(delay: Option<Duration>) -> Option<u32> {
    delay.map(|d| d.as_millis().clamp(1_000, i32::MAX as u128) as u32)
}

fn next_retry_add_delay_ms(attempts: u8) -> Option<u32> {
    (attempts < MAX_RETRY_ADD_ATTEMPTS).then_some(RETRY_ADD_DELAY_MS)
}

fn is_icon_size_setting_change(wparam: WPARAM) -> bool {
    wparam == SPI_SETNONCLIENTMETRICS as WPARAM || wparam == SPI_SETLOGICALDPIOVERRIDE as WPARAM
}

fn next_pin_delay_ms(stage: u8, pinned: bool) -> Option<(u8, u32)> {
    if pinned {
        return None;
    }
    match stage {
        0 => Some((1, 4_000)),
        1 => Some((2, 10_000)),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InitialBalloonAction {
    Wait,
    ArmGrace,
    ShowNow,
}

fn decide_initial_balloon(
    has_pending: bool,
    has_any_icon: bool,
    has_real_icon: bool,
    grace_armed: bool,
    grace_elapsed: bool,
) -> InitialBalloonAction {
    if !has_pending {
        return InitialBalloonAction::Wait;
    }
    if has_real_icon || (grace_elapsed && has_any_icon) {
        InitialBalloonAction::ShowNow
    } else if !grace_elapsed && !grace_armed {
        InitialBalloonAction::ArmGrace
    } else {
        InitialBalloonAction::Wait
    }
}

fn exe_pin_suffix() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| {
            p.file_name()
                .filter(|n| !n.is_empty())
                .map(|n| format!("\\{}", n.to_string_lossy()))
        })
        .unwrap_or_else(|| r"\WirelessTaskBar.exe".to_string())
}

fn query_icon_size(hwnd: HWND, dpi_override: u32) -> i32 {
    let dpi = if dpi_override != 0 {
        dpi_override
    } else if !hwnd.is_null() {
        unsafe { GetDpiForWindow(hwnd) }
    } else {
        0
    };
    let raw = if dpi != 0 {
        unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) }
    } else {
        unsafe { GetSystemMetrics(SM_CXSMICON) }
    };
    raw.max(16)
}

unsafe fn wide_eq_ascii_ignore_case(ptr: *const u16, expected: &[u8]) -> bool {
    if (ptr as usize) < 0x10000 {
        return false;
    }
    for (i, &b) in expected.iter().enumerate() {
        let ch = *ptr.add(i);
        if ch > 0x7F || !(ch as u8).eq_ignore_ascii_case(&b) {
            return false;
        }
    }
    *ptr.add(expected.len()) == 0
}

fn new_notify_icon_data(hwnd: HWND, uid: u32) -> NOTIFYICONDATAW {
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = uid;
    nid
}

fn send_icon_update(hwnd: HWND, msg: u32, uid: u32, hicon: Option<HICON>, tip: &str) -> bool {
    let mut nid = new_notify_icon_data(hwnd, uid);
    nid.uCallbackMessage = WM_TRAYICON;
    nid.szTip = encode_utf16_z::<128>(tip);
    if let Some(icon) = hicon {
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.hIcon = icon;
    } else {
        nid.uFlags = NIF_MESSAGE | NIF_TIP;
    }
    unsafe { Shell_NotifyIconW(msg, &nid) != 0 }
}

fn delete_tray_icon(hwnd: HWND, uid: u32, hicon: HICON) {
    let nid = new_notify_icon_data(hwnd, uid);
    unsafe {
        Shell_NotifyIconW(NIM_DELETE, &nid);
    }
    if !hicon.is_null() {
        unsafe {
            DestroyIcon(hicon);
        }
    }
}

struct TrayState {
    hwnd: Cell<HWND>,
    store: Arc<ReadingStore>,
    on_check_update: Arc<dyn Fn(bool, isize) + Send + Sync>,
    coordinator: RefCell<Option<DeviceCoordinator>>,
    exe_suffix: String,
    light: Cell<bool>,
    icon_size: Cell<i32>,
    no_update: bool,
    relaunch: Cell<bool>,
    quitting: Cell<bool>,
    destroyed: Cell<bool>,
    menu_open: Cell<bool>,
    initial_balloon: RefCell<Option<String>>,
    initial_balloon_armed: Cell<bool>,
    pending_balloon: RefCell<Option<(String, String)>>,
    pin_stage: Cell<Option<u8>>,
    retry_add_attempts: Cell<u8>,
    retry_timer_armed: Cell<bool>,
    syncing: Cell<bool>,
    resync_needed: Cell<bool>,
    recreate_needed: Cell<bool>,
    taskbar_created_msg: u32,
    hdevnotify: Cell<HDEVNOTIFY>,
    icons: RefCell<HashMap<String, TrayIconEntry>>,
}

impl TrayState {
    fn new(
        store: Arc<ReadingStore>,
        initial_balloon: Option<String>,
        no_update: bool,
        on_check_update: Arc<dyn Fn(bool, isize) + Send + Sync>,
        taskbar_created_msg: u32,
    ) -> Self {
        Self {
            hwnd: Cell::new(ptr::null_mut()),
            store,
            on_check_update,
            coordinator: RefCell::new(None),
            exe_suffix: exe_pin_suffix(),
            light: Cell::new(win32::is_light_theme()),
            icon_size: Cell::new(16),
            no_update,
            relaunch: Cell::new(false),
            quitting: Cell::new(false),
            destroyed: Cell::new(false),
            menu_open: Cell::new(false),
            initial_balloon: RefCell::new(initial_balloon),
            initial_balloon_armed: Cell::new(false),
            pending_balloon: RefCell::new(None),
            pin_stage: Cell::new(None),
            retry_add_attempts: Cell::new(0),
            retry_timer_armed: Cell::new(false),
            syncing: Cell::new(false),
            resync_needed: Cell::new(false),
            recreate_needed: Cell::new(false),
            taskbar_created_msg,
            hdevnotify: Cell::new(ptr::null_mut()),
            icons: RefCell::new(HashMap::new()),
        }
    }

    fn first_icon_uid(&self) -> Option<u32> {
        self.icons
            .borrow()
            .iter()
            .min_by(|a, b| a.0.cmp(b.0))
            .map(|(_, e)| e.uid)
    }

    fn arm_pin_timer(&self) {
        let hwnd = self.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        self.pin_stage.set(Some(0));
        unsafe {
            SetTimer(hwnd, TIMER_PIN, 1_000, None);
        }
    }

    fn on_pin_timer(&self) {
        let Some(stage) = self.pin_stage.get() else {
            return;
        };
        let pinned = win32::pin_to_taskbar(&self.exe_suffix);
        match next_pin_delay_ms(stage, pinned) {
            Some((next_stage, delay_ms)) => {
                self.pin_stage.set(Some(next_stage));
                let hwnd = self.hwnd.get();
                if !hwnd.is_null() {
                    unsafe {
                        SetTimer(hwnd, TIMER_PIN, delay_ms, None);
                    }
                }
            }
            None => {
                self.pin_stage.set(None);
            }
        }
    }

    fn show_balloon(&self, title: &str, body: &str) {
        let Some(uid) = self.first_icon_uid() else {
            *self.pending_balloon.borrow_mut() = Some((title.to_string(), body.to_string()));
            return;
        };
        let hwnd = self.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        let mut nid = new_notify_icon_data(hwnd, uid);
        nid.uFlags = NIF_INFO;
        nid.szInfo = encode_utf16_z::<256>(body);
        nid.szInfoTitle = encode_utf16_z::<64>(title);
        nid.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND;
        unsafe {
            Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    fn arm_retry_add_timer(&self) {
        if self.retry_timer_armed.get() {
            return;
        }
        let hwnd = self.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        if let Some(delay_ms) = next_retry_add_delay_ms(self.retry_add_attempts.get()) {
            self.retry_timer_armed.set(true);
            unsafe {
                SetTimer(hwnd, TIMER_RETRY_ADD, delay_ms, None);
            }
        }
    }

    fn reset_retry_add(&self) {
        self.retry_add_attempts.set(0);
        if self.retry_timer_armed.replace(false) {
            let hwnd = self.hwnd.get();
            if !hwnd.is_null() {
                unsafe {
                    KillTimer(hwnd, TIMER_RETRY_ADD);
                }
            }
        }
    }

    fn on_retry_add_timer(&self) {
        self.retry_timer_armed.set(false);
        self.retry_add_attempts
            .set(self.retry_add_attempts.get().saturating_add(1));
        self.sync_icons();
    }

    fn sync_icons(&self) {
        if self.syncing.get() {
            self.resync_needed.set(true);
            return;
        }
        self.syncing.set(true);

        loop {
            self.resync_needed.set(false);
            if self.recreate_needed.replace(false) {
                self.prepare_taskbar_recreate();
            }
            self.sync_icons_once();
            if !self.resync_needed.get() && !self.recreate_needed.get() {
                break;
            }
        }

        self.syncing.set(false);
    }

    fn sync_icons_once(&self) {
        let hwnd = self.hwnd.get();
        if hwnd.is_null() {
            return;
        }

        let (want, next_stale) = self.store.snapshot(Instant::now());
        let light = self.light.get();
        let size = self.icon_size.get();

        // 1. Remove gone icons (collect without holding RefMut across Shell_NotifyIconW).
        let removed: Vec<(u32, HICON)> = {
            let mut map = self.icons.borrow_mut();
            let gone_keys: Vec<String> = map
                .keys()
                .filter(|k| !want.iter().any(|(wk, _)| wk == *k))
                .cloned()
                .collect();
            gone_keys
                .into_iter()
                .filter_map(|k| map.remove(&k).map(|e| (e.uid, e.hicon)))
                .collect()
        };
        for (uid, hicon) in removed {
            delete_tray_icon(hwnd, uid, hicon);
        }

        // 2. Add new or update changed icons.
        let mut added_new = false;
        let mut retry_needed = false;
        for (key, desc) in want {
            enum Action {
                Skip,
                Add(u32),
                Modify(u32, HICON),
            }

            let action = {
                let map = self.icons.borrow();
                match map.get(&key) {
                    Some(existing)
                        if existing.desc == desc
                            && existing.light == light
                            && existing.size == size =>
                    {
                        Action::Skip
                    }
                    Some(existing) => Action::Modify(existing.uid, existing.hicon),
                    None => Action::Add(tray_uid(&key)),
                }
            };

            match action {
                Action::Skip => {}
                Action::Add(uid) => {
                    let hicon =
                        render_tray_icon(size, desc.kind.glyph(), desc.percent, desc.bar, light);
                    let Some(hicon) = hicon else {
                        continue;
                    };
                    if send_icon_update(hwnd, NIM_ADD, uid, Some(hicon), &desc.tip) {
                        self.icons.borrow_mut().insert(
                            key,
                            TrayIconEntry {
                                uid,
                                hicon,
                                desc,
                                light,
                                size,
                            },
                        );
                        added_new = true;
                    } else {
                        unsafe {
                            DestroyIcon(hicon);
                        }
                        retry_needed = true;
                    }
                }
                Action::Modify(uid, old_hicon) => {
                    let new_hicon =
                        render_tray_icon(size, desc.kind.glyph(), desc.percent, desc.bar, light);
                    let modified = send_icon_update(hwnd, NIM_MODIFY, uid, new_hicon, &desc.tip);
                    let readded = if modified {
                        false
                    } else {
                        let fallback = new_hicon.or((!old_hicon.is_null()).then_some(old_hicon));
                        send_icon_update(hwnd, NIM_ADD, uid, fallback, &desc.tip)
                    };
                    if modified || readded {
                        {
                            let mut map = self.icons.borrow_mut();
                            if let Some(entry) = map.get_mut(&key) {
                                entry.apply_modify(new_hicon, desc, light, size);
                            }
                        }
                        if new_hicon.is_some() && !old_hicon.is_null() {
                            unsafe {
                                DestroyIcon(old_hicon);
                            }
                        }
                        if readded {
                            added_new = true;
                        }
                    } else {
                        if let Some(hicon) = new_hicon {
                            if hicon != old_hicon {
                                unsafe {
                                    DestroyIcon(hicon);
                                }
                            }
                        }
                        if let Some(removed) = self.icons.borrow_mut().remove(&key) {
                            if !removed.hicon.is_null() {
                                unsafe {
                                    DestroyIcon(removed.hicon);
                                }
                            }
                        }
                        retry_needed = true;
                    }
                }
            }
        }

        if added_new {
            self.arm_pin_timer();
        }
        if retry_needed {
            self.arm_retry_add_timer();
        } else {
            self.reset_retry_add();
        }

        self.maybe_show_initial_balloon(false);

        if self.first_icon_uid().is_some() {
            let pending = self.pending_balloon.borrow_mut().take();
            if let Some((title, body)) = pending {
                self.show_balloon(&title, &body);
            }
        }

        match clamp_stale_delay_ms(next_stale) {
            Some(ms) => unsafe {
                SetTimer(hwnd, TIMER_STALE, ms, None);
            },
            None => unsafe {
                KillTimer(hwnd, TIMER_STALE);
            },
        }
    }

    fn maybe_show_initial_balloon(&self, grace_elapsed: bool) {
        let has_pending = self.initial_balloon.borrow().is_some();
        if !has_pending {
            return;
        }
        let hwnd = self.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        let (has_any_icon, has_real_icon) = {
            let map = self.icons.borrow();
            (!map.is_empty(), map.keys().any(|k| k != "none"))
        };
        match decide_initial_balloon(
            has_pending,
            has_any_icon,
            has_real_icon,
            self.initial_balloon_armed.get(),
            grace_elapsed,
        ) {
            InitialBalloonAction::ShowNow => {
                let body = self.initial_balloon.borrow_mut().take();
                self.initial_balloon_armed.set(false);
                unsafe {
                    KillTimer(hwnd, TIMER_INITIAL_BALLOON);
                }
                if let Some(body) = body {
                    self.show_balloon("WirelessTaskBar", &body);
                }
            }
            InitialBalloonAction::ArmGrace => {
                self.initial_balloon_armed.set(true);
                unsafe {
                    SetTimer(hwnd, TIMER_INITIAL_BALLOON, INITIAL_BALLOON_GRACE_MS, None);
                }
            }
            InitialBalloonAction::Wait => {}
        }
    }

    fn on_initial_balloon_timer(&self) {
        self.initial_balloon_armed.set(false);
        self.maybe_show_initial_balloon(true);
    }

    fn clear_icons(&self) {
        let hwnd = self.hwnd.get();
        let entries: Vec<(u32, HICON)> = {
            let mut map = self.icons.borrow_mut();
            map.drain().map(|(_, e)| (e.uid, e.hicon)).collect()
        };
        for (uid, hicon) in entries {
            delete_tray_icon(hwnd, uid, hicon);
        }
    }

    fn prepare_taskbar_recreate(&self) {
        self.light.set(win32::is_light_theme());
        self.icon_size.set(query_icon_size(self.hwnd.get(), 0));
        self.reset_retry_add();
        self.clear_icons();
    }

    fn on_taskbar_created(&self) {
        if self.syncing.get() {
            self.recreate_needed.set(true);
            return;
        }
        self.prepare_taskbar_recreate();
        self.sync_icons();
    }

    fn refresh_icon_size(&self, dpi: u32) {
        let new_size = query_icon_size(self.hwnd.get(), dpi);
        if new_size != self.icon_size.get() {
            self.icon_size.set(new_size);
            self.sync_icons();
        }
    }

    fn show_context_menu(&self) {
        if self.menu_open.get() {
            return;
        }
        let hwnd = self.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        self.menu_open.set(true);
        let _guard = FlagGuard(&self.menu_open);

        let hmenu = unsafe { CreatePopupMenu() };
        if hmenu.is_null() {
            return;
        }
        let _menu_guard = MenuGuard(hmenu);

        let check_w = win32::to_wide("Check for updates");
        let exit_w = win32::to_wide("Exit");
        unsafe {
            AppendMenuW(hmenu, MF_STRING, IDM_CHECK_UPDATE, check_w.as_ptr());
            AppendMenuW(hmenu, MF_STRING, IDM_EXIT, exit_w.as_ptr());
        }

        let mut pt = POINT { x: 0, y: 0 };
        unsafe {
            GetCursorPos(&mut pt);
            SetForegroundWindow(hwnd);
        }
        let cmd = unsafe {
            TrackPopupMenuEx(
                hmenu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
                pt.x,
                pt.y,
                hwnd,
                ptr::null(),
            )
        };
        unsafe {
            PostMessageW(hwnd, WM_NULL, 0, 0);
        }

        match cmd as usize {
            IDM_CHECK_UPDATE => (self.on_check_update)(true, hwnd as isize),
            IDM_EXIT => unsafe {
                PostQuitMessage(0);
            },
            _ => {}
        }
    }

    fn cleanup_ui(&self) {
        let hdn = self.hdevnotify.replace(ptr::null_mut());
        if !hdn.is_null() {
            unsafe {
                UnregisterDeviceNotification(hdn);
            }
        }

        self.reset_retry_add();
        self.clear_icons();
        let hwnd = self.hwnd.get();
        if !hwnd.is_null() {
            drain_queued_balloons(hwnd);
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        if lparam != 0 {
            let cs = &*(lparam as *const CREATESTRUCTW);
            let ptr = cs.lpCreateParams as *const TrayState;
            if !ptr.is_null() {
                (*ptr).hwnd.set(hwnd);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
            }
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &*ptr;

    if msg == WM_NCDESTROY {
        state.destroyed.set(true);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    if msg == WM_DESTROY {
        state.cleanup_ui();
        if !state.quitting.get() {
            PostQuitMessage(0);
        }
        return 0;
    }

    if state.taskbar_created_msg != 0 && msg == state.taskbar_created_msg {
        state.on_taskbar_created();
        return 0;
    }

    match msg {
        WM_APP_SYNC => {
            state.sync_icons();
            0
        }
        WM_APP_BALLOON => {
            if lparam != 0 {
                let payload = Box::from_raw(lparam as *mut (String, String));
                state.show_balloon(&payload.0, &payload.1);
            }
            0
        }
        WM_APP_RELAUNCH => {
            state.relaunch.set(true);
            PostQuitMessage(0);
            0
        }
        WM_TRAYICON => {
            let tray_msg = (lparam as u32) & 0xFFFF;
            if tray_msg == WM_RBUTTONUP || tray_msg == WM_CONTEXTMENU {
                state.show_context_menu();
            }
            0
        }
        WM_SETTINGCHANGE => {
            if wide_eq_ascii_ignore_case(lparam as *const u16, b"ImmersiveColorSet") {
                let new_light = win32::is_light_theme();
                if new_light != state.light.get() {
                    state.light.set(new_light);
                    state.sync_icons();
                }
            }
            if is_icon_size_setting_change(wparam) {
                state.refresh_icon_size(0);
            }
            0
        }
        WM_DPICHANGED => {
            let dpi = (wparam & 0xFFFF) as u32;
            state.refresh_icon_size(dpi);
            0
        }
        WM_DISPLAYCHANGE => {
            state.refresh_icon_size(0);
            0
        }
        WM_DEVICECHANGE => {
            let ev = wparam as u32;
            if ev == DBT_DEVICEARRIVAL
                || ev == DBT_DEVICEREMOVECOMPLETE
                || ev == DBT_DEVNODES_CHANGED
            {
                SetTimer(hwnd, TIMER_DEVCHANGE, DEVCHANGE_DEBOUNCE_MS, None);
            }
            1
        }
        WM_POWERBROADCAST => {
            if wparam as u32 == PBT_APMRESUMEAUTOMATIC {
                if let Some(coord) = state.coordinator.borrow().as_ref() {
                    coord.on_power_resume();
                }
            }
            1
        }
        WM_TIMER => match wparam {
            TIMER_STALE => {
                KillTimer(hwnd, TIMER_STALE);
                state.sync_icons();
                0
            }
            TIMER_PIN => {
                KillTimer(hwnd, TIMER_PIN);
                state.on_pin_timer();
                0
            }
            TIMER_DEVCHANGE => {
                KillTimer(hwnd, TIMER_DEVCHANGE);
                if let Some(coord) = state.coordinator.borrow().as_ref() {
                    coord.on_device_change();
                }
                0
            }
            TIMER_UPDATE => {
                if !state.no_update {
                    SetTimer(hwnd, TIMER_UPDATE, UPDATE_INTERVAL_MS, None);
                    (state.on_check_update)(false, hwnd as isize);
                } else {
                    KillTimer(hwnd, TIMER_UPDATE);
                }
                0
            }
            TIMER_INITIAL_BALLOON => {
                KillTimer(hwnd, TIMER_INITIAL_BALLOON);
                state.on_initial_balloon_timer();
                0
            }
            TIMER_RETRY_ADD => {
                KillTimer(hwnd, TIMER_RETRY_ADD);
                state.on_retry_add_timer();
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        },
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn drain_queued_balloons(hwnd: HWND) {
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    while unsafe { PeekMessageW(&mut msg, hwnd, WM_APP_BALLOON, WM_APP_BALLOON, PM_REMOVE) } != 0 {
        if msg.lParam != 0 {
            unsafe {
                drop(Box::from_raw(msg.lParam as *mut (String, String)));
            }
        }
    }
}

pub fn run_tray_loop(
    store: Arc<ReadingStore>,
    initial_balloon: Option<String>,
    no_update: bool,
    on_check_update: Arc<dyn Fn(bool, isize) + Send + Sync>,
    on_setup_coordinator: impl FnOnce(isize) -> DeviceCoordinator,
) -> bool {
    let hinst: HINSTANCE = unsafe { GetModuleHandleW(ptr::null()) };
    let class_w = win32::to_wide("WirelessTaskBar_TrayWindow");
    let title_w = win32::to_wide("WirelessTaskBar");

    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: ptr::null_mut(),
        hCursor: ptr::null_mut(),
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: class_w.as_ptr(),
        hIconSm: ptr::null_mut(),
    };

    if unsafe { RegisterClassExW(&wc) } == 0
        && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS
    {
        return false;
    }

    let taskbar_created_msg =
        unsafe { RegisterWindowMessageW(win32::to_wide("TaskbarCreated").as_ptr()) };

    let state = Box::new(TrayState::new(
        store,
        initial_balloon,
        no_update,
        on_check_update,
        taskbar_created_msg,
    ));

    // Top-level invisible window (NOT HWND_MESSAGE) so broadcasts like WM_SETTINGCHANGE,
    // TaskbarCreated, and WM_DEVICECHANGE are delivered.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_w.as_ptr(),
            title_w.as_ptr(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            hinst,
            (&raw const *state).cast(),
        )
    };

    if hwnd.is_null() {
        unsafe {
            UnregisterClassW(class_w.as_ptr(), hinst);
        }
        return false;
    }

    state.icon_size.set(query_icon_size(hwnd, 0));

    let filter = DEV_BROADCAST_DEVICEINTERFACE_W {
        dbcc_size: size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
        dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE,
        dbcc_reserved: 0,
        dbcc_classguid: GUID_DEVINTERFACE_HID,
        dbcc_name: [0],
    };
    let hdevnotify = unsafe {
        RegisterDeviceNotificationW(
            hwnd,
            (&raw const filter).cast(),
            DEVICE_NOTIFY_WINDOW_HANDLE,
        )
    };
    state.hdevnotify.set(hdevnotify);

    let coord = on_setup_coordinator(hwnd as isize);
    *state.coordinator.borrow_mut() = Some(coord);

    state.sync_icons();

    if !no_update {
        unsafe {
            SetTimer(hwnd, TIMER_UPDATE, UPDATE_STARTUP_DELAY_MS, None);
        }
    }

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let ret = unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) };
        if ret <= 0 {
            break;
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    state.quitting.set(true);
    state.cleanup_ui();

    let coord = state.coordinator.borrow_mut().take();
    if let Some(coord) = coord {
        coord.stop();
    }

    if !state.destroyed.get() {
        unsafe {
            DestroyWindow(hwnd);
        }
    }
    unsafe {
        UnregisterClassW(class_w.as_ptr(), hinst);
    }

    state.relaunch.get()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn retry_add_timer_caps_consecutive_attempts() {
        for attempt in 0..MAX_RETRY_ADD_ATTEMPTS {
            assert_eq!(next_retry_add_delay_ms(attempt), Some(RETRY_ADD_DELAY_MS));
        }
        assert_eq!(next_retry_add_delay_ms(MAX_RETRY_ADD_ATTEMPTS), None);
        assert_eq!(next_retry_add_delay_ms(u8::MAX), None);
    }

    #[test]
    fn setting_change_recognizes_dpi_and_nonclient_metrics() {
        assert!(is_icon_size_setting_change(SPI_SETNONCLIENTMETRICS as WPARAM));
        assert!(is_icon_size_setting_change(SPI_SETLOGICALDPIOVERRIDE as WPARAM));
        assert!(!is_icon_size_setting_change(0));
        assert!(!is_icon_size_setting_change(0x001A));
    }

    #[test]
    fn timer_stale_clamps_minimum_to_1000_ms() {
        assert_eq!(clamp_stale_delay_ms(None), None);
        assert_eq!(clamp_stale_delay_ms(Some(Duration::ZERO)), Some(1_000));
        assert_eq!(
            clamp_stale_delay_ms(Some(Duration::from_millis(250))),
            Some(1_000)
        );
        assert_eq!(
            clamp_stale_delay_ms(Some(Duration::from_secs(45))),
            Some(45_000)
        );
        assert_eq!(
            clamp_stale_delay_ms(Some(Duration::from_secs(10_000_000))),
            Some(i32::MAX as u32)
        );
    }

    #[test]
    fn pin_timer_schedule_and_early_stop() {
        assert_eq!(next_pin_delay_ms(0, true), None);
        assert_eq!(next_pin_delay_ms(0, false), Some((1, 4_000)));
        assert_eq!(next_pin_delay_ms(1, false), Some((2, 10_000)));
        assert_eq!(next_pin_delay_ms(1, true), None);
        assert_eq!(next_pin_delay_ms(2, false), None);
    }

    #[test]
    fn wide_eq_ascii_ignore_case_handles_null_small_int_and_case() {
        unsafe {
            assert!(!wide_eq_ascii_ignore_case(ptr::null(), b"ImmersiveColorSet"));
            assert!(!wide_eq_ascii_ignore_case(
                0x1234usize as *const u16,
                b"ImmersiveColorSet"
            ));
            let ok = win32::to_wide("immersivecolorset");
            assert!(wide_eq_ascii_ignore_case(ok.as_ptr(), b"ImmersiveColorSet"));
            let extra = win32::to_wide("ImmersiveColorSetExtra");
            assert!(!wide_eq_ascii_ignore_case(
                extra.as_ptr(),
                b"ImmersiveColorSet"
            ));
            let short = win32::to_wide("Immersive");
            assert!(!wide_eq_ascii_ignore_case(
                short.as_ptr(),
                b"ImmersiveColorSet"
            ));
        }
    }

    #[test]
    fn post_balloon_frees_boxed_payload_when_post_fails_and_handles_zero_hwnd() {
        post_balloon(0, "Title".into(), "Body".into());

        // Create and immediately destroy a real window so the HWND is guaranteed invalid.
        let hinst = unsafe { GetModuleHandleW(ptr::null()) };
        let class_w = win32::to_wide("STATIC");
        let empty_w = win32::to_wide("");
        let dead_hwnd = unsafe {
            CreateWindowExW(
                0,
                class_w.as_ptr(),
                empty_w.as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                hinst,
                ptr::null(),
            )
        };
        assert!(!dead_hwnd.is_null());
        unsafe {
            DestroyWindow(dead_hwnd);
        }

        // PostMessageW to dead_hwnd fails and must reclaim Box<(String, String)> without crashing.
        post_balloon(dead_hwnd as isize, "Title".into(), "Body".into());
    }

    #[test]
    fn initial_balloon_defers_none_until_grace_and_fires_immediately_on_real_icon() {
        // Without a pending balloon, nothing happens.
        assert_eq!(
            decide_initial_balloon(false, true, true, false, false),
            InitialBalloonAction::Wait
        );

        // Only "none" present before timeout: arm the 2.5 s grace timer instead of firing now
        // (avoids immediate NIM_DELETE dismissal when a real device reports milliseconds later).
        assert_eq!(
            decide_initial_balloon(true, true, false, false, false),
            InitialBalloonAction::ArmGrace
        );
        // Subsequent sync while only "none" is still present and timer already armed: keep waiting.
        assert_eq!(
            decide_initial_balloon(true, true, false, true, false),
            InitialBalloonAction::Wait
        );

        // Real device icon present before timeout (whether grace timer was armed or not): fire immediately.
        assert_eq!(
            decide_initial_balloon(true, true, true, false, false),
            InitialBalloonAction::ShowNow
        );
        assert_eq!(
            decide_initial_balloon(true, true, true, true, false),
            InitialBalloonAction::ShowNow
        );

        // Only "none" present when grace timer elapses: safe to fire on "none".
        assert_eq!(
            decide_initial_balloon(true, true, false, false, true),
            InitialBalloonAction::ShowNow
        );
    }

    #[test]
    fn hidden_window_relaunch_and_balloon_drain_work_without_leaks() {
        // Verify raw Box roundtrip via WM_APP_BALLOON queue drain on a real hidden window.
        let hinst = unsafe { GetModuleHandleW(ptr::null()) };
        let class_w = win32::to_wide("WirelessTaskBar_TrayTestWnd");
        let empty_w = win32::to_wide("");

        unsafe extern "system" fn test_wnd_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if msg == WM_APP_RELAUNCH {
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const AtomicBool;
                if !ptr.is_null() {
                    (*ptr).store(true, Ordering::Release);
                }
                return 0;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(test_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: ptr::null_mut(),
            hCursor: ptr::null_mut(),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: class_w.as_ptr(),
            hIconSm: ptr::null_mut(),
        };
        assert!(
            unsafe { RegisterClassExW(&wc) } != 0
                || unsafe { GetLastError() } == ERROR_CLASS_ALREADY_EXISTS
        );

        let relaunch_seen = AtomicBool::new(false);
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_w.as_ptr(),
                empty_w.as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                hinst,
                ptr::null(),
            )
        };
        assert!(!hwnd.is_null());
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const relaunch_seen) as isize);
        }

        // Post a balloon and drain without dispatching -> payload is freed.
        post_balloon(hwnd as isize, "T".into(), "B".into());
        drain_queued_balloons(hwnd);

        // Post relaunch and dispatch one message -> test_wnd_proc sets relaunch_seen.
        post_relaunch(hwnd as isize);
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        assert_ne!(
            unsafe { PeekMessageW(&mut msg, hwnd, WM_APP_RELAUNCH, WM_APP_RELAUNCH, PM_REMOVE) },
            0
        );
        unsafe {
            DispatchMessageW(&msg);
            DestroyWindow(hwnd);
            UnregisterClassW(class_w.as_ptr(), hinst);
        }
        assert!(relaunch_seen.load(Ordering::Acquire));
    }

    #[test]
    fn tray_icon_entry_apply_modify_preserves_visual_cache_on_render_failure() {
        use crate::state::{BarColor, DeviceKind};

        let old_icon = 0x100usize as HICON;
        let new_icon = 0x200usize as HICON;
        let orig_desc = IconDesc {
            kind: DeviceKind::Mouse,
            percent: 80,
            bar: BarColor::Green,
            tip: "Mouse: 80%".into(),
        };
        let mut entry = TrayIconEntry {
            uid: 1,
            hicon: old_icon,
            desc: orig_desc.clone(),
            light: false,
            size: 16,
        };

        // Render failure updates tip only, keeping old hicon/light/size and visual desc fields
        // so the next sync retries rendering the icon.
        let next_desc = IconDesc {
            kind: DeviceKind::Mouse,
            percent: 15,
            bar: BarColor::Red,
            tip: "Mouse: 15%".into(),
        };
        entry.apply_modify(None, next_desc.clone(), true, 24);
        assert_eq!(entry.hicon, old_icon);
        assert!(!entry.light);
        assert_eq!(entry.size, 16);
        assert_eq!(entry.desc.percent, 80);
        assert_eq!(entry.desc.bar, BarColor::Green);
        assert_eq!(entry.desc.tip, "Mouse: 15%");
        assert_ne!(entry.desc, next_desc);

        // Render success updates hicon, full desc, light, and size.
        entry.apply_modify(Some(new_icon), next_desc.clone(), true, 24);
        assert_eq!(entry.hicon, new_icon);
        assert!(entry.light);
        assert_eq!(entry.size, 24);
        assert_eq!(entry.desc, next_desc);
    }
}
