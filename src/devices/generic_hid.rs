// Any other USB HID device that exposes the standard Battery Strength value (usage page 0x06, usage 0x20) in a feature or input report.
// Attack Shark, Aula, Logitech and Razer (1D57, 3554, 046D, 1532) have their own readers and are skipped here.
// shortcut: untested on real hardware with this usage; charging is never reported because the usage has no such flag.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HIDP_CAPS, HIDP_REPORT_TYPE, HIDP_STATUS_SUCCESS, HIDP_VALUE_CAPS, HidD_FreePreparsedData,
    HidD_GetFeature, HidD_GetInputReport, HidD_GetPreparsedData, HidP_Feature, HidP_GetCaps,
    HidP_GetUsageValue, HidP_GetValueCaps, HidP_Input, PHIDP_PREPARSED_DATA,
};
use windows_sys::Win32::Foundation::HANDLE;

use crate::state::{DeviceKind, ReadingStore};
use crate::win32;

const VENDOR_VIDS: [&str; 4] = ["1d57", "3554", "046d", "1532"];
const HID_FRESH: Duration = Duration::from_secs(180);

struct Preparsed(PHIDP_PREPARSED_DATA);

impl Preparsed {
    fn from_handle(h: HANDLE) -> Option<Self> {
        let mut pp: PHIDP_PREPARSED_DATA = 0;
        if unsafe { HidD_GetPreparsedData(h, &mut pp) } != 0 && pp != 0 {
            Some(Self(pp))
        } else {
            None
        }
    }

    fn caps(&self) -> Option<HIDP_CAPS> {
        let mut caps: HIDP_CAPS = unsafe { std::mem::zeroed() };
        if unsafe { HidP_GetCaps(self.0, &mut caps) } == HIDP_STATUS_SUCCESS {
            Some(caps)
        } else {
            None
        }
    }

    fn value_caps(&self, report_type: HIDP_REPORT_TYPE, count: u16) -> Vec<HIDP_VALUE_CAPS> {
        if count == 0 {
            return Vec::new();
        }
        let mut caps: Vec<HIDP_VALUE_CAPS> = vec![unsafe { std::mem::zeroed() }; count as usize];
        let mut len = count;
        if unsafe { HidP_GetValueCaps(report_type, caps.as_mut_ptr(), &mut len, self.0) }
            == HIDP_STATUS_SUCCESS
        {
            caps.truncate(len as usize);
            caps
        } else {
            Vec::new()
        }
    }
}

impl Drop for Preparsed {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                HidD_FreePreparsedData(self.0);
            }
        }
    }
}

pub fn usb_vid(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    if bytes.len() < 16 || !bytes[..12].eq_ignore_ascii_case(br"\\?\hid#vid_") {
        return None;
    }
    let vid = path.get(12..16)?;
    if !vid.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Some(vid.to_ascii_lowercase())
}

pub fn usb_ids(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    if bytes.len() < 25
        || !bytes[..12].eq_ignore_ascii_case(br"\\?\hid#vid_")
        || !bytes[16..21].eq_ignore_ascii_case(br"&pid_")
    {
        return None;
    }
    let vid = path.get(12..16)?;
    let pid = path.get(21..25)?;
    if !vid.bytes().all(|b| b.is_ascii_alphanumeric())
        || !pid.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return None;
    }
    path.get(8..25).map(|s| s.to_ascii_lowercase())
}

