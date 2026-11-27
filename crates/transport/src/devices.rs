//! Paired Bluetooth devices, so users pick "Ubuntu laptop" from a list
//! instead of typing a MAC address.

use crate::{BtAddr, TransportError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedDevice {
    pub address: BtAddr,
    pub name: String,
    /// Bluetooth "major device class" is Computer (laptops/desktops).
    pub is_computer: bool,
}

/// Pure: order computers first, then by name.
pub fn sort_devices(mut devices: Vec<PairedDevice>) -> Vec<PairedDevice> {
    devices.sort_by(|a, b| {
        b.is_computer
            .cmp(&a.is_computer)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    devices.dedup_by(|a, b| a.address == b.address);
    devices
}

/// Pure: parse `bluetoothctl devices [Paired]` output ("Device AA:BB:.. Name").
pub fn parse_bluetoothctl(output: &str) -> Vec<PairedDevice> {
    output
        .lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("Device ")?;
            let (mac, name) = rest.split_once(' ').unwrap_or((rest, ""));
            Some(PairedDevice {
                address: BtAddr::parse(mac).ok()?,
                name: name.trim().to_owned(),
                is_computer: false,
            })
        })
        .collect()
}

#[cfg(windows)]
pub fn paired_devices() -> Result<Vec<PairedDevice>, TransportError> {
    use windows_sys::Win32::Devices::Bluetooth::{
        BluetoothFindDeviceClose, BluetoothFindFirstDevice, BluetoothFindNextDevice,
        BLUETOOTH_DEVICE_INFO, BLUETOOTH_DEVICE_SEARCH_PARAMS,
    };
    let params = BLUETOOTH_DEVICE_SEARCH_PARAMS {
        dwSize: size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32,
        fReturnAuthenticated: 1,
        fReturnRemembered: 1,
        fReturnUnknown: 0,
        fReturnConnected: 1,
        fIssueInquiry: 0,
        cTimeoutMultiplier: 0,
        hRadio: std::ptr::null_mut(),
    };
    let mut info = BLUETOOTH_DEVICE_INFO {
        dwSize: size_of::<BLUETOOTH_DEVICE_INFO>() as u32,
        ..Default::default()
    };
    let to_device = |info: &BLUETOOTH_DEVICE_INFO| {
        let len = info
            .szName
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(info.szName.len());
        // SAFETY: reading the u64 view of the address union.
        let addr = unsafe { info.Address.Anonymous.ullLong } & 0xFFFF_FFFF_FFFF;
        PairedDevice {
            address: BtAddr(addr),
            name: String::from_utf16_lossy(&info.szName[..len]),
            is_computer: (info.ulClassofDevice >> 8) & 0x1F == 1,
        }
    };
    let mut found = Vec::new();
    // SAFETY: standard find-first/next/close enumeration with valid structs.
    unsafe {
        let handle = BluetoothFindFirstDevice(&params, &mut info);
        if handle.is_null() {
            return Ok(found); // no devices (or no radio)
        }
        loop {
            if info.fRemembered != 0 || info.fAuthenticated != 0 {
                found.push(to_device(&info));
            }
            info = BLUETOOTH_DEVICE_INFO {
                dwSize: size_of::<BLUETOOTH_DEVICE_INFO>() as u32,
                ..Default::default()
            };
            if BluetoothFindNextDevice(handle, &mut info) == 0 {
                break;
            }
        }
        BluetoothFindDeviceClose(handle);
    }
    Ok(sort_devices(found))
}

#[cfg(not(windows))]
pub fn paired_devices() -> Result<Vec<PairedDevice>, TransportError> {
    let run = |args: &[&str]| {
        std::process::Command::new("bluetoothctl")
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    // Newer BlueZ: `devices Paired`; BlueZ 5.64 and older: `paired-devices`.
    let out = run(&["devices", "Paired"])
        .filter(|s| s.contains("Device "))
        .or_else(|| run(&["paired-devices"]))
        .ok_or(TransportError::Unsupported("bluetoothctl not available"))?;
    Ok(sort_devices(parse_bluetoothctl(&out)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bluetoothctl_output() {
        let out = "Device 00:11:22:33:44:55 Work Laptop\nDevice 66:77:88:99:AA:BB Bluetooth Speaker\ngarbage line\n";
        let d = parse_bluetoothctl(out);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].name, "Work Laptop");
        assert_eq!(d[1].address.to_string(), "66:77:88:99:AA:BB");
    }

    #[test]
    fn computers_sort_first() {
        let dev = |n: &str, c: bool, a: u64| PairedDevice {
            address: BtAddr(a),
            name: n.into(),
            is_computer: c,
        };
        let sorted = sort_devices(vec![
            dev("Headphones", false, 1),
            dev("laptop", true, 2),
            dev("Speaker", false, 3),
        ]);
        assert_eq!(sorted[0].name, "laptop");
    }
}
