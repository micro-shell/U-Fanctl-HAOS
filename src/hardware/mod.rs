pub mod cpu_hwmon;
pub mod disk_ata;
pub mod disk_hwmon;
pub mod disk_nvme;
pub mod disk_sysfs;
pub mod fan_i2c;
pub mod smart_data;
pub mod ha_disk_temperature;

use std::collections::HashMap;
use std::path::Path;

use tracing::{debug, warn};

use crate::domain::temperature::DiskTemperatureStatus;
use disk_ata::DiskPowerState;

#[derive(Debug, Clone)]
pub struct DiskDevice {
    pub name: String,
    pub device: String,
    pub model: String,
    pub serial: String,
    pub size_bytes: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FanWriteResult {
    Simulated,
    Written,
    Failed,
    Unavailable,
}

pub trait FanController: Send + Sync {
    fn try_initialize(&self) -> bool;
    fn set_speed(&self, percent: i32) -> FanWriteResult;
    fn read_speed(&self) -> i32;
    fn is_valid(&self) -> bool;
}

pub trait CpuSensor: Send + Sync {
    fn read(&self) -> Option<f64>;
}

pub trait DiskSensor: Send + Sync {
    fn list_devices(&self) -> Vec<DiskDevice>;

    fn read_temperatures(&self, devices: &[DiskDevice]) -> HashMap<String, f64>;

    // Compatibility method for existing test sensors.
    // A missing temperature is Unavailable, never assumed Sleeping.
    fn read_statuses(&self, devices: &[DiskDevice]) -> HashMap<String, DiskTemperatureStatus> {
        let temperatures = self.read_temperatures(devices);

        devices
            .iter()
            .map(|device| {
                let status = temperatures
                    .get(&device.device)
                    .copied()
                    .filter(|value| value.is_finite() && *value >= 0.0)
                    .map(DiskTemperatureStatus::Valid)
                    .unwrap_or(DiskTemperatureStatus::Unavailable);

                (device.device.clone(), status)
            })
            .collect()
    }
}

pub struct SysfsDiskSensor;

impl DiskSensor for SysfsDiskSensor {
    fn list_devices(&self) -> Vec<DiskDevice> {
        disk_sysfs::list_devices()
    }

    fn read_temperatures(&self, devices: &[DiskDevice]) -> HashMap<String, f64> {
        self.read_statuses(devices)
            .into_iter()
            .filter_map(|(device, status)| {
                status
                    .temperature()
                    .map(|temperature| (device, temperature))
            })
            .collect()
    }

