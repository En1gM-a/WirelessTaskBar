// Windows Bluetooth device battery polling via cfgmgr32 device properties.
// shortcut: untested on real Bluetooth hardware on this PC.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::Properties::DEVPROPKEY;
use windows_sys::core::GUID;

use crate::state::{DeviceKind, Reading, ReadingStore};
use crate::win32;

pub const BLUETOOTH_CLASS: u128 = 0xE0CBF06C_CD8B_4647_BB8A_263B43F0F974;
pub const AUDIO_CLASS: u128 = 0xC166523C_FE0C_4A94_A586_F1A80CFBBF3E;
pub const MEDIA_CLASS: u128 = 0x4D36E96C_E325_11CE_BFC1_08002BE10318;
pub const MOUSE_CLASS: u128 = 0x4D36E96F_E325_11CE_BFC1_08002BE10318;
pub const KEYBOARD_CLASS: u128 = 0x4D36E96B_E325_11CE_BFC1_08002BE10318;

const BLUETOOTH_CLASS_STR: &str = "{E0CBF06C-CD8B-4647-BB8A-263B43F0F974}";
const BT_FRESH: Duration = Duration::from_secs(120);

const BATTERY_KEY: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x104EA319_6EE2_4701_BD47_8DDBF425BBE5),
    pid: 2,
};
const CONTAINER_KEY: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x8C7ED206_3F8A_4827_B3AB_AE9E1FAEFC6C),
    pid: 2,
};
const NAME_KEY: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0xB725F130_47EF_101A_A5F1_02608C9EEBAC),
    pid: 10,
};
const CLASS_KEY: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0xA45C254E_DF1C_4EFD_8020_67D146A850E0),
    pid: 10,
};
const CONNECTED_KEY: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x83DA6326_97A6_4088_9453_A1923F573B29),
    pid: 15,
};

const KINDS: [(u128, DeviceKind); 4] = [
    (AUDIO_CLASS, DeviceKind::Headset),
    (MEDIA_CLASS, DeviceKind::Headset),
    (MOUSE_CLASS, DeviceKind::Mouse),
    (KEYBOARD_CLASS, DeviceKind::Keyboard),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BtNode {
    pub container: String,
    pub name: String,
    pub class: u128,
    pub disconnected: bool,
    pub battery: i32,
}

fn bytes_to_guid_u128(b: &[u8]) -> Option<u128> {
    if b.len() != 16 {
        return None;
    }
    let d1 = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u128;
    let d2 = u16::from_le_bytes([b[4], b[5]]) as u128;
    let d3 = u16::from_le_bytes([b[6], b[7]]) as u128;
    let d4 = u64::from_be_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]) as u128;
    Some((d1 << 96) | (d2 << 80) | (d3 << 64) | d4)
}

fn format_guid_u128(v: u128) -> String {
    let d1 = (v >> 96) as u32;
    let d2 = ((v >> 80) & 0xffff) as u16;
    let d3 = ((v >> 64) & 0xffff) as u16;
    let d4 = ((v >> 48) & 0xffff) as u16;
    let d5 = (v & 0xffff_ffff_ffff) as u64;
    format!("{d1:08x}-{d2:04x}-{d3:04x}-{d4:04x}-{d5:012x}")
}

fn decode_wide_bytes(bytes: &[u8]) -> String {
    let wide: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    win32::from_wide(&wide)
}

// Merge multi-node containers into one reading named by the Bluetooth node, typed by its child class nodes.
pub fn pick_bluetooth(nodes: &[BtNode], now: Instant) -> HashMap<String, Reading> {
    let mut bt: HashMap<&str, &BtNode> = HashMap::new();
    for n in nodes {
        if n.class == BLUETOOTH_CLASS {
            bt.entry(n.container.as_str()).or_insert(n);
        }
    }

    let mut seen_containers: HashSet<&str> = HashSet::new();
    let mut out = HashMap::new();
    for n in nodes {
        if n.battery < 0 || !seen_containers.insert(n.container.as_str()) {
            continue;
        }
        let bt_node = bt.get(n.container.as_str()).copied();
        let disconnected = bt_node.map_or(n.disconnected, |b| b.disconnected);
        if disconnected {
            continue;
        }
        let name = bt_node.map_or(&n.name, |b| &b.name).clone();
        let kind = KINDS
            .iter()
            .find(|&&(cls, _)| {
                nodes
                    .iter()
                    .any(|x| x.container == n.container && x.class == cls)
            })
            .map_or(DeviceKind::Bluetooth, |&(_, k)| k);
        out.insert(
            format!("win:{}", n.container),
            Reading {
                name,
                kind,
                percent: n.battery.clamp(0, 100) as u8,
                charging: false,
                seen: now,
                fresh: BT_FRESH,
            },
        );
    }
    out
}

pub fn has_bluetooth_devices() -> Option<bool> {
    win32::device_ids(Some(BLUETOOTH_CLASS_STR)).map(|ids| !ids.is_empty())
}

pub(crate) fn forget_all(store: &ReadingStore, notify: &dyn Fn()) {
    if store.replace_prefix("win:", HashMap::new(), Instant::now()) {
        notify();
    }
}

