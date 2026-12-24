use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use parking_lot::Mutex;
use crate::config::ConfigStore;
use crate::domain::temperature::{DiskReading, DiskTemperatureStatus, Snapshot};
use crate::hardware::{CpuSensor, DiskDevice, DiskSensor};

const CPU_CACHE: Duration = Duration::from_secs(1);
const DISK_CACHE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy)]
struct CachePolicy { cpu: Duration, disk: Duration }
impl Default for CachePolicy {
    fn default() -> Self { Self { cpu: CPU_CACHE, disk: DISK_CACHE } }
}
struct Cache {
    cpu: Option<f64>,
    cpu_at: Option<Instant>,
    disks: Vec<DiskReading>,
    disk_statuses: HashMap<String, DiskTemperatureStatus>,
    disks_at: Option<Instant>,
}
pub struct TemperatureService {
    config: Arc<ConfigStore>,
    cpu: Arc<dyn CpuSensor>,
    disk: Arc<dyn DiskSensor>,
    cache: Mutex<Cache>,
    cache_policy: CachePolicy,
    display_only: bool,
}
impl TemperatureService {
    pub fn new(config: Arc<ConfigStore>, cpu: Arc<dyn CpuSensor>, disk: Arc<dyn DiskSensor>) -> Self {
        Self {
            config, cpu, disk,
            cache: Mutex::new(Cache {
                cpu: None, cpu_at: None, disks: Vec::new(),
                disk_statuses: HashMap::new(), disks_at: None,
            }),
            cache_policy: CachePolicy::default(),
            display_only: false,
        }
    }
    pub fn new_display_only(config: Arc<ConfigStore>, cpu: Arc<dyn CpuSensor>, disk: Arc<dyn DiskSensor>) -> Self {
        let mut service = Self::new(config, cpu, disk);
        service.display_only = true;
        service
    }
    #[cfg(test)]
    fn with_cache_policy(config: Arc<ConfigStore>, cpu: Arc<dyn CpuSensor>, disk: Arc<dyn DiskSensor>, cache_policy: CachePolicy) -> Self {
        let mut service = Self::new(config, cpu, disk);
        service.cache_policy = cache_policy;
        service
    }
    pub fn read(&self) -> Snapshot {
        let mut cache = self.cache.lock();
        let cpu = self.cpu_temperature(&mut cache).filter(|t| t.is_finite() && *t >= 0.0);
        let settings = self.config.current().temperature.clone();
        // Always collect disk readings for UI display, even when source is CPU.
        let disks = self.disk_readings(&mut cache, true);
        // HA-derived values are display-only until sample freshness and
        // standby semantics have been independently validated.
        let disk_status = if self.display_only {
            DiskTemperatureStatus::Unavailable
        } else if matches!(settings.source.as_str(), "disk" | "max") {
            resolve_disk_status(&disks, &cache.disk_statuses, &settings.disk_device)
        } else {
            DiskTemperatureStatus::Unavailable
        };
        // Display can use the selected disk or maximum of valid values.
        // The control path must never consume these display-only readings.
        let display_temperature = if self.display_only {
            if !settings.disk_device.is_empty() {
                disks.iter().find(|d| d.device == settings.disk_device).and_then(|d| d.temperature)
            } else {
                // Never present a misleading maximum when some disk is unavailable.
                if disks.is_empty() || disks.iter().any(|d| d.temperature.is_none()) {
                    None
                } else {
                    disks.iter().filter_map(|d| d.temperature).reduce(f64::max)
                }
            }
        } else { disk_status.temperature() };
        let control_temperature = match settings.source.as_str() {
            "cpu" => cpu,
            "disk" => disk_status.temperature(),
            "max" => resolve_max_temperature(cpu, disk_status),
            _ => None,
        };
        Snapshot {
            cpu_temperature: cpu.unwrap_or(-1.0),
            disk_temperature: display_temperature.unwrap_or(-1.0),
            control_temperature: control_temperature.unwrap_or(-1.0),
            control_source: settings.source,
            disks,
        }
    }
    pub fn disks(&self) -> Vec<DiskReading> {
        let mut cache = self.cache.lock();
        self.disk_readings(&mut cache, true)
    }
    fn cpu_temperature(&self, cache: &mut Cache) -> Option<f64> {
        let now = Instant::now();
        if let Some(at) = cache.cpu_at {
            if now.duration_since(at) < self.cache_policy.cpu { return cache.cpu; }
        }
        cache.cpu = self.cpu.read();
        cache.cpu_at = Some(now);
        cache.cpu
    }
    fn disk_readings(&self, cache: &mut Cache, with_temperatures: bool) -> Vec<DiskReading> {
        if !with_temperatures { return Vec::new(); }
        let now = Instant::now();
        if let Some(at) = cache.disks_at {
            if now.duration_since(at) < self.cache_policy.disk { return cache.disks.clone(); }
        }
        let devices = self.disk.list_devices();
        let statuses = self.disk.read_statuses(&devices);
        cache.disks = devices.into_iter().map(|device| to_reading(device, &statuses)).collect();
        cache.disk_statuses = statuses;
        cache.disks_at = Some(now);
        cache.disks.clone()
    }
}
fn to_reading(device: DiskDevice, statuses: &HashMap<String, DiskTemperatureStatus>) -> DiskReading {
    let temperature = statuses.get(&device.device).copied().and_then(DiskTemperatureStatus::temperature);
    DiskReading { device: device.device, model: device.model, serial: device.serial, size_bytes: device.size_bytes, temperature }
}
fn resolve_disk_status(disks: &[DiskReading], statuses: &HashMap<String, DiskTemperatureStatus>, selected: &str) -> DiskTemperatureStatus {
    if disks.is_empty() { return DiskTemperatureStatus::Unavailable; }
    if !selected.is_empty() {
        return disks.iter().find(|disk| disk.device == selected)
            .and_then(|disk| statuses.get(&disk.device).copied())
            .unwrap_or(DiskTemperatureStatus::Unavailable);
    }
    let mut maximum: Option<f64> = None;
    let mut sleeping_count = 0;
    for disk in disks {
        let status = statuses.get(&disk.device).copied().unwrap_or(DiskTemperatureStatus::Unavailable);
        match status {
            DiskTemperatureStatus::Valid(value) if value.is_finite() && value >= 0.0 => {
                maximum = Some(maximum.map_or(value, |old| old.max(value)));
            }
            DiskTemperatureStatus::Sleeping => sleeping_count += 1,
            _ => return DiskTemperatureStatus::Unavailable,
        }
    }
    if let Some(value) = maximum { DiskTemperatureStatus::Valid(value) }
    else if sleeping_count == disks.len() { DiskTemperatureStatus::Sleeping }
    else { DiskTemperatureStatus::Unavailable }
}
fn resolve_max_temperature(cpu: Option<f64>, disk: DiskTemperatureStatus) -> Option<f64> {
    let cpu = cpu.filter(|t| t.is_finite() && *t >= 0.0)?;
    match disk {
        DiskTemperatureStatus::Valid(value) if value.is_finite() && value >= 0.0 => Some(cpu.max(value)),
        DiskTemperatureStatus::Sleeping => Some(cpu),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;
    fn disk(device: &str) -> DiskReading {
        DiskReading { device: device.to_string(), model: String::new(), serial: String::new(), size_bytes: 0, temperature: None }
    }
    #[test]
    fn default_cache_policy_is_unchanged() {
        let policy = CachePolicy::default();
        assert_eq!(policy.cpu, Duration::from_secs(1));
        assert_eq!(policy.disk, Duration::from_secs(5));
    }
    #[test]
    fn zero_cache_policy_disables_caching() {
        let policy = CachePolicy { cpu: Duration::ZERO, disk: Duration::ZERO };
        assert_eq!(policy.cpu, Duration::ZERO);
        assert_eq!(policy.disk, Duration::ZERO);
    }
    #[test]
    fn max_uses_highest_valid_temperature() {
        assert_eq!(resolve_max_temperature(Some(40.0), DiskTemperatureStatus::Valid(45.0)), Some(45.0));
    }
    #[test]
    fn sleeping_disk_uses_cpu_temperature() {
        assert_eq!(resolve_max_temperature(Some(40.0), DiskTemperatureStatus::Sleeping), Some(40.0));
    }
    #[test]
    fn unavailable_disk_triggers_failure() {
        assert_eq!(resolve_max_temperature(Some(40.0), DiskTemperatureStatus::Unavailable), None);
    }
    #[test]
    fn missing_cpu_triggers_failure() {
        assert_eq!(resolve_max_temperature(None, DiskTemperatureStatus::Valid(35.0)), None);
    }
    #[test]
    fn invalid_cpu_triggers_failure() {
        assert_eq!(resolve_max_temperature(Some(f64::NAN), DiskTemperatureStatus::Sleeping), None);
    }
    #[test]
    fn all_disks_sleeping_returns_sleeping() {
        let disks = vec![disk("/dev/sda"), disk("/dev/sdb")];
        let statuses = HashMap::from([
            ("/dev/sda".to_string(), DiskTemperatureStatus::Sleeping),
            ("/dev/sdb".to_string(), DiskTemperatureStatus::Sleeping),
        ]);
        assert_eq!(resolve_disk_status(&disks, &statuses, ""), DiskTemperatureStatus::Sleeping);
    }
    #[test]
    fn active_disk_failure_is_not_hidden() {
        let disks = vec![disk("/dev/sda"), disk("/dev/sdb")];
        let statuses = HashMap::from([
            ("/dev/sda".to_string(), DiskTemperatureStatus::Valid(38.0)),
            ("/dev/sdb".to_string(), DiskTemperatureStatus::Unavailable),
        ]);
        assert_eq!(resolve_disk_status(&disks, &statuses, ""), DiskTemperatureStatus::Unavailable);
    }
    #[test]
    fn sleeping_disk_does_not_hide_valid_disk() {
        let disks = vec![disk("/dev/sda"), disk("/dev/sdb")];
        let statuses = HashMap::from([
            ("/dev/sda".to_string(), DiskTemperatureStatus::Sleeping),
            ("/dev/sdb".to_string(), DiskTemperatureStatus::Valid(42.0)),
        ]);
        assert_eq!(resolve_disk_status(&disks, &statuses, ""), DiskTemperatureStatus::Valid(42.0));
    }
    #[test]
    fn selected_missing_disk_does_not_fallback() {
        let disks = vec![disk("/dev/sda")];
        let statuses = HashMap::from([("/dev/sda".to_string(), DiskTemperatureStatus::Valid(40.0))]);
        assert_eq!(resolve_disk_status(&disks, &statuses, "/dev/sdb"), DiskTemperatureStatus::Unavailable);
    }
    #[test]
    fn empty_disk_list_is_unavailable() {
        assert_eq!(resolve_disk_status(&[], &HashMap::new(), ""), DiskTemperatureStatus::Unavailable);
    }
    struct RecoveryCpu { value: StdMutex<Option<f64>> }
    impl CpuSensor for RecoveryCpu {
        fn read(&self) -> Option<f64> { *self.value.lock().unwrap() }
    }
    struct RecoveryDisk { status: StdMutex<DiskTemperatureStatus> }
    impl DiskSensor for RecoveryDisk {
        fn list_devices(&self) -> Vec<DiskDevice> {
            vec![DiskDevice { name: "sda".into(), device: "/dev/sda".into(), model: "Mock Disk".into(), serial: "MOCK".into(), size_bytes: 1000 }]
        }
        fn read_temperatures(&self, devices: &[DiskDevice]) -> HashMap<String, f64> {
            let status = *self.status.lock().unwrap();
            devices.iter().filter_map(|d| status.temperature().map(|t| (d.device.clone(), t))).collect()
        }
        fn read_statuses(&self, devices: &[DiskDevice]) -> HashMap<String, DiskTemperatureStatus> {
            let status = *self.status.lock().unwrap();
            devices.iter().map(|d| (d.device.clone(), status)).collect()
        }
    }
    #[tokio::test]
    async fn temperature_service_recovers_without_cache() {
        let directory = tempfile::tempdir().unwrap();
        let config = Arc::new(ConfigStore::open(directory.path().join("config.json")).unwrap());
        config.update(|current| {
            let mut next = current.clone();
            next.temperature.source = "max".to_string();
            next.temperature.disk_device = "/dev/sda".to_string();
            next
        }).await.unwrap();
        let cpu = Arc::new(RecoveryCpu { value: StdMutex::new(Some(40.0)) });
        let disk = Arc::new(RecoveryDisk { status: StdMutex::new(DiskTemperatureStatus::Sleeping) });
        let service = TemperatureService::with_cache_policy(config, cpu.clone(), disk.clone(), CachePolicy { cpu: Duration::ZERO, disk: Duration::ZERO });
        assert_eq!(service.read().control_temperature, 40.0);
        *disk.status.lock().unwrap() = DiskTemperatureStatus::Unavailable;
        assert_eq!(service.read().control_temperature, -1.0);
        *disk.status.lock().unwrap() = DiskTemperatureStatus::Valid(45.0);
        assert_eq!(service.read().control_temperature, 45.0);
        *cpu.value.lock().unwrap() = None;
        assert_eq!(service.read().control_temperature, -1.0);
    }
    #[tokio::test]
    async fn ha_display_only_never_drives_max_control() {
        let directory = tempfile::tempdir().unwrap();
        let config = Arc::new(ConfigStore::open(directory.path().join("config.json")).unwrap());
        config.update(|current| {
            let mut next = current.clone();
            next.temperature.source = "max".to_string();
            next
        }).await.unwrap();
        let cpu = Arc::new(RecoveryCpu { value: StdMutex::new(Some(40.0)) });
        let disk = Arc::new(RecoveryDisk { status: StdMutex::new(DiskTemperatureStatus::Valid(45.0)) });
        let service = TemperatureService::new_display_only(config, cpu, disk);
        let snapshot = service.read();
        assert_eq!(snapshot.disks.len(), 1);
        assert_eq!(snapshot.disks[0].temperature, Some(45.0));
        assert_eq!(snapshot.control_temperature, -1.0);
    }
}