pub fn path_base(path: &str) -> String {
    let lower = path.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut out = String::with_capacity(lower.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"&col") {
            let mut j = i + 4;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 4 {
                i = j;
                continue;
            }
        }
        let ch = lower[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn is_hid_battery(c: &HIDP_VALUE_CAPS) -> bool {
    if c.UsagePage != 6 || c.LogicalMax <= c.LogicalMin {
        return false;
    }
    unsafe {
        if c.IsRange != 0 {
            c.Anonymous.Range.UsageMin <= 0x20 && 0x20 <= c.Anonymous.Range.UsageMax
        } else {
            c.Anonymous.NotRange.Usage == 0x20
        }
    }
}

pub fn hid_percent(value: u32, min: i32, max: i32) -> u8 {
    if max <= min {
        return 0;
    }
    let num = (i64::from(value) - i64::from(min)) * 100;
    let den = i64::from(max) - i64::from(min);
    (num / den).clamp(0, 100) as u8
}

fn has_battery_cap(path: &str) -> bool {
    let Some(h) = win32::open_hid(path, 0, false) else {
        return false;
    };
    let Some(pp) = Preparsed::from_handle(h.0) else {
        return false;
    };
    let Some(caps) = pp.caps() else {
        return false;
    };
    let has_in = |report_type, count, len: u16| -> bool {
        len > 0
            && pp
                .value_caps(report_type, count)
                .iter()
                .any(is_hid_battery)
    };
    has_in(
        HidP_Feature,
        caps.NumberFeatureValueCaps,
        caps.FeatureReportByteLength,
    ) || has_in(
        HidP_Input,
        caps.NumberInputValueCaps,
        caps.InputReportByteLength,
    )
}

fn read_hid_battery(h: HANDLE) -> Option<u8> {
    let pp = Preparsed::from_handle(h)?;
    let caps = pp.caps()?;
    let attempts = [
        (
            HidP_Feature,
            caps.NumberFeatureValueCaps,
            caps.FeatureReportByteLength as usize,
        ),
        (
            HidP_Input,
            caps.NumberInputValueCaps,
            caps.InputReportByteLength as usize,
        ),
    ];
    for (report_type, count, len) in attempts {
        if count == 0 || len == 0 {
            continue;
        }
        for c in pp.value_caps(report_type, count) {
            if !is_hid_battery(&c) {
                continue;
            }
            let mut buf = vec![0u8; len];
            buf[0] = c.ReportID;
            let got = if report_type == HidP_Feature {
                unsafe { HidD_GetFeature(h, buf.as_mut_ptr().cast(), len as u32) != 0 }
            } else {
                unsafe { HidD_GetInputReport(h, buf.as_mut_ptr().cast(), len as u32) != 0 }
            };
            if !got {
                continue;
            }
            let mut value = 0u32;
            let status = unsafe {
                HidP_GetUsageValue(
                    report_type,
                    6,
                    c.LinkCollection,
                    0x20,
                    &mut value,
                    pp.0,
                    buf.as_ptr(),
                    len as u32,
                )
            };
            if status == HIDP_STATUS_SUCCESS {
                return Some(hid_percent(value, c.LogicalMin, c.LogicalMax));
            }
        }
    }
    None
}

#[derive(Default)]
pub struct GenericHidCache {
    inspected: HashSet<String>,
    matching: Vec<String>,
}

impl GenericHidCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn matching_paths(&self) -> &[String] {
        &self.matching
    }

    #[cfg(test)]
    pub(crate) fn insert_matching_for_test(&mut self, path: &str) {
        self.inspected.insert(path.to_string());
        self.matching.push(path.to_string());
    }

    pub fn reconcile(&mut self, paths: &[String], store: &ReadingStore, notify: &dyn Fn()) {
        let candidates: HashSet<&str> = paths
            .iter()
            .filter(|p| {
                usb_vid(p).is_some_and(|v| !VENDOR_VIDS.contains(&v.as_str()))
            })
            .map(String::as_str)
            .collect();

        self.inspected.retain(|p| candidates.contains(p.as_str()));
        self.matching.retain(|p| candidates.contains(p.as_str()));

        for path in paths {
            if !candidates.contains(path.as_str()) || self.inspected.contains(path) {
                continue;
            }
            self.inspected.insert(path.clone());
            if has_battery_cap(path) {
                self.matching.push(path.clone());
            }
        }
        self.matching.sort();

        let live_keys: HashSet<String> = self
            .matching
            .iter()
            .map(|p| format!("hid:{}", path_base(p)))
            .collect();
        if store.retain_prefix("hid:", |k| live_keys.contains(k)) {
            notify();
        }
    }

    pub fn poll(&self, store: &ReadingStore, notify: &dyn Fn()) {
        for path in &self.matching {
            let Some(h) = win32::open_hid(path, 0, false) else {
                continue;
            };
            let Some(pct) = read_hid_battery(h.0) else {
                continue;
            };
            let key = format!("hid:{}", path_base(path));
            let name = win32::hid_product_string(h.0, "HID device");
            if store.report(
                &key,
                name,
                DeviceKind::Device,
                pct,
                false,
                HID_FRESH,
                Instant::now(),
            ) {
                notify();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{DeviceKind, ReadingStore};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Devices::HumanInterfaceDevice::HIDP_VALUE_CAPS;

    #[test]
    fn hid_percent_matches_csharp_selftest() {
        assert_eq!(hid_percent(50, 0, 100), 50);
        assert_eq!(hid_percent(200, 0, 255), 78);
        assert_eq!(hid_percent(300, 0, 100), 100);
        assert_eq!(hid_percent(0, 1, 5), 0);
        assert_eq!(hid_percent(50, 10, 10), 0);
    }

    #[test]
    fn path_base_and_usb_id_parsing_handle_mixed_case_and_non_usb() {
        assert_eq!(
            path_base(r"\\?\hid#vid_046d&pid_c52b&mi_02&col02#8&1#{x}"),
            r"\\?\hid#vid_046d&pid_c52b&mi_02#8&1#{x}"
        );

        // Review Focus #2: non-USB, short/malformed, and uppercase HID paths
        assert_eq!(
            usb_vid(r"\\?\HID#VID_046D&PID_C52B&COL02#8&1#{x}").as_deref(),
            Some("046d")
        );
        assert_eq!(
            usb_vid(r"\\?\hid#{00001812-0000-1000-8000-00805f9b34fb}"),
            None
        );
        assert_eq!(usb_vid("short"), None);
        assert_eq!(usb_vid(r"\\?\hid#vid_12"), None);
        assert_eq!(usb_ids("short"), None);
        assert_eq!(
            usb_ids(r"\\?\hid#{00001812-0000-1000-8000-00805f9b34fb}"),
            None
        );
        assert_eq!(
            usb_ids(r"\\?\HID#VID_1532&PID_00AB&MI_01#7&1#{x}").as_deref(),
            Some("vid_1532&pid_00ab")
        );

        let upper_base = path_base(r"\\?\HID#VID_046D&COL02#x");
        assert!(!upper_base.to_ascii_lowercase().contains("&col02"));
        assert_eq!(upper_base, path_base(r"\\?\hid#vid_046d&col02#x"));
        assert_eq!(upper_base, r"\\?\hid#vid_046d#x");
        // Ensure "&color" (without digits) is preserved
        assert_eq!(
            path_base(r"\\?\hid#vid_046d&color#x"),
            r"\\?\hid#vid_046d&color#x"
        );
    }

    #[test]
    fn is_hid_battery_checks_usage_page_range_and_bounds() {
        let mut cap: HIDP_VALUE_CAPS = unsafe { std::mem::zeroed() };
        cap.UsagePage = 6;
        cap.LogicalMin = 0;
        cap.LogicalMax = 100;
        cap.IsRange = 0;
        cap.Anonymous.NotRange.Usage = 0x20;
        assert!(is_hid_battery(&cap));

        cap.Anonymous.NotRange.Usage = 0x21;
        assert!(!is_hid_battery(&cap));

        cap.IsRange = 1;
        cap.Anonymous.Range.UsageMin = 0x10;
        cap.Anonymous.Range.UsageMax = 0x30;
        assert!(is_hid_battery(&cap));

        cap.LogicalMax = 0;
        assert!(!is_hid_battery(&cap));

        cap.LogicalMax = 100;
        cap.UsagePage = 1;
        assert!(!is_hid_battery(&cap));
    }

    #[test]
    fn generic_hid_cache_reconcile_forgets_vanished_entries() {
        let store = ReadingStore::new();
        let now = Instant::now();
        store.report(
            r"hid:\\?\hid#vid_1234&pid_5678#1#{x}",
            "Generic".into(),
            DeviceKind::Device,
            55,
            false,
            Duration::from_secs(180),
            now,
        );
        let mut cache = GenericHidCache::new();
        cache.insert_matching_for_test(r"\\?\hid#vid_1234&pid_5678&col02#1#{x}");

        let notified = AtomicBool::new(false);
        cache.reconcile(&[], &store, &|| {
            notified.store(true, Ordering::Relaxed);
        });
        assert!(notified.load(Ordering::Relaxed));
        let (items, _) = store.snapshot(now);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].0, "none");
    }
}
