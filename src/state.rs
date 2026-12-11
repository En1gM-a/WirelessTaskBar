use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    Device,
    Mouse,
    Keyboard,
    Headset,
    Bluetooth,
}

impl DeviceKind {
    pub fn glyph(self) -> char {
        match self {
            Self::Device => '\u{E88E}',
            Self::Mouse => '\u{E962}',
            Self::Keyboard => '\u{E765}',
            Self::Headset => '\u{E95B}',
            Self::Bluetooth => '\u{E702}',
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarColor {
    Green,
    Red,
    Blue,
    Gray,
}

impl BarColor {
    pub fn argb(self) -> u32 {
        match self {
            Self::Green => 0xFF32CD32,
            Self::Red => 0xFFFF0000,
            Self::Blue => 0xFF1E90FF,
            Self::Gray => 0xFF808080,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    pub name: String,
    pub kind: DeviceKind,
    pub percent: u8,
    pub charging: bool,
    pub seen: Instant,
    pub fresh: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IconDesc {
    pub kind: DeviceKind,
    pub percent: i32,
    pub bar: BarColor,
    pub tip: String,
}

pub fn describe(r: &Reading, now: Instant) -> IconDesc {
    if now.saturating_duration_since(r.seen) > r.fresh {
        IconDesc {
            kind: r.kind,
            percent: r.percent as i32,
            bar: BarColor::Gray,
            tip: format!("{}: asleep (last {}%)", r.name, r.percent),
        }
    } else {
        let bar = if r.charging {
            BarColor::Blue
        } else if r.percent <= 20 {
            BarColor::Red
        } else {
            BarColor::Green
        };
        let tip = if r.charging {
            format!("{}: {}%, charging", r.name, r.percent)
        } else {
            format!("{}: {}%", r.name, r.percent)
        };
        IconDesc {
            kind: r.kind,
            percent: r.percent as i32,
            bar,
            tip,
        }
    }
}

#[derive(Default)]
pub struct ReadingStore {
    inner: Mutex<HashMap<String, Reading>>,
}

impl ReadingStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn report(
        &self,
        key: &str,
        name: String,
        kind: DeviceKind,
        percent: u8,
        charging: bool,
        fresh: Duration,
        now: Instant,
    ) -> bool {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let sync = match map.get(key) {
            Some(prev) => {
                now.saturating_duration_since(prev.seen) > prev.fresh
                    || prev.name != name
                    || prev.kind != kind
                    || prev.percent != percent
                    || prev.charging != charging
            }
            None => true,
        };
        map.insert(
            key.to_string(),
            Reading {
                name,
                kind,
                percent,
                charging,
                seen: now,
                fresh,
            },
        );
        sync
    }

    pub fn forget(&self, key: &str) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key)
            .is_some()
    }

    pub fn retain_prefix(&self, prefix: &str, keep: impl Fn(&str) -> bool) -> bool {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let before = map.len();
        map.retain(|k, _| !k.starts_with(prefix) || keep(k));
        map.len() != before
    }

    pub fn replace_prefix(
        &self,
        prefix: &str,
        entries: HashMap<String, Reading>,
        now: Instant,
    ) -> bool {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut old = HashMap::new();
        map.retain(|k, v| {
            if k.starts_with(prefix) {
                old.insert(k.clone(), v.clone());
                false
            } else {
                true
            }
        });
        let mut sync = false;
        for (k, r) in entries {
            match old.remove(&k) {
                Some(prev) => {
                    if now.saturating_duration_since(prev.seen) > prev.fresh
                        || prev.name != r.name
                        || prev.kind != r.kind
                        || prev.percent != r.percent
                        || prev.charging != r.charging
                    {
                        sync = true;
                    }
                }
                None => sync = true,
            }
            map.insert(k, r);
        }
        sync || !old.is_empty()
    }

    pub fn snapshot(&self, now: Instant) -> (Vec<(String, IconDesc)>, Option<Duration>) {
        let map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if map.is_empty() {
            return (
                vec![(
                    "none".to_string(),
                    IconDesc {
                        kind: DeviceKind::Bluetooth,
                        percent: -1,
                        bar: BarColor::Gray,
                        tip: "WirelessTaskBar: no device is reporting battery".to_string(),
                    },
                )],
                None,
            );
        }
        let mut entries: Vec<(&String, &Reading)> = map.iter().collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));

        let mut next: Option<Duration> = None;
        let items = entries
            .into_iter()
            .map(|(k, r)| {
                if let Some(rem) = r.fresh.checked_sub(now.saturating_duration_since(r.seen)) {
                    next = Some(match next {
                        Some(cur) => cur.min(rem),
                        None => rem,
                    });
                }
                (k.clone(), describe(r, now))
            })
            .collect();
        (items, next)
    }
}

pub fn tray_uid(key: &str) -> u32 {
    if key == "none" {
        return 1;
    }
    let mut h: u32 = 0x811c_9dc5;
    for b in key.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    if h < 2 { h + 2 } else { h }
}

pub fn encode_utf16_z<const N: usize>(s: &str) -> [u16; N] {
    let mut buf = [0u16; N];
    if N == 0 {
        return buf;
    }
    let mut i = 0;
    for ch in s.chars() {
        let mut tmp = [0u16; 2];
        let units = ch.encode_utf16(&mut tmp);
        if i + units.len() > N - 1 {
            break;
        }
        buf[i..i + units.len()].copy_from_slice(units);
        i += units.len();
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_colors_and_stale() {
        let t0 = Instant::now();
        let fresh = Duration::from_secs(60);
        let mk = |pct, chg| Reading {
            name: "Mouse".into(),
            kind: DeviceKind::Mouse,
            percent: pct,
            charging: chg,
            seen: t0,
            fresh,
        };
        assert_eq!(describe(&mk(80, false), t0).bar, BarColor::Green);
        assert_eq!(describe(&mk(20, false), t0).bar, BarColor::Red);
        assert_eq!(describe(&mk(15, true), t0).bar, BarColor::Blue);
        assert_eq!(describe(&mk(15, true), t0).tip, "Mouse: 15%, charging");
        let stale = describe(&mk(80, false), t0 + Duration::from_secs(61));
        assert_eq!(stale.bar, BarColor::Gray);
        assert_eq!(stale.tip, "Mouse: asleep (last 80%)");
    }

    #[test]
    fn report_skips_sync_when_unchanged_but_syncs_on_stale_recovery() {
        let store = ReadingStore::new();
        let t0 = Instant::now();
        let fresh = Duration::from_secs(60);
        assert!(store.report("shark", "M".into(), DeviceKind::Mouse, 78, false, fresh, t0));
        // Same value while fresh: refreshes `seen`, no UI redraw needed
        assert!(!store.report(
            "shark",
            "M".into(),
            DeviceKind::Mouse,
            78,
            false,
            fresh,
            t0 + Duration::from_secs(2)
        ));
        // Changed percent: must redraw
        assert!(store.report(
            "shark",
            "M".into(),
            DeviceKind::Mouse,
            77,
            false,
            fresh,
            t0 + Duration::from_secs(4)
        ));
        // Same value AFTER going stale: must redraw to restore color from gray
        assert!(store.report(
            "shark",
            "M".into(),
            DeviceKind::Mouse,
            77,
            false,
            fresh,
            t0 + Duration::from_secs(70)
        ));
    }

    #[test]
    fn snapshot_fallback_and_earliest_stale_deadline() {
        let store = ReadingStore::new();
        let t0 = Instant::now();
        let (items, next) = store.snapshot(t0);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].0, "none");
        assert_eq!(items[0].1.percent, -1);
        assert_eq!(items[0].1.bar, BarColor::Gray);
        assert!(next.is_none());

        store.report(
            "a",
            "A".into(),
            DeviceKind::Mouse,
            50,
            false,
            Duration::from_secs(60),
            t0,
        );
        store.report(
            "b",
            "B".into(),
            DeviceKind::Keyboard,
            90,
            false,
            Duration::from_secs(180),
            t0,
        );
        let (items, next) = store.snapshot(t0 + Duration::from_secs(10));
        assert_eq!(items.len(), 2);
        assert_eq!(next, Some(Duration::from_secs(50)));
    }

