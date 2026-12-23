use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use crate::config::model::AppConfig;
use crate::domain::curve;
use crate::domain::fan::{MAX_SPEED, MIN_SPEED};
use crate::domain::temperature::Snapshot;
use crate::hardware::FanWriteResult;
use crate::state::AppState;

const STARTUP_DELAY: Duration = Duration::from_secs(2);
const SMOOTHING_TAU: f64 = 5.0;
const DEADBAND: i32 = 2;
const RAMP_UP_PER_SEC: f64 = 10.0;
const RAMP_DOWN_PER_SEC: f64 = 5.0;
const I2C_RETRY_INTERVAL: Duration = Duration::from_secs(30);

enum StartupOutcome {
    Ready(Option<i32>),
    NotInitialized,
    Cancelled,
}

#[derive(Debug, Default)]
pub struct SpeedHistory {
    value: Option<f64>,
    last_at: Option<Instant>,
    source: String,
}

impl SpeedHistory {
    pub fn update(&mut self, value: f64, source: &str, now: Instant) -> f64 {
        if self.source != source {
            self.reset();
            self.source = source.to_string();
        }

        let filtered = match (self.value, self.last_at) {
            (Some(previous), Some(last_at)) if now > last_at => {
                let seconds = now.duration_since(last_at).as_secs_f64();
                let alpha = 1.0 - (-seconds / SMOOTHING_TAU).exp();
                previous + alpha * (value - previous)
            }
            _ => value,
        };

        self.value = Some(filtered);
        self.last_at = Some(now);
        filtered
    }

    pub fn reset(&mut self) {
        self.value = None;
        self.last_at = None;
        self.source.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.value.is_none()
    }
}

struct SpeedGovernor {
    last: i32,
    last_at: Instant,
    primed: bool,
}

impl SpeedGovernor {
    fn new(speed: i32) -> Self {
        Self {
            last: speed.clamp(MIN_SPEED, MAX_SPEED),
            last_at: Instant::now(),
            primed: false,
        }
    }

    #[cfg(test)]
    fn new_at(speed: i32, now: Instant) -> Self {
        Self {
            last: speed.clamp(MIN_SPEED, MAX_SPEED),
            last_at: now,
            primed: true,
        }
    }

    fn propose(&self, target: i32, now: Instant, critical: bool) -> Option<i32> {
        let target = target.clamp(MIN_SPEED, MAX_SPEED);

        if !self.primed {
            return Some(target);
        }

        if critical {
            return (self.last != target).then_some(target);
        }

        let delta = target - self.last;

        if delta.abs() <= DEADBAND {
            return None;
        }

        let seconds = now.saturating_duration_since(self.last_at).as_secs_f64();
        let max_up = (seconds * RAMP_UP_PER_SEC).floor() as i32;
        let max_down = (seconds * RAMP_DOWN_PER_SEC).floor() as i32;

        let next = if delta > 0 {
            (self.last + max_up).min(target)
        } else {
            (self.last - max_down).max(target)
        };

        (next != self.last).then_some(next)
    }

    fn commit(&mut self, speed: i32, now: Instant) {
        self.last = speed.clamp(MIN_SPEED, MAX_SPEED);
        self.last_at = now;
        self.primed = true;
    }

    fn invalidate(&mut self) {
        self.primed = false;
    }

    fn confirmed_max(&self) -> bool {
        self.primed && self.last == MAX_SPEED
    }

    fn write_failed(&mut self) {
        // Preserve the last confirmed command and ramp history.
    }
}

#[derive(Debug, Default)]
struct SafetyLock {
    pending: bool,
}

impl SafetyLock {
    fn from_startup(governor: &SpeedGovernor) -> Self {
        Self {
            pending: !governor.primed,
        }
    }

    fn observe(&mut self, critical: bool, governor: &SpeedGovernor) {
        if critical && !governor.confirmed_max() {
            self.pending = true;
        }
    }

    fn target(&self, normal_target: i32) -> i32 {
        if self.pending {
            MAX_SPEED
        } else {
            normal_target
        }
    }

    fn confirmed(&mut self, speed: i32, result: FanWriteResult) {
        if self.pending && speed == MAX_SPEED && result == FanWriteResult::Written {
            self.pending = false;
        }
    }

