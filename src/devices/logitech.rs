// Logitech HID++ 2.0 over USB (VID 046D): direct devices (0xFF) and Unifying/Bolt/Lightspeed receiver slots (1..6).
// shortcut: untested on real Logitech hardware.

use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE};

use crate::devices::generic_hid::{path_base, usb_vid};
use crate::state::{DeviceKind, ReadingStore};
use crate::win32::{self, ReadStatus};

const LOGI_FRESH: Duration = Duration::from_secs(180);

const LI_ION: [(u16, u8); 12] = [
    (4186, 100),
    (4067, 90),
    (3989, 80),
    (3922, 70),
    (3859, 60),
    (3811, 50),
    (3778, 40),
    (3751, 30),
    (3717, 20),
    (3671, 10),
    (3646, 5),
    (3579, 2),
];

enum AskErr {
    Stopped,
    Io,
}

struct LogiConn {
    reader: win32::Handle,
    writer: win32::Handle,
    read_ev: win32::Handle,
    write_ev: win32::Handle,
    stop: Option<HANDLE>,
    in_len: usize,
}

impl LogiConn {
    fn ask(&self, idx: u8, feature: u8, func: u8, args: &[u8]) -> Result<Option<Vec<u8>>, AskErr> {
        if super::is_stopped(self.stop) {
            return Err(AskErr::Stopped);
        }
        let mut req = [0u8; 20];
        req[0] = 0x11;
        req[1] = idx;
        req[2] = feature;
        req[3] = (func << 4) | 0x0D;
        let copy_len = args.len().min(16);
        req[4..4 + copy_len].copy_from_slice(&args[..copy_len]);
        if !win32::write_file_overlapped(self.writer.0, &req, self.write_ev.0, 1000) {
            return Err(AskErr::Io);
        }

        let deadline = Instant::now() + Duration::from_secs(1);
        let mut buf = vec![0u8; self.in_len];
        loop {
            let rem_ms = deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .min(u32::MAX as u128) as u32;
            if rem_ms == 0 {
                return Ok(None);
            }
            match win32::read_file_overlapped(
                self.reader.0,
                &mut buf,
                self.read_ev.0,
                self.stop,
                rem_ms,
            ) {
                ReadStatus::Bytes(n) => {
                    let r = &buf[..n];
                    if is_logi_reply(r, &req) {
                        return Ok(Some(r.to_vec()));
                    }
                    if r.len() >= 7 && r[0] == 0x11 && r[1] == idx && r[2] == 0xFF && r[3] == req[2]
                    {
                        return Ok(None);
                    }
                }
                ReadStatus::Timeout => return Ok(None),
                ReadStatus::Stopped => return Err(AskErr::Stopped),
                ReadStatus::Error => return Err(AskErr::Io),
            }
        }
    }

    fn feature(&self, idx: u8, id: u16) -> Result<u8, AskErr> {
        Ok(self
            .ask(idx, 0, 0, &[(id >> 8) as u8, id as u8])?
            .map_or(0, |r| r[4]))
    }

    fn ping(&self, idx: u8) -> Result<bool, AskErr> {
        Ok(self
            .ask(idx, 0, 1, &[0, 0, 0x5A])?
            .is_some_and(|r| r[4] >= 2))
    }

    fn read_device(
        &self,
        path: &str,
        idx: u8,
        store: &ReadingStore,
        notify: &dyn Fn(),
    ) -> Result<bool, AskErr> {
        let mut battery = None;
        for id in [0x1004u16, 0x1000, 0x1001] {
            let fi = self.feature(idx, id)?;
            if fi != 0 {
                let fn_id = u8::from(id == 0x1004);
                battery = self
                    .ask(idx, fi, fn_id, &[])?
                    .and_then(|r| parse_logi_battery(id, &r));
                break;
            }
        }
        let Some((percent, charging)) = battery else {
            return Ok(false);
        };

        let mut name = "Logitech device".to_string();
        let mut kind = DeviceKind::Device;
        let ni = self.feature(idx, 0x0005)?;
        if ni != 0 {
            if let Some(len_r) = self.ask(idx, ni, 0, &[])? {
                let total = len_r[4] as usize;
                let mut raw = Vec::with_capacity(total);
                let mut i = 0usize;
                while i < total {
                    let Some(part) = self.ask(idx, ni, 1, &[i as u8])? else {
                        break;
                    };
                    let take = (total - i).min(16).min(part.len().saturating_sub(4));
                    raw.extend_from_slice(&part[4..4 + take]);
                    i += 16;
                }
                let decoded = String::from_utf8_lossy(&raw);
                let trimmed = decoded.trim_end_matches('\0');
                if !trimmed.is_empty() {
                    name = trimmed.to_string();
                }
            }
            if let Some(type_r) = self.ask(idx, ni, 2, &[])? {
                kind = logi_kind(type_r[4]);
            }
        }

        let key = format!("logi:{}:{idx}", path_base(path));
        if store.report(
            &key,
            name,
            kind,
            percent,
            charging,
            LOGI_FRESH,
            Instant::now(),
        ) {
            notify();
        }
        Ok(true)
    }
}

pub fn is_logi_reply(r: &[u8], req: &[u8]) -> bool {
    r.len() >= 7 && req.len() >= 4 && r[0] == 0x11 && r[1] == req[1] && r[2] == req[2] && r[3] == req[3]
}