    #[test]
    fn tray_uid_deterministic_and_non_reserved() {
        assert_eq!(tray_uid("none"), 1);
        let a = tray_uid("shark");
        let b = tray_uid("aula");
        assert_eq!(a, tray_uid("shark"));
        assert_ne!(a, b);
        assert!(a >= 2 && b >= 2);
    }

    #[test]
    fn encode_utf16_z_preserves_surrogate_boundaries_for_tray_sizes() {
        assert_eq!(encode_utf16_z::<0>("abc"), [0u16; 0]);

        // 126 ASCII chars + 1 emoji (2 UTF-16 code units = 128 > 127) must drop the whole emoji, not split it
        let s128 = format!("{}🎧", "a".repeat(126));
        let buf128 = encode_utf16_z::<128>(&s128);
        assert_eq!(buf128[126], 0);
        assert_eq!(buf128[127], 0);
        assert_eq!(String::from_utf16(&buf128[..126]).unwrap(), "a".repeat(126));

        let title_src = format!("{}🎧", "t".repeat(62));
        let title = encode_utf16_z::<64>(&title_src);
        assert_eq!(title[62], 0);
        assert_eq!(title[63], 0);
        assert_eq!(String::from_utf16(&title[..62]).unwrap(), "t".repeat(62));

        let body_src = format!("{}🔋", "b".repeat(254));
        let body = encode_utf16_z::<256>(&body_src);
        assert_eq!(body[254], 0);
        assert_eq!(body[255], 0);
        assert_eq!(String::from_utf16(&body[..254]).unwrap(), "b".repeat(254));
    }

