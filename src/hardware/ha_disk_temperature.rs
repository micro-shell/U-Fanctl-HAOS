use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;
use tracing::warn;
use crate::domain::temperature::DiskTemperatureStatus;
use super::{DiskDevice, DiskSensor};

#[derive(Clone, Deserialize)]
pub struct Mapping {
    pub device: String,
    pub temperature_entity: String,
    pub standby_entity: String,
}

#[derive(Deserialize)]
struct HaState { state: String }

pub struct HomeAssistantDiskSensor {
    mappings: Vec<Mapping>,
    cache: RwLock<HashMap<String, (DiskTemperatureStatus, Instant)>>,
}

impl HomeAssistantDiskSensor {
    pub fn new(mappings: Vec<Mapping>) -> Arc<Self> {
        Arc::new(Self { mappings, cache: RwLock::new(HashMap::new()) })
    }

    pub async fn poll(self: Arc<Self>, cancel: CancellationToken) {
        let token = match std::env::var("SUPERVISOR_TOKEN") {
            Ok(t) if !t.is_empty() => t,
            _ => { warn!("HA temperature: Supervisor token unavailable"); return; }
        };
        let client = match reqwest::Client::builder().timeout(Duration::from_secs(5)).build() {
            Ok(c) => c,
            Err(_) => return,
        };
        let mut ticker = tokio::time::interval(Duration::from_secs(60));
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = ticker.tick() => {}
            }
            for m in &self.mappings {
                let status = self.fetch_pair(&client, &token, m).await;
                if let Ok(mut cache) = self.cache.write() {
                    cache.insert(m.device.clone(), (status, Instant::now()));
                }
            }
        }
    }

    async fn fetch_state(&self, client: &reqwest::Client, token: &str, entity: &str) -> Option<String> {
        if !(entity.starts_with("sensor.") || entity.starts_with("binary_sensor."))
            || !entity.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.') {
            return None;
        }
        let url = format!("http://supervisor/core/api/states/{entity}");
        let response = client.get(url).bearer_auth(token).send().await.ok()?;
        if !response.status().is_success() { return None; }
        Some(response.json::<HaState>().await.ok()?.state)
    }

    async fn fetch_pair(&self, client: &reqwest::Client, token: &str, m: &Mapping) -> DiskTemperatureStatus {
        // Do not infer Sleeping from a cached HA binary sensor until the
        // underlying agent's standby freshness semantics have been validated.
        let standby = self.fetch_state(client, token, &m.standby_entity).await;
        if standby.as_deref() != Some("off") { return DiskTemperatureStatus::Unavailable; }
        let temperature = self.fetch_state(client, token, &m.temperature_entity).await;
        match temperature.and_then(|v| v.parse::<f64>().ok()) {
            Some(t) if t.is_finite() && (0.0..=100.0).contains(&t) => DiskTemperatureStatus::Valid(t),
            _ => DiskTemperatureStatus::Unavailable,
        }
    }
}

impl DiskSensor for HomeAssistantDiskSensor {
    fn list_devices(&self) -> Vec<DiskDevice> { super::disk_sysfs::list_devices() }
    fn read_temperatures(&self, devices: &[DiskDevice]) -> HashMap<String, f64> {
        self.read_statuses(devices).into_iter().filter_map(|(d,s)| s.temperature().map(|t| (d,t))).collect()
    }
    fn read_statuses(&self, devices: &[DiskDevice]) -> HashMap<String, DiskTemperatureStatus> {
        let cache = self.cache.read().unwrap_or_else(|e| e.into_inner());
        devices.iter().map(|d| {
            let status = cache.get(&d.device).and_then(|(s,at)| {
                (at.elapsed() <= Duration::from_secs(150)).then_some(*s)
            }).unwrap_or(DiskTemperatureStatus::Unavailable);
            (d.device.clone(), status)
        }).collect()
    }
}
