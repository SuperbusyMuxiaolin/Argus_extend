//! Configuration Manager enumeration without opening unrelated devices.
mod hid;
pub(super) mod monitor;
use super::{Battery, Connection, Device, DeviceSource, Kind, Transport, receiver};
use crate::util::{from_wide, wide};
use std::{collections::HashMap, io, time::Instant};
use windows::Win32::Devices::{Bluetooth::*, DeviceAndDriverInstallation::*, Properties::*};
use windows::Win32::Foundation::DEVPROPKEY;
use windows::core::{GUID, PCWSTR};

#[derive(Default)]
pub struct WindowsDevices {
    receivers: HashMap<String, receiver::Receiver>,
    interfaces: HashMap<String, Vec<Vec<u16>>>,
}

fn ids(bus: &str) -> io::Result<Vec<String>> {
    let filter = wide(bus);
    let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
    let mut size = 0;
    let filter = PCWSTR(filter.as_ptr());
    // SAFETY: the backing UTF-16 filter lives through the calls.
    unsafe {
        for _ in 0..3 {
            let status = CM_Get_Device_ID_List_SizeW(&mut size, filter, flags);
            if status == CR_NO_SUCH_DEVNODE || status == CR_INVALID_DATA {
                return Ok(vec![]);
            }
            if status != CR_SUCCESS || size > 1 << 20 {
                break;
            }
            let mut buf = vec![0u16; size as usize];
            match CM_Get_Device_ID_ListW(filter, &mut buf, flags) {
                CR_SUCCESS => {
                    return Ok(buf
                        .split(|v| *v == 0)
                        .take_while(|s| !s.is_empty())
                        .map(from_wide)
                        .collect());
                }
                CR_BUFFER_SMALL => continue,
                _ => break,
            }
        }
    }
    Err(io::Error::other("CM_Get_Device_ID_ListW"))
}

fn locate(id: &str) -> Option<u32> {
    let mut node = 0;
    unsafe {
        (CM_Locate_DevNodeW(
            &mut node,
            PCWSTR(wide(id).as_ptr()),
            CM_LOCATE_DEVNODE_NORMAL,
        ) == CR_SUCCESS)
            .then_some(node)
    }
}

fn property(node: u32, key: DEVPROPKEY, kind: DEVPROPTYPE, buf: &mut [u8]) -> Option<usize> {
    let mut size = buf.len() as u32;
    let mut ty = DEVPROPTYPE::default();
    let status = unsafe {
        CM_Get_DevNode_PropertyW(node, &key, &mut ty, Some(buf.as_mut_ptr()), &mut size, 0)
    };
    (status == CR_SUCCESS && ty == kind && size as usize <= buf.len()).then_some(size as usize)
}
fn text(node: u32, key: DEVPROPKEY) -> Option<String> {
    let mut data = [0u8; 2048];
    let ty = if key == DEVPKEY_Device_HardwareIds {
        DEVPROP_TYPE_STRING_LIST
    } else {
        DEVPROP_TYPE_STRING
    };
    let len = property(node, key, ty, &mut data)?;
    let value = String::from_utf16_lossy(
        &data[..len]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&v| u16::from_le_bytes(v))
            .collect::<Vec<_>>(),
    );
    let value = value.trim_end_matches('\0');
    (!value.is_empty()).then(|| value.to_owned())
}

fn container(node: u32) -> Option<[u8; 16]> {
    let mut id = [0; 16];
    (property(node, DEVPKEY_Device_ContainerId, DEVPROP_TYPE_GUID, &mut id) == Some(16)
        && id != [0; 16])
        .then_some(id)
}

fn bluetooth_levels() -> HashMap<u64, u8> {
    let mut roots = HashMap::new();
    let mut levels = HashMap::new();
    let battery_key = DEVPROPKEY {
        fmtid: GUID::from_u128(0x104ea319_6ee2_4701_bd47_8ddbf425bbe5),
        pid: 2,
    };
    for id in ids("BTHENUM").unwrap_or_default() {
        let Some(node) = locate(&id) else { continue };
        let Some(group) = container(node) else {
            continue;
        };
        if let Some(addr) = id
            .to_ascii_uppercase()
            .strip_prefix(r"BTHENUM\DEV_")
            .and_then(|s| s.get(..12))
            .and_then(|s| u64::from_str_radix(s, 16).ok())
        {
            roots.insert(addr, group);
        }
        let mut level = [0];
        if property(node, battery_key, DEVPROP_TYPE_BYTE, &mut level) == Some(1) && level[0] <= 100
        {
            levels.insert(group, level[0]);
        }
    }
    roots
        .into_iter()
        .filter_map(|(addr, group)| levels.get(&group).map(|&v| (addr, v)))
        .collect()
}