pub fn parse_logi_battery(feature: u16, r: &[u8]) -> Option<(u8, bool)> {
    if r.len() < 7 {
        return None;
    }
    match feature {
        0x1004 => {
            let pct = if r[4] != 0 {
                r[4].min(100)
            } else {
                match r[5] {
                    8 => 100,
                    4 => 50,
                    2 => 20,
                    _ => 5,
                }
            };
            Some((pct, (1..=3).contains(&r[6])))
        }
        0x1000 => Some((r[4].min(100), (1..=4).contains(&r[6]))),
        0x1001 => {
            let mv = u16::from_be_bytes([r[4], r[5]]);
            Some((logi_voltage(mv), (r[6] & 0x80) != 0))
        }
        _ => None,
    }
}

pub fn logi_voltage(mv: u16) -> u8 {
    LI_ION
        .iter()
        .find(|&&(thresh, _)| mv >= thresh)
        .map_or(0, |&(_, pct)| pct)
}

pub fn logi_kind(kind_byte: u8) -> DeviceKind {
    match kind_byte {
        0 => DeviceKind::Keyboard,
        3 | 4 | 5 => DeviceKind::Mouse,
        8 => DeviceKind::Headset,
        _ => DeviceKind::Device,
    }
}

pub(crate) fn forget_gone(live_paths: &[String], store: &ReadingStore, notify: &dyn Fn()) {
    let live_prefixes: Vec<String> = live_paths
        .iter()
        .filter(|p| usb_vid(p).as_deref() == Some("046d"))
        .map(|p| format!("logi:{}:", path_base(p)))
        .collect();
    super::forget_prefix_not_in(
        store,
        "logi:",
        |k| live_prefixes.iter().any(|prefix| k.starts_with(prefix)),
        notify,
    );
}

pub fn poll_logi(paths: &[String], stop: HANDLE, store: &ReadingStore, notify: &dyn Fn()) {
    let stop_ev = super::stop_opt(stop);
    for path in paths {
        if usb_vid(path).as_deref() != Some("046d") {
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
        if caps.UsagePage != 0xFF00
            || caps.Usage != 2
            || caps.OutputReportByteLength != 20
            || caps.InputReportByteLength < 20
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
        let conn = LogiConn {
            reader,
            writer,
            read_ev,
            write_ev,
            stop: stop_ev,
            in_len: caps.InputReportByteLength as usize,
        };
        let res = (|| -> Result<(), AskErr> {
            if !(conn.ping(0xFF)? && conn.read_device(path, 0xFF, store, notify)?) {
                for idx in 1..=6u8 {
                    if conn.ping(idx)? {
                        let _ = conn.read_device(path, idx, store, notify)?;
                    }
                }
            }
            Ok(())
        })();
        if let Err(AskErr::Stopped) = res {
            return;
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

    #[test]
    fn logitech_parsers_match_csharp_selftest() {
        assert_eq!(
            parse_logi_battery(0x1004, &[0x11, 0xFF, 5, 0x1D, 73, 0, 1]),
            Some((73, true))
        );
        assert_eq!(
            parse_logi_battery(0x1004, &[0x11, 0xFF, 5, 0x1D, 0, 4, 0]),
            Some((50, false))
        );
        assert_eq!(
            parse_logi_battery(0x1000, &[0x11, 0xFF, 5, 0x0D, 40, 0, 4]),
            Some((40, true))
        );
        assert_eq!(
            parse_logi_battery(0x1001, &[0x11, 0xFF, 5, 0x0D, 0x10, 0x68, 0x80]),
            Some((100, true))
        );
        assert_eq!(parse_logi_battery(0x1004, &[0x11, 0xFF]), None);

        assert_eq!(logi_voltage(4200), 100);
        assert_eq!(logi_voltage(3400), 0);

        assert_eq!(logi_kind(0), DeviceKind::Keyboard);
        assert_eq!(logi_kind(4), DeviceKind::Mouse);
        assert_eq!(logi_kind(8), DeviceKind::Headset);
        assert_eq!(logi_kind(1), DeviceKind::Device);

        assert!(is_logi_reply(
            &[0x11, 0xFF, 5, 0x1D, 1, 0, 0],
            &[0x11, 0xFF, 5, 0x1D]
        ));
        assert!(!is_logi_reply(
            &[0x11, 0x01, 5, 0x1D, 1, 0, 0],
            &[0x11, 0xFF, 5, 0x1D]
        ));
    }

    #[test]
    fn poll_logi_forgets_departed_receivers_and_keeps_present_ones() {
        let store = ReadingStore::new();
        let now = Instant::now();
        store.report(
            r"logi:\\?\hid#vid_046d&pid_c52b#1#{x}:1",
            "MX Master".into(),
            DeviceKind::Mouse,
            70,
            false,
            LOGI_FRESH,
            now,
        );
        store.report(
            r"logi:\\?\hid#vid_046d&pid_c548#2#{x}:255",
            "G Pro".into(),
            DeviceKind::Mouse,
            90,
            false,
            LOGI_FRESH,
            now,
        );

        let notified = std::sync::atomic::AtomicBool::new(false);
        let live = vec![r"\\?\HID#VID_046D&PID_C52B&COL02#1#{x}".to_string()];
        forget_gone(&live, &store, &|| {
            notified.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        assert!(notified.load(std::sync::atomic::Ordering::Relaxed));
        let (items, _) = store.snapshot(now);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].0, r"logi:\\?\hid#vid_046d&pid_c52b#1#{x}:1");
    }
}
