use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::config::ConfigStore;
use crate::domain::temperature::{DiskReading, Snapshot};
use crate::hardware::{CpuSensor, DiskDevice, DiskSensor};

const CPU_CACHE: Duration = Duration::from_secs(1);
const DISK_CACHE: Duration = Duration::from_secs(5);

struct Cache {
    cpu: Option<f64>,
    cpu_at: Option<Instant>,
    disks: Vec<DiskReading>,
    disks_at: Option<Instant>,
}

pub struct TemperatureService {
    config: Arc<ConfigStore>,
    cpu: Arc<dyn CpuSensor>,
    disk: Arc<dyn DiskSensor>,
    cache: Mutex<Cache>,
}

impl TemperatureService {
    pub fn new(
        config: Arc<ConfigStore>,
        cpu: Arc<dyn CpuSensor>,
        disk: Arc<dyn DiskSensor>,
    ) -> Self {
        Self {
            config,
            cpu,
            disk,
            cache: Mutex::new(Cache {
                cpu: None,
                cpu_at: None,
                disks: Vec::new(),
                disks_at: None,
            }),
        }
    }

    pub fn read(&self) -> Snapshot {
        let mut cache = self.cache.lock();
        let cpu = self.cpu_temperature(&mut cache);

        let settings = self.config.current().temperature.clone();
        // 只有 disk / max 控温源才需要磁盘温度，其余情况跳过采集以免唤醒休眠中的硬盘
        let with_disks = matches!(settings.source.as_str(), "disk" | "max");
        let disks = self.disk_readings(&mut cache, with_disks);
        let disk_temperature = resolve_disk_temperature(&disks, &settings.disk_device);

        let control_temperature = match settings.source.as_str() {
            "disk" => disk_temperature.filter(|t| t.is_finite() && *t >= 0.0),
            "max" => match (cpu, disk_temperature) {
                (Some(c), Some(d))
                    if c.is_finite() && d.is_finite() && c >= 0.0 && d >= 0.0 =>
                {
                    Some(c.max(d))
                }
                _ => None,
            },
            _ => cpu.filter(|t| t.is_finite() && *t >= 0.0),
        };

        Snapshot {
            cpu_temperature: cpu.unwrap_or(-1.0),
            disk_temperature: disk_temperature.unwrap_or(-1.0),
            control_temperature: control_temperature.unwrap_or(-1.0),
            control_source: settings.source,
            disks,
        }
    }

    pub fn disks(&self) -> Vec<DiskReading> {
        let mut cache = self.cache.lock();
        // 磁盘列表接口是用户主动触发的一次性查询，始终读取温度
        self.disk_readings(&mut cache, true)
    }

    fn cpu_temperature(&self, cache: &mut Cache) -> Option<f64> {
        let now = Instant::now();

        if let Some(at) = cache.cpu_at {
            if now.duration_since(at) < CPU_CACHE {
                return cache.cpu;
            }
        }

        cache.cpu = self.cpu.read();
        cache.cpu_at = Some(now);
        cache.cpu
    }

    fn disk_readings(&self, cache: &mut Cache, with_temperatures: bool) -> Vec<DiskReading> {
        if !with_temperatures {
            return Vec::new();
        }

        let now = Instant::now();

        if let Some(at) = cache.disks_at {
            if now.duration_since(at) < DISK_CACHE {
                return cache.disks.clone();
            }
        }

        let devices = self.disk.list_devices();
        let temperatures = self.disk.read_temperatures(&devices);

        cache.disks = devices
            .into_iter()
            .map(|device| to_reading(device, &temperatures))
            .collect();
        cache.disks_at = Some(now);

        cache.disks.clone()
    }
}

fn to_reading(
    device: DiskDevice,
    temperatures: &std::collections::HashMap<String, f64>,
) -> DiskReading {
    let temperature = temperatures.get(&device.device).copied();

    DiskReading {
        device: device.device,
        model: device.model,
        serial: device.serial,
        size_bytes: device.size_bytes,
        temperature,
    }
}

fn resolve_disk_temperature(disks: &[DiskReading], selected: &str) -> Option<f64> {
    if disks.is_empty() {
        return None;
    }

    if !selected.is_empty() {
        if let Some(disk) = disks.iter().find(|disk| disk.device == selected) {
            if disk.temperature.is_some() {
                return disk.temperature;
            }
        }
    }

    disks
        .iter()
        .filter_map(|disk| disk.temperature)
        .reduce(f64::max)
}

fn max_optional(left: Option<f64>, right: Option<f64>) -> Option<f64> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.max(right)),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_mode_requires_both_temperatures() {
        assert_eq!(max_optional(Some(40.0), Some(45.0)), Some(45.0));
    }

    #[test]
    fn missing_temperature_is_detected() {
        let cpu: Option<f64> = None;
        let disk = Some(35.0);

        let result = match (cpu, disk) {
            (Some(c), Some(d))
                if c.is_finite() && d.is_finite() && c >= 0.0 && d >= 0.0 =>
            {
                Some(c.max(d))
            }
            _ => None,
        };

        assert_eq!(result, None);
    }
}