pub fn poll_windows_battery(store: &ReadingStore, notify: &dyn Fn()) -> bool {
    let Some(bt_ids) = win32::device_ids(Some(BLUETOOTH_CLASS_STR)) else {
        return false;
    };
    if bt_ids.is_empty() {
        forget_all(store, notify);
        return false;
    }
    let Some(ids) = win32::device_ids(None) else {
        return false;
    };

    let mut nodes = Vec::new();
    for id in &ids {
        let Some(dev) = win32::locate_devnode(id) else {
            continue;
        };
        let battery = win32::devnode_prop(dev, &BATTERY_KEY)
            .filter(|b| b.len() == 1 && b[0] <= 100)
            .map_or(-1, |b| i32::from(b[0]));
        let cls = win32::devnode_prop(dev, &CLASS_KEY)
            .and_then(|b| bytes_to_guid_u128(&b))
            .unwrap_or(0);
        if battery < 0
            && cls != BLUETOOTH_CLASS
            && !KINDS.iter().any(|&(k, _)| k == cls)
        {
            continue;
        }
        let container = win32::devnode_prop(dev, &CONTAINER_KEY)
            .and_then(|b| bytes_to_guid_u128(&b))
            .map(format_guid_u128)
            .unwrap_or_else(|| id.clone());
        let name = win32::devnode_prop(dev, &NAME_KEY)
            .map(|b| decode_wide_bytes(&b))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| id.clone());
        let disconnected = win32::devnode_prop(dev, &CONNECTED_KEY).is_some_and(|b| b == [0]);
        nodes.push(BtNode {
            container,
            name,
            class: cls,
            disconnected,
            battery,
        });
    }

    let now = Instant::now();
    let found = pick_bluetooth(&nodes, now);
    if store.replace_prefix("win:", found, now) {
        notify();
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::DeviceKind;
    use std::time::Instant;

    #[test]
    fn pick_bluetooth_matches_csharp_selftest_cases() {
        let now = Instant::now();

        let headset = vec![
            BtNode {
                container: "c1".into(),
                name: "WH-1000XM4".into(),
                class: BLUETOOTH_CLASS,
                disconnected: false,
                battery: -1,
            },
            BtNode {
                container: "c1".into(),
                name: "WH-1000XM4 Hands-Free AG".into(),
                class: MEDIA_CLASS,
                disconnected: false,
                battery: 80,
            },
            BtNode {
                container: "c1".into(),
                name: "Headphones".into(),
                class: AUDIO_CLASS,
                disconnected: false,
                battery: -1,
            },
        ];
        let shown = pick_bluetooth(&headset, now);
        assert_eq!(shown.len(), 1);
        let r = &shown["win:c1"];
        assert_eq!(r.name, "WH-1000XM4");
        assert_eq!(r.kind, DeviceKind::Headset);
        assert_eq!(r.percent, 80);
        assert!(!r.charging);

        let headset_off = vec![
            BtNode {
                container: "c1".into(),
                name: "WH-1000XM4".into(),
                class: BLUETOOTH_CLASS,
                disconnected: true,
                battery: -1,
            },
            BtNode {
                container: "c1".into(),
                name: "WH-1000XM4 Hands-Free AG".into(),
                class: MEDIA_CLASS,
                disconnected: false,
                battery: 80,
            },
        ];
        assert!(pick_bluetooth(&headset_off, now).is_empty());

        let mouse_with_keys = vec![
            BtNode {
                container: "c2".into(),
                name: "MX Master 3".into(),
                class: BLUETOOTH_CLASS,
                disconnected: false,
                battery: 60,
            },
            BtNode {
                container: "c2".into(),
                name: "HID Keyboard Device".into(),
                class: KEYBOARD_CLASS,
                disconnected: false,
                battery: -1,
            },
            BtNode {
                container: "c2".into(),
                name: "HID-compliant mouse".into(),
                class: MOUSE_CLASS,
                disconnected: false,
                battery: -1,
            },
        ];
        let shown = pick_bluetooth(&mouse_with_keys, now);
        assert_eq!(shown["win:c2"].kind, DeviceKind::Mouse);
        assert_eq!(shown["win:c2"].percent, 60);

        let other = vec![BtNode {
            container: "c3".into(),
            name: "Pen".into(),
            class: BLUETOOTH_CLASS,
            disconnected: false,
            battery: 50,
        }];
        let shown = pick_bluetooth(&other, now);
        assert_eq!(shown["win:c3"].kind, DeviceKind::Bluetooth);
        assert_eq!(shown["win:c3"].percent, 50);
    }

    #[test]
    fn guid_bytes_decode_matches_windows_little_endian_layout() {
        // E0CBF06C-CD8B-4647-BB8A-263B43F0F974
        let raw = [
            0x6C, 0xF0, 0xCB, 0xE0, 0x8B, 0xCD, 0x47, 0x46, 0xBB, 0x8A, 0x26, 0x3B, 0x43, 0xF0,
            0xF9, 0x74,
        ];
        let guid = bytes_to_guid_u128(&raw).expect("16-byte GUID");
        assert_eq!(guid, BLUETOOTH_CLASS);
        assert_eq!(
            format_guid_u128(guid),
            "e0cbf06c-cd8b-4647-bb8a-263b43f0f974"
        );
        assert_eq!(bytes_to_guid_u128(&raw[..15]), None);
    }

    #[test]
    fn forget_all_clears_only_win_prefix_and_notifies() {
        let store = ReadingStore::new();
        let now = Instant::now();
        store.report(
            "win:c1",
            "Headset".into(),
            DeviceKind::Headset,
            80,
            false,
            Duration::from_secs(120),
            now,
        );
        store.report(
            "shark",
            "Mouse".into(),
            DeviceKind::Mouse,
            78,
            false,
            Duration::from_secs(60),
            now,
        );
        let calls = std::sync::atomic::AtomicUsize::new(0);
        forget_all(&store, &|| {
            calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        });
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
        let (items, _) = store.snapshot(now);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].0, "shark");
    }
}
