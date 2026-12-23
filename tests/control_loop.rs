use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use u_fanctl::config::ConfigStore;
use u_fanctl::hardware::{CpuSensor, DiskDevice, DiskSensor, FanController, FanWriteResult};
use u_fanctl::service::control;
use u_fanctl::service::temperature::TemperatureService;
use u_fanctl::AppState;

struct FakeCpu;

impl CpuSensor for FakeCpu {
    fn read(&self) -> Option<f64> {
        Some(40.0)
    }
}

struct FakeDisk;

impl DiskSensor for FakeDisk {
    fn list_devices(&self) -> Vec<DiskDevice> {
        Vec::new()
    }

    fn read_temperatures(&self, _devices: &[DiskDevice]) -> HashMap<String, f64> {
        HashMap::new()
    }
}

struct FakeFan {
    calls: AtomicUsize,
    commands: mpsc::UnboundedSender<(i32, FanWriteResult)>,
}

impl FanController for FakeFan {
    fn try_initialize(&self) -> bool {
        true
    }

    fn set_speed(&self, percent: i32) -> FanWriteResult {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let result = if call == 0 {
            FanWriteResult::Failed
        } else {
            FanWriteResult::Written
        };
        let _ = self.commands.send((percent, result));
        result
    }

    fn read_speed(&self) -> i32 {
        -1
    }

    fn is_valid(&self) -> bool {
        true
    }
}

#[tokio::test]
async fn real_control_loop_retries_max_before_manual_speed() {
    let directory = tempfile::tempdir().unwrap();
    let config = Arc::new(ConfigStore::open(directory.path().join("config.json")).unwrap());

    config
        .update(|current| {
            let mut next = current.clone();
            next.temperature.source = "cpu".to_string();
            next.temperature.interval = 1;
            next.control.manual = true;
            next.control.manual_speed = 30;
            next
        })
        .await
        .unwrap();

    let temperature = Arc::new(TemperatureService::new(
        config.clone(),
        Arc::new(FakeCpu),
        Arc::new(FakeDisk),
    ));

    let (sender, mut receiver) = mpsc::unbounded_channel();
    let fan = Arc::new(FakeFan {
        calls: AtomicUsize::new(0),
        commands: sender,
    });

    let state = AppState {
        config,
        fan: fan.clone(),
        temperature,
        wwwroot: directory.path().to_path_buf(),
    };

    let shutdown = CancellationToken::new();
    let mut task = control::spawn(state, shutdown.clone());

    let observed = tokio::time::timeout(Duration::from_secs(12), async {
        let mut commands = Vec::new();
        for _ in 0..3 {
            commands.push(
                receiver
                    .recv()
                    .await
                    .expect("control task stopped sending commands"),
            );
        }
        commands
    })
    .await;

    shutdown.cancel();
    let exit = tokio::time::timeout(Duration::from_secs(3), &mut task).await;
    if exit.is_err() {
        task.abort();
        let _ = task.await;
    }

    assert!(exit.is_ok(), "control task did not stop after cancellation");
    assert!(exit.unwrap().is_ok(), "control task panicked");
    let commands = observed.expect("timed out waiting for three fan commands");
    assert_eq!(
        commands,
        vec![
            (100, FanWriteResult::Failed),
            (100, FanWriteResult::Written),
            (30, FanWriteResult::Written),
        ]
    );
    assert_eq!(fan.calls.load(Ordering::SeqCst), 3);
    assert!(receiver.try_recv().is_err(), "unexpected extra fan command");
}
