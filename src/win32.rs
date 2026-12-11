use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_GETIDLIST_FILTER_CLASS, CM_GETIDLIST_FILTER_PRESENT, CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
    CM_Get_DevNode_PropertyW, CM_Get_Device_ID_ListW, CM_Get_Device_ID_List_SizeW,
    CM_Get_Device_Interface_ListW, CM_Get_Device_Interface_List_SizeW, CM_LOCATE_DEVNODE_NORMAL,
    CM_Locate_DevNodeW, CR_BUFFER_SMALL, CR_SUCCESS,
};
use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    GUID_DEVINTERFACE_HID, HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData,
    HidD_GetPreparsedData, HidD_GetProductString, HidP_GetCaps, PHIDP_PREPARSED_DATA,
};
use windows_sys::Win32::Devices::Properties::DEVPROPKEY;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS,
    ERROR_OPERATION_ABORTED, ERROR_SUCCESS, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile,
    WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_DWORD, REG_EXPAND_SZ, REG_SZ,
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, CreateProcessW, PROCESS_INFORMATION, ResetEvent, STARTUPINFOW,
    SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};

#[derive(Debug)]
pub struct Handle(pub HANDLE);

// SAFETY: Win32 kernel handles (files, events, mutexes, processes) are thread-safe kernel object handles.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Handle {
    pub fn is_valid(&self) -> bool {
        handle_usable(self.0)
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if self.is_valid() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

fn handle_usable(h: HANDLE) -> bool {
    !h.is_null() && h != INVALID_HANDLE_VALUE
}

struct RegKey(HKEY);

impl Drop for RegKey {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }
}

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn os_to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

pub fn old_exe_path(current_exe: &Path) -> PathBuf {
    let mut old_os = current_exe.as_os_str().to_os_string();
    old_os.push(".old");
    PathBuf::from(old_os)
}

pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

