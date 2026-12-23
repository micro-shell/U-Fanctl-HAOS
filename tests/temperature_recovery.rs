use std::sync::Arc;

use tempfile::tempdir;

use u_fanctl::config::ConfigStore;
use u_fanctl::domain::temperature::DiskTemperatureStatus;
use u_fanctl::hardware::{CpuSensor, DiskDevice, DiskSensor};
use u_fanctl::service::temperature::TemperatureService;

use std::collections::HashMap;
use std::sync::Mutex;

struct FakeCpu;

impl CpuSensor for FakeCpu {
    fn read(&self) -> Option<f64> {
        Some(40.0)
    }
}

struct FakeDisk {
    status: Mutex<DiskTemperatureStatus>,
}

impl FakeDisk {
    fn new(status: DiskTemperatureStatus) -> Self {
        Self {
            status: Mutex::new(status),
        }
    }

    fn set_status(&self, status: DiskTemperatureStatus) {
        *self.status.lock().unwrap() = status;
    }
}

impl DiskSensor for FakeDisk {
    fn list_devices(&self) -> Vec<DiskDevice> {
        vec![DiskDevice {
            name: "sda".to_string(),
            device: "/dev/sda".to_string(),
            model: "Test Disk".to_string(),
            serial: "TEST".to_string(),
            size_bytes: 1000,
        }]
    }

    fn read_temperatures(&self, devices: &[DiskDevice]) -> HashMap<String, f64> {
        let status = *self.status.lock().unwrap();

        match status.temperature() {
            Some(value) => devices
                .iter()
                .map(|device| (device.device.clone(), value))
                .collect(),
            None => HashMap::new(),
        }
    }

    fn read_statuses(
        &self,
        devices: &[DiskDevice],
    ) -> HashMap<String, DiskTemperatureStatus> {
        let status = *self.status.lock().unwrap();

        devices
            .iter()
            .map(|device| (device.device.clone(), status))
            .collect()
    }
}

#[test]
fn disk_status_can_change_without_hardware() {
    let disk = FakeDisk::new(DiskTemperatureStatus::Sleeping);

    assert_eq!(
        *disk.status.lock().unwrap(),
        DiskTemperatureStatus::Sleeping
    );

    disk.set_status(DiskTemperatureStatus::Valid(45.0));

    assert_eq!(
        *disk.status.lock().unwrap(),
        DiskTemperatureStatus::Valid(45.0)
    );
}