    fn invalidate(&mut self) {
        self.pending = true;
    }
}

pub fn next_speed(
    config: &AppConfig,
    snapshot: &Snapshot,
    history: &mut SpeedHistory,
) -> Option<i32> {
    next_speed_at(config, snapshot, history, Instant::now())
}

pub fn next_speed_at(
    config: &AppConfig,
    snapshot: &Snapshot,
    history: &mut SpeedHistory,
    now: Instant,
) -> Option<i32> {
    if config.control.manual {
        history.reset();
        return None;
    }

    if !snapshot.control_temperature.is_finite() || snapshot.control_temperature < 0.0 {
        history.reset();
        return Some(MAX_SPEED);
    }

    let source = if snapshot.control_source == "disk" || snapshot.control_source == "max" {
        format!(
            "{}:{}",
            snapshot.control_source, config.temperature.disk_device
        )
    } else {
        snapshot.control_source.clone()
    };

    let temperature = history.update(snapshot.control_temperature, &source, now);
    let points = config.curve.domain_points();

    Some(curve::evaluate(&points, temperature))
}

fn is_critical(config: &AppConfig, snapshot: &Snapshot) -> bool {
    if !snapshot.control_temperature.is_finite() || snapshot.control_temperature < 0.0 {
        return true;
    }

    config.curve.points.last().map_or(true, |point| {
        snapshot.control_temperature > point.temperature as f64
    })
}

fn select_target(
    config: &AppConfig,
    snapshot: Option<&Snapshot>,
    history: &mut SpeedHistory,
    now: Instant,
) -> (i32, bool) {
    let critical = snapshot
        .map(|snapshot| is_critical(config, snapshot))
        .unwrap_or(true);

    if critical {
        history.reset();
        return (MAX_SPEED, true);
    }

    if config.control.manual {
        history.reset();
        return (
            config.control.manual_speed.clamp(MIN_SPEED, MAX_SPEED),
            true,
        );
    }

    let target = snapshot
        .and_then(|snapshot| next_speed_at(config, snapshot, history, now))
        .unwrap_or(MAX_SPEED);

    (target, false)
}

fn startup_manual_target(config: &AppConfig, snapshot: Option<&Snapshot>) -> i32 {
    let mut history = SpeedHistory::default();
    let (target, _) = select_target(config, snapshot, &mut history, Instant::now());
    target
}

fn startup_speed_target(
    config: &AppConfig,
    snapshot: Option<&Snapshot>,
    confirmed_speed: Option<i32>,
) -> Option<i32> {
    let target = startup_manual_target(config, snapshot);

    if target < MAX_SPEED && confirmed_speed != Some(MAX_SPEED) {
        return None;
    }

    if confirmed_speed == Some(target) {
        return None;
    }

    Some(target)
}

pub fn interval_seconds(interval: i32) -> u64 {
    interval.clamp(1, 60) as u64
}

pub fn spawn(state: AppState, shutdown: CancellationToken) -> JoinHandle<()> {
    tokio::spawn(async move {
        run(state, shutdown).await;
    })
}