pub fn split_multi_sz(buf: &[u16]) -> Vec<String> {
    buf.split(|&c| c == 0)
        .take_while(|part| !part.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

pub fn hid_paths() -> Vec<String> {
    let mut len: u32 = 0;
    for _ in 0..4 {
        let ret = unsafe {
            CM_Get_Device_Interface_List_SizeW(
                &mut len,
                &GUID_DEVINTERFACE_HID,
                ptr::null(),
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            )
        };
        if ret != CR_SUCCESS || len == 0 {
            return Vec::new();
        }
        let mut buf = vec![0u16; len as usize];
        let ret = unsafe {
            CM_Get_Device_Interface_ListW(
                &GUID_DEVINTERFACE_HID,
                ptr::null(),
                buf.as_mut_ptr(),
                len,
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            )
        };
        if ret == CR_SUCCESS {
            return split_multi_sz(&buf);
        }
        if ret != CR_BUFFER_SMALL {
            return Vec::new();
        }
    }
    Vec::new()
}

pub fn device_ids(class_guid: Option<&str>) -> Option<Vec<String>> {
    let wide_filter = class_guid.map(to_wide);
    let filter_ptr = wide_filter.as_ref().map_or(ptr::null(), |v| v.as_ptr());
    let flags = if class_guid.is_some() {
        CM_GETIDLIST_FILTER_PRESENT | CM_GETIDLIST_FILTER_CLASS
    } else {
        CM_GETIDLIST_FILTER_PRESENT
    };
    for _ in 0..4 {
        let mut len: u32 = 0;
        let ret = unsafe { CM_Get_Device_ID_List_SizeW(&mut len, filter_ptr, flags) };
        if ret != CR_SUCCESS {
            return None;
        }
        if len == 0 {
            return Some(Vec::new());
        }
        let mut buf = vec![0u16; len as usize];
        let ret = unsafe { CM_Get_Device_ID_ListW(filter_ptr, buf.as_mut_ptr(), len, flags) };
        if ret == CR_SUCCESS {
            return Some(split_multi_sz(&buf));
        }
        if ret != CR_BUFFER_SMALL {
            return None;
        }
    }
    None
}

pub fn locate_devnode(id: &str) -> Option<u32> {
    let wide = to_wide(id);
    let mut dev: u32 = 0;
    let ret = unsafe { CM_Locate_DevNodeW(&mut dev, wide.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) };
    if ret == CR_SUCCESS {
        Some(dev)
    } else {
        None
    }
}

pub fn devnode_prop(dev: u32, key: &DEVPROPKEY) -> Option<Vec<u8>> {
    let mut prop_type: u32 = 0;
    for _ in 0..4 {
        let mut size: u32 = 0;
        let ret = unsafe {
            CM_Get_DevNode_PropertyW(dev, key, &mut prop_type, ptr::null_mut(), &mut size, 0)
        };
        if (ret != CR_BUFFER_SMALL && ret != CR_SUCCESS) || size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let ret = unsafe {
            CM_Get_DevNode_PropertyW(dev, key, &mut prop_type, buf.as_mut_ptr(), &mut size, 0)
        };
        if ret == CR_SUCCESS {
            buf.truncate(size as usize);
            return Some(buf);
        }
        if ret != CR_BUFFER_SMALL {
            return None;
        }
    }
    None
}

pub fn open_hid(path: &str, access: u32, overlapped: bool) -> Option<Handle> {
    let wide = to_wide(path);
    let flags = if overlapped { FILE_FLAG_OVERLAPPED } else { 0 };
    let h = unsafe {
        CreateFileW(
            wide.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            ptr::null(),
            OPEN_EXISTING,
            flags,
            ptr::null_mut(),
        )
    };
    let handle = Handle(h);
    if handle.is_valid() {
        Some(handle)
    } else {
        None
    }
}

pub fn hid_caps(h: HANDLE) -> Option<HIDP_CAPS> {
    if !handle_usable(h) {
        return None;
    }
    let mut pp: PHIDP_PREPARSED_DATA = 0;
    if unsafe { HidD_GetPreparsedData(h, &mut pp) } == 0 {
        return None;
    }
    let mut caps: HIDP_CAPS = unsafe { std::mem::zeroed() };
    let status = unsafe { HidP_GetCaps(pp, &mut caps) };
    unsafe { HidD_FreePreparsedData(pp) };
    if status == HIDP_STATUS_SUCCESS {
        Some(caps)
    } else {
        None
    }
}

pub fn hid_product_string(h: HANDLE, fallback: &str) -> String {
    if !handle_usable(h) {
        return fallback.to_string();
    }
    let mut buf = [0u16; 128];
    let ok = unsafe {
        HidD_GetProductString(
            h,
            buf.as_mut_ptr().cast::<core::ffi::c_void>(),
            std::mem::size_of_val(&buf) as u32,
        )
    };
    if ok != 0 {
        let s = from_wide(&buf);
        if !s.is_empty() {
            return s;
        }
    }
    fallback.to_string()
}

pub fn create_event(manual_reset: bool) -> Option<Handle> {
    let h = unsafe { CreateEventW(ptr::null(), i32::from(manual_reset), 0, ptr::null()) };
    let handle = Handle(h);
    if handle.is_valid() {
        Some(handle)
    } else {
        None
    }
}

pub fn set_event(h: HANDLE) {
    if handle_usable(h) {
        unsafe {
            SetEvent(h);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadStatus {
    Bytes(usize),
    Timeout,
    Stopped,
    Error,
}

fn cancel_and_drain(h: HANDLE, ov: &OVERLAPPED) -> Result<usize, u32> {
    unsafe {
        CancelIoEx(h, ov);
        let mut bytes: u32 = 0;
        if GetOverlappedResult(h, ov, &mut bytes, 1) != 0 {
            Ok(bytes as usize)
        } else {
            Err(GetLastError())
        }
    }
}

pub fn read_file_overlapped(
    h: HANDLE,
    buf: &mut [u8],
    io_event: HANDLE,
    stop_event: Option<HANDLE>,
    timeout_ms: u32,
) -> ReadStatus {
    if !handle_usable(h) || !handle_usable(io_event) {
        return ReadStatus::Error;
    }
    if let Some(stop) = stop_event {
        if !handle_usable(stop) {
            return ReadStatus::Error;
        }
        if unsafe { WaitForSingleObject(stop, 0) } == WAIT_OBJECT_0 {
            return ReadStatus::Stopped;
        }
    }
    let Ok(len) = u32::try_from(buf.len()) else {
        return ReadStatus::Error;
    };

    unsafe { ResetEvent(io_event) };
    let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
    ov.hEvent = io_event;

    let ok = unsafe { ReadFile(h, buf.as_mut_ptr(), len, ptr::null_mut(), &mut ov) };
    let mut bytes: u32 = 0;
    if ok != 0 {
        return if unsafe { GetOverlappedResult(h, &ov, &mut bytes, 0) } != 0 {
            ReadStatus::Bytes(bytes as usize)
        } else {
            ReadStatus::Error
        };
    }
    if unsafe { GetLastError() } != ERROR_IO_PENDING {
        return ReadStatus::Error;
    }

    let wait = match stop_event {
        Some(stop) => {
            let handles = [io_event, stop];
            unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout_ms) }
        }
        None => unsafe { WaitForSingleObject(io_event, timeout_ms) },
    };

    if wait == WAIT_OBJECT_0 {
        if unsafe { GetOverlappedResult(h, &ov, &mut bytes, 1) } != 0 {
            ReadStatus::Bytes(bytes as usize)
        } else {
            ReadStatus::Error
        }
    } else if stop_event.is_some() && wait == WAIT_OBJECT_0 + 1 {
        let _ = cancel_and_drain(h, &ov);
        ReadStatus::Stopped
    } else if wait == WAIT_TIMEOUT {
        match cancel_and_drain(h, &ov) {
            Ok(n) => ReadStatus::Bytes(n),
            Err(ERROR_OPERATION_ABORTED) => ReadStatus::Timeout,
            Err(_) => ReadStatus::Error,
        }
    } else {
        let _ = cancel_and_drain(h, &ov);
        ReadStatus::Error
    }
}

pub fn write_file_overlapped(h: HANDLE, buf: &[u8], io_event: HANDLE, timeout_ms: u32) -> bool {
    if !handle_usable(h) || !handle_usable(io_event) {
        return false;
    }
    let Ok(len) = u32::try_from(buf.len()) else {
        return false;
    };

    unsafe { ResetEvent(io_event) };
    let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
    ov.hEvent = io_event;

    let ok = unsafe { WriteFile(h, buf.as_ptr(), len, ptr::null_mut(), &mut ov) };
    let mut written: u32 = 0;
    if ok != 0 {
        return unsafe { GetOverlappedResult(h, &ov, &mut written, 0) } != 0;
    }
    if unsafe { GetLastError() } != ERROR_IO_PENDING {
        return false;
    }

    match unsafe { WaitForSingleObject(io_event, timeout_ms) } {
        WAIT_OBJECT_0 => unsafe { GetOverlappedResult(h, &ov, &mut written, 1) != 0 },
        WAIT_TIMEOUT => cancel_and_drain(h, &ov).is_ok(),
        _ => {
            let _ = cancel_and_drain(h, &ov);
            false
        }
    }
}

fn open_reg_key(root: HKEY, subkey_w: &[u16], access: u32) -> Option<RegKey> {
    let mut out: HKEY = ptr::null_mut();
    let rc = unsafe { RegOpenKeyExW(root, subkey_w.as_ptr(), 0, access, &mut out) };
    if rc == ERROR_SUCCESS && !out.is_null() {
        Some(RegKey(out))
    } else {
        None
    }
}

fn reg_read_dword(key: HKEY, value_name: &str) -> Option<u32> {
    let val_w = to_wide(value_name);
    let mut ty: u32 = 0;
    let mut buf = [0u8; 4];
    let mut len = 4u32;
    let rc = unsafe {
        RegQueryValueExW(
            key,
            val_w.as_ptr(),
            ptr::null(),
            &mut ty,
            buf.as_mut_ptr(),
            &mut len,
        )
    };
    if rc == ERROR_SUCCESS && ty == REG_DWORD && len == 4 {
        Some(u32::from_ne_bytes(buf))
    } else {
        None
    }
}

fn reg_read_dword_at(root: HKEY, subkey: &str, value_name: &str) -> Option<u32> {
    let subkey_w = to_wide(subkey);
    let key = open_reg_key(root, &subkey_w, KEY_READ)?;
    reg_read_dword(key.0, value_name)
}

fn reg_read_sz(key: HKEY, value_name: &str) -> Option<String> {
    let val_w = to_wide(value_name);
    let mut ty: u32 = 0;
    let mut bytes: u32 = 0;
    let rc = unsafe {
        RegQueryValueExW(
            key,
            val_w.as_ptr(),
            ptr::null(),
            &mut ty,
            ptr::null_mut(),
            &mut bytes,
        )
    };
    if rc != ERROR_SUCCESS || (ty != REG_SZ && ty != REG_EXPAND_SZ) || bytes == 0 {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    let mut read_bytes = (buf.len() * 2) as u32;
    let rc = unsafe {
        RegQueryValueExW(
            key,
            val_w.as_ptr(),
            ptr::null(),
            &mut ty,
            buf.as_mut_ptr().cast::<u8>(),
            &mut read_bytes,
        )
    };
    if rc != ERROR_SUCCESS || (ty != REG_SZ && ty != REG_EXPAND_SZ) {
        return None;
    }
    let units = (read_bytes as usize / 2).min(buf.len());
    Some(from_wide(&buf[..units]))
}

pub fn is_light_theme() -> bool {
    reg_read_dword_at(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "SystemUsesLightTheme",
    ) == Some(1)
}

fn pin_to_taskbar_in(root_hkey: HKEY, subkey: &str, exe_suffix: &str) -> bool {
    if exe_suffix.is_empty() {
        return false;
    }
    let root_w = to_wide(subkey);
    let Some(root) = open_reg_key(root_hkey, &root_w, KEY_READ) else {
        return false;
    };
    let suffix_lower = exe_suffix.to_lowercase();
    let promoted_w = to_wide("IsPromoted");
    let one = 1u32.to_ne_bytes();

    let mut matched = 0u32;
    let mut promoted = 0u32;
    let mut index = 0u32;
    let mut name_buf = [0u16; 256];

    loop {
        let mut name_len = name_buf.len() as u32;
        let rc = unsafe {
            RegEnumKeyExW(
                root.0,
                index,
                name_buf.as_mut_ptr(),
                &mut name_len,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        index += 1;
        if rc == ERROR_NO_MORE_ITEMS {
            break;
        }
        if rc == ERROR_MORE_DATA {
            continue;
        }
        if rc != ERROR_SUCCESS {
            break;
        }
        if (name_len as usize) >= name_buf.len() {
            continue;
        }

        let Some(child) = open_reg_key(root.0, &name_buf[..=name_len as usize], KEY_READ) else {
            continue;
        };
        let Some(exec_path) = reg_read_sz(child.0, "ExecutablePath") else {
            continue;
        };
        if !exec_path.to_lowercase().ends_with(&suffix_lower) {
            continue;
        }

        matched += 1;
        if reg_read_dword(child.0, "IsPromoted") == Some(1) {
            promoted += 1;
        } else if let Some(writable) =
            open_reg_key(root.0, &name_buf[..=name_len as usize], KEY_SET_VALUE)
        {
            let rc = unsafe {
                RegSetValueExW(
                    writable.0,
                    promoted_w.as_ptr(),
                    0,
                    REG_DWORD,
                    one.as_ptr(),
                    4,
                )
            };
            if rc == ERROR_SUCCESS {
                promoted += 1;
            }
        }
    }

    matched > 0 && promoted == matched
}

pub fn pin_to_taskbar(exe_suffix: &str) -> bool {
    pin_to_taskbar_in(
        HKEY_CURRENT_USER,
        r"Control Panel\NotifyIconSettings",
        exe_suffix,
    )
}

fn acquire_named_mutex(name: &str, retry_ms: u32) -> Option<Handle> {
    let name_w = to_wide(name);
    let deadline = Instant::now() + Duration::from_millis(u64::from(retry_ms));
    loop {
        let h = unsafe { CreateMutexW(ptr::null(), 0, name_w.as_ptr()) };
        let err = unsafe { GetLastError() };
        let handle = Handle(h);
        if !handle.is_valid() {
            return None;
        }
        if err != ERROR_ALREADY_EXISTS {
            return Some(handle);
        }
        drop(handle);

        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        let rem = deadline.saturating_duration_since(now);
        std::thread::sleep(rem.min(Duration::from_millis(50)));
    }
}

pub fn acquire_single_instance(retry_ms: u32) -> Option<Handle> {
    acquire_named_mutex(r"Local\WirelessTaskBar_SingleInstance", retry_ms)
}

pub fn cleanup_old_exe(current_exe: &Path) {
    let old_path = old_exe_path(current_exe);
    if !old_path.exists() {
        return;
    }

    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        match std::fs::remove_file(&old_path) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => {
                let now = Instant::now();
                if now >= deadline {
                    return;
                }
                let rem = deadline.saturating_duration_since(now);
                std::thread::sleep(rem.min(Duration::from_millis(50)));
            }
        }
    }
}

pub fn spawn_exe(exe: &Path, args: &str) -> bool {
    let exe_w = os_to_wide(exe.as_os_str());
    let mut cmd: Vec<u16> = Vec::with_capacity(exe_w.len() + args.len() + 4);
    cmd.push(b'"' as u16);
    cmd.extend(exe.as_os_str().encode_wide());
    cmd.push(b'"' as u16);
    let trimmed = args.trim();
    if !trimmed.is_empty() {
        cmd.push(b' ' as u16);
        cmd.extend(trimmed.encode_utf16());
    }
    cmd.push(0);

    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

    let ok = unsafe {
        CreateProcessW(
            exe_w.as_ptr(),
            cmd.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            0,
            ptr::null(),
            ptr::null(),
            &si,
            &mut pi,
        )
    };
    if ok != 0 {
        let _thread = Handle(pi.hThread);
        let _process = Handle(pi.hProcess);
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows_sys::Win32::Devices::HumanInterfaceDevice::HIDP_VALUE_CAPS;
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
    use windows_sys::Win32::System::Registry::{
        KEY_WRITE, REG_OPTION_NON_VOLATILE, RegCreateKeyExW, RegDeleteTreeW,
    };
    use windows_sys::Win32::System::Threading::INFINITE;
    use windows_sys::core::{GUID, PCWSTR};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateNamedPipeW(
            lpname: PCWSTR,
            dwopenmode: u32,
            dwpipemode: u32,
            nmaxinstances: u32,
            noutbuffersize: u32,
            ninbuffersize: u32,
            ndefaulttimeout: u32,
            lpsecurityattributes: *const core::ffi::c_void,
        ) -> HANDLE;
    }

    static NEXT_TEST_ID: AtomicU32 = AtomicU32::new(1);

    fn unique_id() -> u32 {
        NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed)
    }

    #[test]
    fn hidp_value_caps_is_72_bytes() {
        assert_eq!(size_of::<HIDP_VALUE_CAPS>(), 72);
    }

    #[test]
    fn multi_sz_and_wide_roundtrip() {
        let wide = to_wide("WH-1000XM4");
        assert_eq!(*wide.last().unwrap(), 0);
        assert_eq!(from_wide(&wide), "WH-1000XM4");
        assert_eq!(from_wide(&[0x0041, 0, 0x0042]), "A");

        let multi: Vec<u16> = "one\0two\0\0".encode_utf16().collect();
        assert_eq!(split_multi_sz(&multi), vec!["one", "two"]);

        let empty: Vec<u16> = "\0\0".encode_utf16().collect();
        assert!(split_multi_sz(&empty).is_empty());
        assert!(split_multi_sz(&[]).is_empty());
    }

    #[test]
    fn hid_paths_and_device_ids_succeed_on_windows() {
        let ids = device_ids(None).expect("device_ids");
        assert!(!ids.is_empty());
        assert!(device_ids(Some("{E0CBF06C-CD8B-4647-BB8A-263B43F0F974}")).is_some());
        for p in hid_paths() {
            assert!(p.starts_with(r"\\?\"), "unexpected hid path: {p}");
        }
    }

    #[test]
    fn hid_caps_and_product_string_handle_invalid_and_live_handles() {
        assert!(hid_caps(ptr::null_mut()).is_none());
        assert_eq!(hid_product_string(ptr::null_mut(), "fallback"), "fallback");

        for p in hid_paths() {
            if let Some(h) = open_hid(&p, 0, false) {
                if let Some(caps) = hid_caps(h.0) {
                    assert!(
                        caps.InputReportByteLength > 0
                            || caps.OutputReportByteLength > 0
                            || caps.FeatureReportByteLength > 0
                    );
                    let s = hid_product_string(h.0, "fallback");
                    assert!(!s.is_empty());
                    break;
                }
            }
        }
    }

    #[test]
    fn locate_devnode_and_devnode_prop_read_present_device() {
        assert!(locate_devnode(r"INVALID\DOES_NOT_EXIST\0").is_none());

        let ids = device_ids(None).expect("device_ids");
        let name_key = DEVPROPKEY {
            fmtid: GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac),
            pid: 10,
        };
        let found_name = ids
            .iter()
            .filter_map(|id| locate_devnode(id))
            .filter_map(|dev| devnode_prop(dev, &name_key))
            .map(|bytes| {
                let wide: Vec<u16> = bytes
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                from_wide(&wide)
            })
            .find(|s| !s.is_empty());
        assert!(found_name.is_some());
    }

    #[test]
    fn handle_validity_and_events() {
        assert!(!Handle(ptr::null_mut()).is_valid());
        assert!(!Handle(INVALID_HANDLE_VALUE).is_valid());

        let ev = create_event(true).expect("create_event");
        assert!(ev.is_valid());
        set_event(ev.0);
        let wait = unsafe { WaitForSingleObject(ev.0, 0) };
        assert_eq!(wait, WAIT_OBJECT_0);
    }

    #[test]
    fn overlapped_pipe_io_handles_data_timeout_and_stop() {
        let pipe_name = format!(
            r"\\.\pipe\wtb_ov_test_{}_{}",
            std::process::id(),
            unique_id()
        );
        let pipe_w = to_wide(&pipe_name);
        const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
        let server = Handle(unsafe {
            CreateNamedPipeW(
                pipe_w.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                0,
                1,
                1024,
                1024,
                0,
                ptr::null(),
            )
        });
        assert!(server.is_valid(), "CreateNamedPipeW failed");

        let client = open_hid(&pipe_name, GENERIC_READ | GENERIC_WRITE, true)
            .expect("client connect");

        let srv_ev = create_event(true).unwrap();
        let cli_ev = create_event(true).unwrap();
        let stop_ev = Arc::new(create_event(true).unwrap());

        let mut buf = [0u8; 32];
        assert_eq!(
            read_file_overlapped(server.0, &mut buf, srv_ev.0, Some(stop_ev.0), 40),
            ReadStatus::Timeout
        );

        assert!(write_file_overlapped(client.0, b"ping", cli_ev.0, 1000));
        assert_eq!(
            read_file_overlapped(server.0, &mut buf, srv_ev.0, Some(stop_ev.0), 1000),
            ReadStatus::Bytes(4)
        );
        assert_eq!(&buf[..4], b"ping");

        let stop_clone = Arc::clone(&stop_ev);
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            set_event(stop_clone.0);
        });
        assert_eq!(
            read_file_overlapped(server.0, &mut buf, srv_ev.0, Some(stop_ev.0), INFINITE),
            ReadStatus::Stopped
        );
        stopper.join().unwrap();
    }

    #[test]
    fn named_mutex_blocks_duplicate_until_released() {
        let name = format!(
            r"Local\WirelessTaskBar_Test_{}_{}",
            std::process::id(),
            unique_id()
        );
        let first = acquire_named_mutex(&name, 0).expect("first acquire");
        assert!(acquire_named_mutex(&name, 60).is_none());

        let name_clone = name.clone();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            drop(first);
        });
        let second = acquire_named_mutex(&name_clone, 1000);
        releaser.join().unwrap();
        assert!(second.is_some());
    }

    #[test]
    fn cleanup_old_exe_removes_dot_old_only() {
        let dir = std::env::temp_dir().join(format!(
            "wtb_cleanup_test_{}_{}",
            std::process::id(),
            unique_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("WirelessTaskBar.exe");
        let dot_old = dir.join("WirelessTaskBar.exe.old");
        let wrong_old = dir.join("WirelessTaskBar.old");
        std::fs::write(&exe, b"cur").unwrap();
        std::fs::write(&dot_old, b"old").unwrap();
        std::fs::write(&wrong_old, b"keep").unwrap();

        cleanup_old_exe(&exe);

        assert!(exe.exists());
        assert!(!dot_old.exists());
        assert!(wrong_old.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spawn_exe_validates_target_existence() {
        assert!(!spawn_exe(
            Path::new(r"C:\nonexistent_wtb_dir_12345\missing.exe"),
            "--updated"
        ));
        let cmd = PathBuf::from(r"C:\Windows\System32\cmd.exe");
        if cmd.exists() {
            assert!(spawn_exe(&cmd, "/c exit 0"));
        }
    }

    #[test]
    fn registry_theme_and_pin_to_taskbar_in_subtree() {
        let subkey = format!(
            r"Software\WirelessTaskBar_Test_{}_{}",
            std::process::id(),
            unique_id()
        );
        let subkey_w = to_wide(&subkey);
        unsafe {
            RegDeleteTreeW(HKEY_CURRENT_USER, subkey_w.as_ptr());
        }

        let create_entry = |child: &str, exec_path: &str, promoted: Option<u32>| {
            let full = to_wide(&format!(r"{subkey}\{child}"));
            let mut hk: HKEY = ptr::null_mut();
            let mut disp: u32 = 0;
            let rc = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    full.as_ptr(),
                    0,
                    ptr::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_WRITE,
                    ptr::null(),
                    &mut hk,
                    &mut disp,
                )
            };
            assert_eq!(rc, 0);
            let exec_w = to_wide(exec_path);
            let exec_name = to_wide("ExecutablePath");
            let rc = unsafe {
                RegSetValueExW(
                    hk,
                    exec_name.as_ptr(),
                    0,
                    REG_SZ,
                    exec_w.as_ptr().cast::<u8>(),
                    (exec_w.len() * 2) as u32,
                )
            };
            assert_eq!(rc, 0);
            if let Some(val) = promoted {
                let prom_name = to_wide("IsPromoted");
                let bytes = val.to_ne_bytes();
                let rc = unsafe {
                    RegSetValueExW(hk, prom_name.as_ptr(), 0, REG_DWORD, bytes.as_ptr(), 4)
                };
                assert_eq!(rc, 0);
            }
            unsafe { RegCloseKey(hk) };
        };

        let read_promoted = |child: &str| -> Option<u32> {
            reg_read_dword_at(HKEY_CURRENT_USER, &format!(r"{subkey}\{child}"), "IsPromoted")
        };

        assert!(!pin_to_taskbar_in(
            HKEY_CURRENT_USER,
            &format!(r"{subkey}\missing"),
            r"\WirelessTaskBar.exe"
        ));

        create_entry("other", r"C:\Other\app.exe", Some(0));
        create_entry("wtb_unpromoted", r"C:\Dir\WIRELESSTASKBAR.EXE", None);
        create_entry("wtb_zero", r"C:\Old\WirelessTaskBar.exe", Some(0));
        create_entry("wtb_done", r"D:\Tools\WirelessTaskBar.exe", Some(1));

        assert!(!pin_to_taskbar_in(
            HKEY_CURRENT_USER,
            &subkey,
            r"\DoesNotMatch.exe"
        ));
        assert!(!pin_to_taskbar_in(HKEY_CURRENT_USER, &subkey, ""));

        assert!(pin_to_taskbar_in(
            HKEY_CURRENT_USER,
            &subkey,
            r"\WirelessTaskBar.exe"
        ));
        assert_eq!(read_promoted("other"), Some(0));
        assert_eq!(read_promoted("wtb_unpromoted"), Some(1));
        assert_eq!(read_promoted("wtb_zero"), Some(1));
        assert_eq!(read_promoted("wtb_done"), Some(1));

        assert_eq!(
            reg_read_dword_at(HKEY_CURRENT_USER, &format!(r"{subkey}\missing"), "IsPromoted"),
            None
        );
        let _ = is_light_theme();

        unsafe {
            RegDeleteTreeW(HKEY_CURRENT_USER, subkey_w.as_ptr());
        }
    }
}