fn bluetooth(rows: &mut Vec<Device>, levels: &HashMap<u64, u8>) {
    let params = BLUETOOTH_DEVICE_SEARCH_PARAMS {
        dwSize: size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32,
        fReturnConnected: true.into(),
        fReturnRemembered: true.into(),
        fReturnAuthenticated: true.into(),
        ..Default::default()
    };
    let mut info = BLUETOOTH_DEVICE_INFO {
        dwSize: size_of::<BLUETOOTH_DEVICE_INFO>() as u32,
        ..Default::default()
    };
    // No inquiry. PnP retains services (and their battery) after disconnect.
    unsafe {
        let Ok(find) = BluetoothFindFirstDevice(&params, &mut info) else {
            return;
        };
        loop {
            let addr = info.Address.Anonymous.ullLong;
            let class = info.ulClassofDevice;
            let kind = match ((class >> 8) & 31, (class >> 2) & 63) {
                (4, 5) => Some(Kind::Speaker),
                (4, 1 | 2 | 6) => Some(Kind::Headset),
                (4, _) => Some(Kind::Audio),
                (5, 1 | 2) => Some(Kind::Gamepad),
                (5, 16..=31) => Some(Kind::Keyboard),
                (5, 32..=47) => Some(Kind::Mouse),
                _ => None,
            };
            if let Some(kind) = kind {
                let connected = info.fConnected.as_bool();
                let level = levels.get(&addr);
                rows.push(Device {
                    id: format!("bt:{addr:012x}"),
                    name: from_wide(&info.szName),
                    kind,
                    transport: Transport::Bluetooth,
                    connection: if connected {
                        Connection::Connected
                    } else {
                        Connection::Disconnected
                    },
                    battery: level.filter(|_| connected).map(|&percent| Battery {
                        percent,
                        charging: None,
                        millivolts: None,
                        measured: Instant::now(),
                    }),
                });
            }
            if BluetoothFindNextDevice(find, &mut info).is_err() {
                break;
            }
        }
        let _ = BluetoothFindDeviceClose(find);
    }
}

fn bluetooth_changed(previous: &[Device], current: &[Device]) -> bool {
    let known = previous
        .iter()
        .filter(|d| d.transport == Transport::Bluetooth);
    current.iter().any(|d| {
        !known
            .clone()
            .any(|old| old.id == d.id && old.connection == d.connection)
    }) || known.count() != current.len()
}

impl super::Tracker<WindowsDevices> {
    fn poll_links(&mut self, check_bluetooth: bool) {
        // Keep the slow PnP enumeration on its own schedule. The Bluetooth
        // query reads the local stack only, without starting discovery.
        if !matches!(self.refresh(false), Ok(false)) {
            return;
        }
        let previous = self.cache.snapshot();
        if check_bluetooth {
            let mut current = Vec::new();
            bluetooth(&mut current, &HashMap::new());
            if bluetooth_changed(&previous, &current) {
                let _ = self.refresh(true);
                return;
            }
        }
        let mut next = previous.clone();
        for (index, row) in previous.iter().enumerate() {
            let Some(paths) = self.source.interfaces.get(&row.id) else {
                continue;
            };
            let Some(rx) = self.source.receivers.get_mut(&row.id) else {
                continue;
            };
            let reply = paths.iter().find_map(|p| hid::query(p, rx.read_ms()));
            let (connection, battery) = rx.probe(Instant::now(), reply);
            // A new measurement timestamp alone need not redraw the UI.
            let reading = |b: Battery| (b.percent, b.charging, b.millivolts);
            if connection != row.connection || battery.map(reading) != row.battery.map(reading) {
                let updated = &mut std::sync::Arc::make_mut(&mut next)[index];
                updated.connection = connection;
                updated.battery = battery;
            }
        }
        if !std::sync::Arc::ptr_eq(&next, &previous) {
            *self.cache.0.write().unwrap_or_else(|e| e.into_inner()) = next;
        }
    }
}

#[derive(Default)]
struct Usb {
    name: Option<String>,
    kind: Option<Kind>,
    interfaces: Vec<Vec<u16>>,
}
impl Usb {
    fn include(&mut self, kind: Kind) {
        // Composite mice can also publish keyboard and consumer controls.
        let rank = |k| match k {
            Kind::Gamepad => 4,
            Kind::Audio => 3,
            Kind::Mouse => 2,
            _ => 1,
        };
        if self.kind.is_none_or(|old| rank(kind) > rank(old)) {
            self.kind = Some(kind)
        }
    }
}