async fn run(state: AppState, shutdown: CancellationToken) {
    let startup_speed = match startup_sequence(&state, &shutdown).await {
        StartupOutcome::Cancelled => return,
        StartupOutcome::Ready(speed) => speed,
        StartupOutcome::NotInitialized => None,
    };

    let mut history = SpeedHistory::default();
    let mut governor = SpeedGovernor::new(MAX_SPEED);

    if let Some(speed) = startup_speed {
        governor.commit(speed, Instant::now());
    }

    let mut safety_lock = SafetyLock::from_startup(&governor);
    let mut last_retry = Instant::now();

    loop {
        if shutdown.is_cancelled() {
            break;
        }

        let config = state.config.current();
        let interval = Duration::from_secs(interval_seconds(config.temperature.interval));

        if !state.fan.is_valid() && last_retry.elapsed() >= I2C_RETRY_INTERVAL {
            last_retry = Instant::now();
            let fan = state.fan.clone();

            let initialized = tokio::task::spawn_blocking(move || fan.try_initialize())
                .await
                .unwrap_or(false);

            if initialized {
                governor.invalidate();
                safety_lock.invalidate();
            }
        }

        if !state.fan.is_valid() {
            governor.invalidate();
            safety_lock.invalidate();

            if sleep_or_shutdown(interval, &shutdown).await {
                break;
            }

            continue;
        }

        let snapshot = read_snapshot(&state).await;
        let now = Instant::now();

        let (normal_target, bypass_ramp) =
            select_target(&config, snapshot.as_ref(), &mut history, now);

        let critical = snapshot
            .as_ref()
            .map(|value| is_critical(&config, value))
            .unwrap_or(true);

        safety_lock.observe(critical, &governor);

        let target = safety_lock.target(normal_target);
        let bypass_ramp = bypass_ramp || safety_lock.pending;

        if snapshot.is_none() {
            error!("温度采集任务失败，请求安全速度");
        } else if critical {
            warn!("温度无效或超过临界值，请求安全速度");
        }

        if let Some(speed) = governor.propose(target, now, bypass_ramp) {
            let result = set_speed(&state, speed).await;
            handle_result(&mut governor, speed, result);
            safety_lock.confirmed(speed, result);
        }

        if sleep_or_shutdown(interval, &shutdown).await {
            break;
        }
    }
}

fn handle_result(governor: &mut SpeedGovernor, speed: i32, result: FanWriteResult) {
    match result {
        FanWriteResult::Written => {
            governor.commit(speed, Instant::now());
        }
        FanWriteResult::Simulated => {
            info!(requested_speed = speed, "模拟调速，未写入硬件");
        }
        FanWriteResult::Failed => {
            governor.write_failed();
            warn!(requested_speed = speed, "I2C 写入失败，保留上次确认状态");
        }
        FanWriteResult::Unavailable => {
            governor.invalidate();
            warn!(requested_speed = speed, "风扇设备不可用");
        }
    }
}

async fn sleep_or_shutdown(interval: Duration, shutdown: &CancellationToken) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(interval) => false,
        _ = shutdown.cancelled() => true,
    }
}

async fn startup_sequence(state: &AppState, shutdown: &CancellationToken) -> StartupOutcome {
    let fan = state.fan.clone();

    let initialized = tokio::task::spawn_blocking(move || fan.try_initialize())
        .await
        .unwrap_or(false);

    if !initialized {
        return StartupOutcome::NotInitialized;
    }

    let mut confirmed_speed = None;
    let result = set_speed(state, MAX_SPEED).await;

    if result == FanWriteResult::Written {
        confirmed_speed = Some(MAX_SPEED);
    } else {
        warn!(?result, "启动安全速度未确认写入");
    }

    tokio::select! {
        _ = tokio::time::sleep(STARTUP_DELAY) => {}
        _ = shutdown.cancelled() => return StartupOutcome::Cancelled,
    }

    if shutdown.is_cancelled() {
        return StartupOutcome::Cancelled;
    }

    let config = state.config.current();

    if config.control.manual {
        let snapshot = read_snapshot(state).await;
        let target = startup_speed_target(&config, snapshot.as_ref(), confirmed_speed);

        if let Some(target) = target {
            let result = set_speed(state, target).await;

            if result == FanWriteResult::Written {
                confirmed_speed = Some(target);
            } else {
                warn!(?result, "启动阶段速度请求未确认写入");
            }
        } else {
            info!("启动阶段未授权降速或无需重复写入");
        }
    }

    StartupOutcome::Ready(confirmed_speed)
}

async fn read_snapshot(state: &AppState) -> Option<Snapshot> {
    let service = state.temperature.clone();

    tokio::task::spawn_blocking(move || service.read())
        .await
        .ok()
}