    #[test]
    fn retain_prefix_removes_only_unkept_matching_entries() {
        let store = ReadingStore::new();
        let t0 = Instant::now();
        let fresh = Duration::from_secs(60);

        store.report("logi:a:1", "A".into(), DeviceKind::Mouse, 50, false, fresh, t0);
        store.report("logi:b:1", "B".into(), DeviceKind::Mouse, 60, false, fresh, t0);
        store.report("shark", "S".into(), DeviceKind::Mouse, 70, false, fresh, t0);

        assert!(!store.retain_prefix("logi:", |_| true));
        assert!(store.retain_prefix("logi:", |k| k == "logi:a:1"));
        assert!(!store.retain_prefix("logi:", |k| k == "logi:a:1"));

        let (items, _) = store.snapshot(t0);
        let keys: Vec<&str> = items.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, vec!["logi:a:1", "shark"]);
    }

    #[test]
    fn glyph_and_argb_match_spec() {
        assert_eq!(DeviceKind::Device.glyph(), '\u{E88E}');
        assert_eq!(DeviceKind::Mouse.glyph(), '\u{E962}');
        assert_eq!(DeviceKind::Keyboard.glyph(), '\u{E765}');
        assert_eq!(DeviceKind::Headset.glyph(), '\u{E95B}');
        assert_eq!(DeviceKind::Bluetooth.glyph(), '\u{E702}');
        assert_eq!(BarColor::Green.argb(), 0xFF32CD32);
        assert_eq!(BarColor::Red.argb(), 0xFFFF0000);
        assert_eq!(BarColor::Blue.argb(), 0xFF1E90FF);
        assert_eq!(BarColor::Gray.argb(), 0xFF808080);
    }

    #[test]
    fn forget_and_replace_prefix_sync_semantics() {
        let store = ReadingStore::new();
        let t0 = Instant::now();
        let fresh = Duration::from_secs(60);

        assert!(!store.forget("missing"));
        assert!(store.report("shark", "M".into(), DeviceKind::Mouse, 80, false, fresh, t0));
        assert!(store.forget("shark"));
        assert!(!store.forget("shark"));

        // Keep an unrelated entry while replacing "win:" prefix
        assert!(store.report("aula", "K".into(), DeviceKind::Keyboard, 90, false, fresh, t0));
        assert!(!store.replace_prefix("win:", HashMap::new(), t0));

        let mk = |seen, pct| Reading {
            name: "Headset".into(),
            kind: DeviceKind::Headset,
            percent: pct,
            charging: false,
            seen,
            fresh,
        };

        let mut bt = HashMap::new();
        bt.insert("win:c1".into(), mk(t0, 75));
        assert!(store.replace_prefix("win:", bt, t0));

        // Same reading while fresh: updates `seen`, no redraw needed
        let mut bt_same = HashMap::new();
        bt_same.insert("win:c1".into(), mk(t0 + Duration::from_secs(10), 75));
        assert!(!store.replace_prefix("win:", bt_same, t0 + Duration::from_secs(10)));

        // Same reading after going stale: must redraw to recover from gray
        let mut bt_recover = HashMap::new();
        bt_recover.insert("win:c1".into(), mk(t0 + Duration::from_secs(80), 75));
        assert!(store.replace_prefix("win:", bt_recover, t0 + Duration::from_secs(80)));

        // Disappearing device triggers redraw, while unrelated "aula" remains
        assert!(store.replace_prefix("win:", HashMap::new(), t0 + Duration::from_secs(85)));
        let (items, _) = store.snapshot(t0 + Duration::from_secs(10));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].0, "aula");
    }
}