fn usb() -> io::Result<HashMap<String, Usb>> {
    let mut groups = HashMap::<String, Usb>::new();
    for bus in ["USB", "HID"] {
        for id in ids(bus)? {
            let key = id.to_ascii_uppercase();
            if !key.starts_with(r"USB\VID_") && !key.starts_with(r"HID\VID_") {
                continue;
            }
            let Some(node) = locate(&id) else { continue };
            let parent = if bus == "HID" {
                let Some(p) = text(node, DEVPKEY_Device_Parent) else {
                    continue;
                };
                if !p.to_ascii_uppercase().starts_with(r"USB\") {
                    continue;
                }
                p
            } else {
                id.clone()
            };
            let root = if parent
                .split('\\')
                .nth(1)
                .is_some_and(|s| s.to_ascii_uppercase().contains("&MI_"))
            {
                let Some(root) = locate(&parent).and_then(|n| text(n, DEVPKEY_Device_Parent))
                else {
                    continue;
                };
                root
            } else {
                parent
            };
            let group = groups.entry(root.to_ascii_uppercase()).or_default();
            let class = text(node, DEVPKEY_Device_Class)
                .unwrap_or_default()
                .to_ascii_lowercase();
            if bus == "USB" {
                if id.eq_ignore_ascii_case(&root) {
                    group.name = text(node, DEVPKEY_Device_BusReportedDeviceDesc)
                        .or_else(|| text(node, DEVPKEY_Device_FriendlyName));
                }
                if class == "media" {
                    group.include(Kind::Audio)
                }
                if class == "xna_composite" || class == "xboxperipheral" {
                    group.include(Kind::Gamepad)
                }
            } else {
                let hw = text(node, DEVPKEY_Device_HardwareIds)
                    .unwrap_or_default()
                    .to_ascii_uppercase();
                if key.starts_with(r"HID\VID_373B&PID_10C9&")
                    && hw.split('\0').any(|h| h == "HID_DEVICE_UP:FF02_U:0002")
                {
                    group.interfaces.push(wide(&id));
                    group.include(Kind::Mouse);
                } else if hw.contains("HID_DEVICE_UP:0001_U:0005")
                    || hw.contains("HID_DEVICE_SYSTEM_GAME")
                {
                    group.include(Kind::Gamepad)
                } else if class == "mouse" {
                    group.include(Kind::Mouse)
                } else if class == "keyboard" {
                    group.include(Kind::Keyboard)
                }
            }
        }
    }
    Ok(groups)
}

impl DeviceSource for WindowsDevices {
    fn scan(&mut self) -> io::Result<Vec<Device>> {
        let mut rows = Vec::new();
        bluetooth(&mut rows, &bluetooth_levels());
        let groups = usb()?;
        self.interfaces.clear();
        self.receivers
            .retain(|key, _| groups.get(key).is_some_and(|g| !g.interfaces.is_empty()));
        for (id, group) in groups {
            let Some(kind) = group.kind else { continue };
            let (transport, connection, battery) = if group.interfaces.is_empty() {
                (Transport::Usb, Connection::Connected, None)
            } else {
                let rx = self.receivers.entry(id.clone()).or_default();
                let (state, battery) = rx.sample(Instant::now(), || {
                    group.interfaces.iter().find_map(|s| hid::query(s, 400))
                });
                self.interfaces.insert(id.clone(), group.interfaces);
                (Transport::Receiver, state, battery)
            };
            rows.push(Device {
                id,
                name: group.name.unwrap_or_default(),
                kind,
                transport,
                connection,
                battery,
            });
        }
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paired_headset_link_changes_without_interface_removal() {
        let mut headset = Device {
            id: "headset".into(),
            name: String::new(),
            kind: Kind::Headset,
            transport: Transport::Bluetooth,
            connection: Connection::Connected,
            battery: None,
        };
        let previous = [headset.clone()];
        assert!(!bluetooth_changed(
            &previous,
            std::slice::from_ref(&headset)
        ));
        headset.connection = Connection::Disconnected;
        assert!(bluetooth_changed(&previous, std::slice::from_ref(&headset)));
        assert!(bluetooth_changed(&[headset], &previous));
        assert!(bluetooth_changed(&previous, &[]));
    }
    #[test]
    fn composite_order_does_not_matter() {
        for kinds in [[Kind::Keyboard, Kind::Mouse], [Kind::Mouse, Kind::Keyboard]] {
            let mut group = Usb::default();
            for kind in kinds {
                group.include(kind)
            }
            assert_eq!(group.kind, Some(Kind::Mouse));
        }
    }
}