    fn read_statuses(&self, devices: &[DiskDevice]) -> HashMap<String, DiskTemperatureStatus> {
        devices
            .iter()
            .map(|device| (device.device.clone(), read_temperature_status(device)))
            .collect()
    }
}

fn read_temperature_status(device: &DiskDevice) -> DiskTemperatureStatus {
    read_temperature_status_with(
        device,
        disk_ata::power_state,
        disk_hwmon::read_temperature,
        disk_nvme::read_temperature,
        disk_ata::read_smart_temperature,
    )
}

fn read_temperature_status_with<P, H, N, S>(
    device: &DiskDevice,
    power_state: P,
    hwmon: H,
    nvme: N,
    smart: S,
) -> DiskTemperatureStatus
where
    P: Fn(&Path) -> DiskPowerState,
    H: Fn(&str) -> Option<f64>,
    N: Fn(&str) -> Option<f64>,
    S: Fn(&Path) -> Option<f64>,
{
    let is_ata = disk_ata::is_ata(&device.name);

    if is_ata {
        match power_state(Path::new(&device.device)) {
            DiskPowerState::Awake => {}
            DiskPowerState::Sleeping => {
                debug!(
                    device = %device.device,
                    "磁盘确认休眠，跳过温度读取"
                );
                return DiskTemperatureStatus::Sleeping;
            }
            DiskPowerState::Unknown => {
                warn!(
                    device = %device.device,
                    "磁盘电源状态未知，跳过温度读取"
                );
                return DiskTemperatureStatus::Unavailable;
            }
        }
    }

    let temperature = if let Some(value) = hwmon(&device.name) {
        Some(value)
    } else if disk_nvme::is_nvme(&device.name) {
        nvme(&device.name)
    } else if is_ata {
        smart(Path::new(&device.device))
    } else {
        None
    };

    match temperature {
        Some(value) if value.is_finite() && value >= 0.0 => DiskTemperatureStatus::Valid(value),
        _ => {
            debug!(
                device = %device.device,
                "磁盘温度不可用"
            );
            DiskTemperatureStatus::Unavailable
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn ata_disk() -> DiskDevice {
        DiskDevice {
            name: "sda".to_string(),
            device: "/dev/sda".to_string(),
            model: "Mock ATA".to_string(),
            serial: "MOCK".to_string(),
            size_bytes: 1000,
        }
    }

    #[test]
    fn sleeping_ata_skips_all_temperature_reads() {
        let hwmon_calls = Cell::new(0);
        let smart_calls = Cell::new(0);

        let status = read_temperature_status_with(
            &ata_disk(),
            |_| DiskPowerState::Sleeping,
            |_| {
                hwmon_calls.set(hwmon_calls.get() + 1);
                Some(40.0)
            },
            |_| None,
            |_| {
                smart_calls.set(smart_calls.get() + 1);
                Some(40.0)
            },
        );

        assert_eq!(status, DiskTemperatureStatus::Sleeping);
        assert_eq!(hwmon_calls.get(), 0);
        assert_eq!(smart_calls.get(), 0);
    }

    #[test]
    fn unknown_ata_skips_all_temperature_reads() {
        let hwmon_calls = Cell::new(0);
        let smart_calls = Cell::new(0);

        let status = read_temperature_status_with(
            &ata_disk(),
            |_| DiskPowerState::Unknown,
            |_| {
                hwmon_calls.set(hwmon_calls.get() + 1);
                Some(40.0)
            },
            |_| None,
            |_| {
                smart_calls.set(smart_calls.get() + 1);
                Some(40.0)
            },
        );

        assert_eq!(status, DiskTemperatureStatus::Unavailable);
        assert_eq!(hwmon_calls.get(), 0);
        assert_eq!(smart_calls.get(), 0);
    }

    #[test]
    fn awake_ata_allows_smart_temperature() {
        let smart_calls = Cell::new(0);

        let status = read_temperature_status_with(
            &ata_disk(),
            |_| DiskPowerState::Awake,
            |_| None,
            |_| None,
            |_| {
                smart_calls.set(smart_calls.get() + 1);
                Some(42.0)
            },
        );

        assert_eq!(status, DiskTemperatureStatus::Valid(42.0));
        assert_eq!(smart_calls.get(), 1);
    }

    #[test]
    fn awake_ata_temperature_failure_is_unavailable() {
        let status = read_temperature_status_with(
            &ata_disk(),
            |_| DiskPowerState::Awake,
            |_| None,
            |_| None,
            |_| None,
        );

        assert_eq!(status, DiskTemperatureStatus::Unavailable);
    }

    #[test]
    fn invalid_temperature_is_unavailable() {
        let status = read_temperature_status_with(
            &ata_disk(),
            |_| DiskPowerState::Awake,
            |_| Some(f64::NAN),
            |_| None,
            |_| None,
        );

        assert_eq!(status, DiskTemperatureStatus::Unavailable);
    }

    #[test]
    fn awake_ata_prefers_hwmon_without_smart() {
        let smart_calls = Cell::new(0);

        let status = read_temperature_status_with(
            &ata_disk(),
            |_| DiskPowerState::Awake,
            |_| Some(38.0),
            |_| None,
            |_| {
                smart_calls.set(smart_calls.get() + 1);
                Some(42.0)
            },
        );

        assert_eq!(status, DiskTemperatureStatus::Valid(38.0));
        assert_eq!(smart_calls.get(), 0);
    }
}
