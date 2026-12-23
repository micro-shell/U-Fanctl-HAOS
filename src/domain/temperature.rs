#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DiskTemperatureStatus {
    Valid(f64),
    Sleeping,
    Unavailable,
}

impl DiskTemperatureStatus {
    pub fn temperature(self) -> Option<f64> {
        match self {
            Self::Valid(value) if value.is_finite() && value >= 0.0 => Some(value),
            _ => None,
        }
    }

    pub fn is_sleeping(self) -> bool {
        matches!(self, Self::Sleeping)
    }

    pub fn is_unavailable(self) -> bool {
        matches!(self, Self::Unavailable)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DiskReading {
    pub device: String,
    pub model: String,
    pub serial: String,
    pub size_bytes: i64,
    pub temperature: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub cpu_temperature: f64,
    pub disk_temperature: f64,
    pub control_temperature: f64,
    pub control_source: String,
    pub disks: Vec<DiskReading>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_temperature_is_available() {
        let status = DiskTemperatureStatus::Valid(42.0);
        assert_eq!(status.temperature(), Some(42.0));
    }

    #[test]
    fn sleeping_disk_has_no_temperature() {
        let status = DiskTemperatureStatus::Sleeping;
        assert_eq!(status.temperature(), None);
        assert!(status.is_sleeping());
    }

    #[test]
    fn unavailable_disk_has_no_temperature() {
        let status = DiskTemperatureStatus::Unavailable;
        assert_eq!(status.temperature(), None);
        assert!(status.is_unavailable());
    }

    #[test]
    fn invalid_temperature_is_rejected() {
        assert_eq!(
            DiskTemperatureStatus::Valid(f64::NAN).temperature(),
            None
        );
        assert_eq!(
            DiskTemperatureStatus::Valid(f64::INFINITY).temperature(),
            None
        );
        assert_eq!(
            DiskTemperatureStatus::Valid(-1.0).temperature(),
            None
        );
    }
}
