pub mod cpu_hwmon;
pub mod disk_ata;
pub mod disk_hwmon;
pub mod disk_nvme;
pub mod disk_sysfs;
pub mod fan_i2c;
pub mod smart_data;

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
    fn read_statuses(
        &self,
        devices: &[DiskDevice],
    ) -> HashMap<String, DiskTemperatureStatus> {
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
                status.temperature().map(|temperature| (device, temperature))
            })
            .collect()
    }

    fn read_statuses(
        &self,
        devices: &[DiskDevice],
    ) -> HashMap<String, DiskTemperatureStatus> {
        devices
            .iter()
            .map(|device| {
                (device.device.clone(), read_temperature_status(device))
            })
            .collect()
    }
}

fn read_temperature_status(device: &DiskDevice) -> DiskTemperatureStatus {
    let is_ata = disk_ata::is_ata(&device.name);

    if is_ata {
        match disk_ata::power_state(Path::new(&device.device)) {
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

    let temperature = if let Some(value) =
        disk_hwmon::read_temperature(&device.name)
    {
        Some(value)
    } else if disk_nvme::is_nvme(&device.name) {
        disk_nvme::read_temperature(&device.name)
    } else if is_ata {
        disk_ata::read_smart_temperature(Path::new(&device.device))
    } else {
        None
    };

    match temperature {
        Some(value) if value.is_finite() && value >= 0.0 => {
            DiskTemperatureStatus::Valid(value)
        }
        _ => {
            debug!(
                device = %device.device,
                "磁盘温度不可用"
            );
            DiskTemperatureStatus::Unavailable
        }
    }
}