async fn set_speed(state: &AppState, percent: i32) -> FanWriteResult {
    let fan: Arc<dyn crate::hardware::FanController> = state.fan.clone();

    match tokio::task::spawn_blocking(move || fan.set_speed(percent)).await {
        Ok(result) => result,
        Err(err) => {
            error!(?err, "风扇调速任务异常");
            FanWriteResult::Failed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> AppConfig {
        AppConfig::default()
    }

    fn snapshot(temperature: f64) -> Snapshot {
        Snapshot {
            cpu_temperature: temperature,
            disk_temperature: -1.0,
            control_temperature: temperature,
            control_source: "cpu".to_string(),
            disks: Vec::new(),
        }
    }

    fn manual_config() -> AppConfig {
        let mut config = config();
        config.control.manual = true;
        config.control.manual_speed = 30;
        config
    }

    #[test]
    fn governor_ignores_deadband() {
        let now = Instant::now();
        let governor = SpeedGovernor::new_at(50, now);

        assert_eq!(
            governor.propose(51, now + Duration::from_secs(1), false),
            None
        );
    }

    #[test]
    fn governor_limits_ramp() {
        let now = Instant::now();
        let mut governor = SpeedGovernor::new_at(50, now);

        let t1 = now + Duration::from_secs(1);
        assert_eq!(governor.propose(100, t1, false), Some(60));
        governor.commit(60, t1);

        let t2 = now + Duration::from_secs(2);
        assert_eq!(governor.propose(100, t2, false), Some(70));
        governor.commit(70, t2);

        let t3 = now + Duration::from_secs(3);
        assert_eq!(governor.propose(5, t3, false), Some(65));
    }

    #[test]
    fn failed_write_does_not_commit_speed() {
        let now = Instant::now();
        let governor = SpeedGovernor::new_at(50, now);

        assert_eq!(
            governor.propose(80, now + Duration::from_secs(1), false),
            Some(60)
        );
        assert_eq!(governor.last, 50);
    }

    #[test]
    fn simulated_write_does_not_commit_speed() {
        let now = Instant::now();
        let mut governor = SpeedGovernor::new_at(50, now);

        handle_result(&mut governor, 60, FanWriteResult::Simulated);

        assert_eq!(governor.last, 50);
    }

    #[test]
    fn successful_write_commits_speed() {
        let now = Instant::now();
        let mut governor = SpeedGovernor::new_at(50, now);

        handle_result(&mut governor, 60, FanWriteResult::Written);

        assert_eq!(governor.last, 60);
    }

    #[test]
    fn critical_bypasses_ramp_limit() {
        let now = Instant::now();
        let governor = SpeedGovernor::new_at(50, now);

        assert_eq!(
            governor.propose(MAX_SPEED, now + Duration::from_millis(1), true),
            Some(MAX_SPEED)
        );
    }

    #[test]
    fn invalid_temperature_requests_full_speed() {
        let mut history = SpeedHistory::default();

        assert_eq!(
            next_speed(&config(), &snapshot(-1.0), &mut history),
            Some(MAX_SPEED)
        );
        assert_eq!(
            next_speed(&config(), &snapshot(f64::NAN), &mut history),
            Some(MAX_SPEED)
        );
    }

    #[test]
    fn critical_temperature_above_last_point() {
        let config = config();

        assert!(is_critical(&config, &snapshot(101.0)));
        assert!(is_critical(&config, &snapshot(-1.0)));
        assert!(!is_critical(&config, &snapshot(80.0)));
    }

    #[test]
    fn failed_write_can_be_retried() {
        let now = Instant::now();
        let mut governor = SpeedGovernor::new_at(50, now);

        let first = governor.propose(80, now + Duration::from_secs(1), false);
        assert_eq!(first, Some(60));

        handle_result(&mut governor, 60, FanWriteResult::Failed);
        assert_eq!(governor.last, 50);
        assert!(governor.primed);

        let second = governor.propose(80, now + Duration::from_secs(2), false);
        assert_eq!(second, Some(70));

        handle_result(&mut governor, 70, FanWriteResult::Written);
        assert_eq!(governor.last, 70);
        assert!(governor.primed);
    }

    #[test]
    fn critical_retry_bypasses_ramp_after_failure() {
        let now = Instant::now();
        let mut governor = SpeedGovernor::new_at(50, now);

        assert_eq!(
            governor.propose(MAX_SPEED, now + Duration::from_secs(1), true),
            Some(MAX_SPEED)
        );

        handle_result(&mut governor, MAX_SPEED, FanWriteResult::Failed);

        assert_eq!(governor.last, 50);
        assert_eq!(
            governor.propose(MAX_SPEED, now + Duration::from_secs(2), true),
            Some(MAX_SPEED)
        );
    }

    #[test]
    fn failed_write_preserves_confirmed_speed() {
        let now = Instant::now();
        let mut governor = SpeedGovernor::new_at(50, now);

        handle_result(&mut governor, 70, FanWriteResult::Failed);

        assert_eq!(governor.last, 50);
        assert!(governor.primed);
        assert_eq!(
            governor.propose(80, now + Duration::from_secs(2), false),
            Some(70)
        );
    }

    #[test]
    fn startup_confirmed_speed_initializes_governor() {
        let now = Instant::now();
        let mut governor = SpeedGovernor::new(MAX_SPEED);

        governor.commit(70, now);

        assert_eq!(governor.last, 70);
        assert!(governor.primed);
        assert_eq!(governor.propose(70, now, false), None);
    }

    #[test]
    fn unconfirmed_startup_keeps_governor_unprimed() {
        let governor = SpeedGovernor::new(MAX_SPEED);
        assert!(!governor.primed);
    }

    #[test]
    fn manual_failure_overrides_manual_speed() {
        let now = Instant::now();
        let mut history = SpeedHistory::default();

        let (target, bypass) =
            select_target(&manual_config(), Some(&snapshot(-1.0)), &mut history, now);

        assert_eq!(target, MAX_SPEED);
        assert!(bypass);
    }

    #[test]
    fn manual_recovers_after_temperature_returns() {
        let now = Instant::now();
        let mut history = SpeedHistory::default();
        let config = manual_config();

        let (failed_target, _) = select_target(&config, Some(&snapshot(-1.0)), &mut history, now);

        let (recovered_target, bypass) =
            select_target(&config, Some(&snapshot(40.0)), &mut history, now);

        assert_eq!(failed_target, MAX_SPEED);
        assert_eq!(recovered_target, 30);
        assert!(bypass);
    }

    #[test]
    fn missing_snapshot_overrides_manual_speed() {
        let now = Instant::now();
        let mut history = SpeedHistory::default();

        let (target, bypass) = select_target(&manual_config(), None, &mut history, now);

        assert_eq!(target, MAX_SPEED);
        assert!(bypass);
    }

    #[test]
    fn confirmed_max_speed_is_not_repeated() {
        let now = Instant::now();
        let governor = SpeedGovernor::new_at(MAX_SPEED, now);

        assert_eq!(
            governor.propose(MAX_SPEED, now + Duration::from_secs(1), true),
            None
        );
    }

    #[test]
    fn failed_max_speed_request_is_retried() {
        let now = Instant::now();
        let mut governor = SpeedGovernor::new_at(30, now);

        assert_eq!(governor.propose(MAX_SPEED, now, true), Some(MAX_SPEED));

        handle_result(&mut governor, MAX_SPEED, FanWriteResult::Failed);

        assert_eq!(
            governor.propose(MAX_SPEED, now + Duration::from_secs(1), true),
            Some(MAX_SPEED)
        );
    }

    #[test]
    fn simulated_max_speed_is_not_confirmed() {
        let now = Instant::now();
        let mut governor = SpeedGovernor::new_at(30, now);

        handle_result(&mut governor, MAX_SPEED, FanWriteResult::Simulated);

        assert_eq!(governor.last, 30);
        assert_eq!(
            governor.propose(MAX_SPEED, now + Duration::from_secs(1), true),
            Some(MAX_SPEED)
        );
    }

    #[test]
    fn unavailable_fan_can_request_speed_after_recovery() {
        let now = Instant::now();
        let mut governor = SpeedGovernor::new_at(30, now);

        handle_result(&mut governor, MAX_SPEED, FanWriteResult::Unavailable);

        assert!(!governor.primed);
        assert_eq!(
            governor.propose(MAX_SPEED, now + Duration::from_secs(1), true),
            Some(MAX_SPEED)
        );
    }

    #[test]
    fn startup_manual_failure_keeps_max_speed() {
        assert_eq!(
            startup_manual_target(&manual_config(), Some(&snapshot(-1.0))),
            MAX_SPEED
        );
    }

    #[test]
    fn startup_manual_missing_snapshot_keeps_max_speed() {
        assert_eq!(startup_manual_target(&manual_config(), None), MAX_SPEED);
    }

    #[test]
    fn startup_manual_valid_temperature_allows_manual_speed() {
        assert_eq!(
            startup_manual_target(&manual_config(), Some(&snapshot(40.0))),
            30
        );
    }

    #[test]
    fn startup_manual_critical_temperature_keeps_max_speed() {
        assert_eq!(
            startup_manual_target(&manual_config(), Some(&snapshot(101.0))),
            MAX_SPEED
        );
    }

    #[test]
    fn startup_simulated_write_is_not_confirmed() {
        let mut governor = SpeedGovernor::new(MAX_SPEED);
        handle_result(&mut governor, MAX_SPEED, FanWriteResult::Simulated);
        assert!(!governor.primed);
    }

    #[test]
    fn startup_failed_write_is_not_confirmed() {
        let mut governor = SpeedGovernor::new(MAX_SPEED);
        handle_result(&mut governor, MAX_SPEED, FanWriteResult::Failed);
        assert!(!governor.primed);
    }

    #[test]
    fn startup_rejects_lower_speed_without_confirmed_max() {
        assert_eq!(
            startup_speed_target(&manual_config(), Some(&snapshot(40.0)), None),
            None
        );
    }

    #[test]
    fn startup_allows_lower_speed_after_confirmed_max() {
        assert_eq!(
            startup_speed_target(&manual_config(), Some(&snapshot(40.0)), Some(MAX_SPEED)),
            Some(30)
        );
    }

    #[test]
    fn startup_failure_retries_max_if_unconfirmed() {
        assert_eq!(
            startup_speed_target(&manual_config(), Some(&snapshot(-1.0)), None),
            Some(MAX_SPEED)
        );
    }

    #[test]
    fn startup_does_not_repeat_confirmed_max() {
        assert_eq!(
            startup_speed_target(&manual_config(), Some(&snapshot(-1.0)), Some(MAX_SPEED)),
            None
        );
    }

    #[test]
    fn startup_simulated_result_cannot_authorize_lower_speed() {
        let confirmed = if FanWriteResult::Simulated == FanWriteResult::Written {
            Some(MAX_SPEED)
        } else {
            None
        };

        assert_eq!(
            startup_speed_target(&manual_config(), Some(&snapshot(40.0)), confirmed),
            None
        );
    }

    #[test]
    fn startup_failed_result_cannot_authorize_lower_speed() {
        let confirmed = if FanWriteResult::Failed == FanWriteResult::Written {
            Some(MAX_SPEED)
        } else {
            None
        };

        assert_eq!(
            startup_speed_target(&manual_config(), Some(&snapshot(40.0)), confirmed),
            None
        );
    }

    #[test]
    fn startup_unavailable_result_cannot_authorize_lower_speed() {
        let confirmed = if FanWriteResult::Unavailable == FanWriteResult::Written {
            Some(MAX_SPEED)
        } else {
            None
        };

        assert_eq!(
            startup_speed_target(&manual_config(), Some(&snapshot(40.0)), confirmed),
            None
        );
    }

    #[test]
    fn safety_lock_blocks_lower_speed_until_max_confirmed() {
        let now = Instant::now();
        let governor = SpeedGovernor::new_at(30, now);
        let mut lock = SafetyLock::default();

        lock.observe(true, &governor);
        assert_eq!(lock.target(30), MAX_SPEED);

        lock.confirmed(MAX_SPEED, FanWriteResult::Failed);
        assert_eq!(lock.target(30), MAX_SPEED);

        lock.confirmed(MAX_SPEED, FanWriteResult::Simulated);
        assert_eq!(lock.target(30), MAX_SPEED);

        lock.confirmed(MAX_SPEED, FanWriteResult::Unavailable);
        assert_eq!(lock.target(30), MAX_SPEED);

        lock.confirmed(MAX_SPEED, FanWriteResult::Written);
        assert_eq!(lock.target(30), 30);
    }

    #[test]
    fn safety_lock_ignores_unrelated_successful_write() {
        let now = Instant::now();
        let governor = SpeedGovernor::new_at(30, now);
        let mut lock = SafetyLock::default();

        lock.observe(true, &governor);
        lock.confirmed(30, FanWriteResult::Written);

        assert_eq!(lock.target(30), MAX_SPEED);
    }

    #[test]
    fn safety_lock_inherits_unconfirmed_startup() {
        let governor = SpeedGovernor::new(MAX_SPEED);
        let lock = SafetyLock::from_startup(&governor);

        assert!(lock.pending);
        assert_eq!(lock.target(30), MAX_SPEED);
    }

    #[test]
    fn safety_lock_accepts_confirmed_max_without_duplicate_write() {
        let now = Instant::now();
        let governor = SpeedGovernor::new_at(MAX_SPEED, now);
        let mut lock = SafetyLock::default();

        lock.observe(true, &governor);

        assert!(!lock.pending);
        assert_eq!(lock.target(30), 30);
    }

    #[test]
    fn safety_lock_stays_pending_after_device_invalidation() {
        let now = Instant::now();
        let mut governor = SpeedGovernor::new_at(MAX_SPEED, now);
        let mut lock = SafetyLock::default();

        governor.invalidate();
        lock.invalidate();

        assert!(lock.pending);
        assert_eq!(lock.target(30), MAX_SPEED);
    }

    #[test]
    fn safety_lock_full_failure_recovery_sequence() {
        let now = Instant::now();
        let mut governor = SpeedGovernor::new_at(30, now);
        let mut lock = SafetyLock::default();

        lock.observe(true, &governor);
        assert_eq!(lock.target(30), MAX_SPEED);

        handle_result(&mut governor, MAX_SPEED, FanWriteResult::Failed);
        lock.confirmed(MAX_SPEED, FanWriteResult::Failed);
        assert!(lock.pending);

        lock.observe(false, &governor);
        assert_eq!(lock.target(30), MAX_SPEED);

        handle_result(&mut governor, MAX_SPEED, FanWriteResult::Written);
        lock.confirmed(MAX_SPEED, FanWriteResult::Written);

        assert!(!lock.pending);
        assert_eq!(lock.target(30), 30);
    }

    #[test]
    fn safety_lock_reenters_after_new_failure() {
        let now = Instant::now();
        let mut governor = SpeedGovernor::new_at(30, now);
        let mut lock = SafetyLock::default();

        lock.observe(true, &governor);
        handle_result(&mut governor, MAX_SPEED, FanWriteResult::Written);
        lock.confirmed(MAX_SPEED, FanWriteResult::Written);

        assert!(!lock.pending);

        handle_result(&mut governor, 30, FanWriteResult::Written);
        assert_eq!(governor.last, 30);

        lock.observe(true, &governor);
        assert!(lock.pending);
        assert_eq!(lock.target(30), MAX_SPEED);
    }

    #[test]
    fn safety_lock_does_not_clear_pending_without_new_confirmation() {
        let now = Instant::now();
        let governor = SpeedGovernor::new_at(MAX_SPEED, now);
        let mut lock = SafetyLock::default();

        lock.invalidate();
        lock.observe(true, &governor);

        assert!(lock.pending);
        assert_eq!(lock.target(30), MAX_SPEED);
    }

    #[tokio::test]
    async fn async_control_loop_retries_safe_speed_before_manual() {
        let now = Instant::now();
        let mut governor = SpeedGovernor::new(MAX_SPEED);
        let mut lock = SafetyLock::from_startup(&governor);
        let mut history = SpeedHistory::default();
        let config = manual_config();

        let writes = [
            FanWriteResult::Failed,
            FanWriteResult::Written,
            FanWriteResult::Written,
        ];

        let mut commands = Vec::new();

        for result in writes {
            let snapshot = snapshot(40.0);

            let (normal_target, bypass) =
                select_target(&config, Some(&snapshot), &mut history, now);

            lock.observe(false, &governor);

            let target = lock.target(normal_target);

            if let Some(speed) = governor.propose(target, now, bypass || lock.pending) {
                commands.push(speed);
                tokio::task::yield_now().await;

                handle_result(&mut governor, speed, result);
                lock.confirmed(speed, result);
            }
        }

        assert_eq!(commands, vec![MAX_SPEED, MAX_SPEED, 30]);
        assert!(!lock.pending);
        assert_eq!(governor.last, 30);
    }
}
