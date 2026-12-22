#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;

use axum::Router;
use tempfile::TempDir;

use u_fanctl::config::ConfigStore;
use u_fanctl::hardware::{
    CpuSensor, DiskDevice, DiskSensor, FanController, FanWriteResult,
};
use u_fanctl::service::temperature::TemperatureService;
use u_fanctl::{build_router, AppState};

pub struct FakeFan {
    valid: AtomicBool,
    speed: AtomicI32,
}

impl FakeFan {
    pub fn new(valid: bool) -> Self {
        Self {
            valid: AtomicBool::new(valid),
            speed: AtomicI32::new(100),
        }
    }

    pub fn speed(&self) -> i32 {
        self.speed.load(Ordering::SeqCst)
    }
}

impl FanController for FakeFan {
    fn try_initialize(&self) -> bool {
        self.valid.load(Ordering::SeqCst)
    }

    fn set_speed(&self, percent: i32) -> FanWriteResult {
        if !self.valid.load(Ordering::SeqCst) {
            return FanWriteResult::Unavailable;
        }

        self.speed.store(percent, Ordering::SeqCst);
        FanWriteResult::Written
    }

    fn read_speed(&self) -> i32 {
        self.speed.load(Ordering::SeqCst)
    }

    fn is_valid(&self) -> bool {
        self.valid.load(Ordering::SeqCst)
    }
}

pub struct FakeCpu;

impl CpuSensor for FakeCpu {
    fn read(&self) -> Option<f64> {
        Some(40.0)
    }
}

pub struct FakeDisks;

impl DiskSensor for FakeDisks {
    fn list_devices(&self) -> Vec<DiskDevice> {
        Vec::new()
    }

    fn read_temperatures(&self, _devices: &[DiskDevice]) -> HashMap<String, f64> {
        HashMap::new()
    }
}

pub struct Fixture {
    pub app: Router,
    pub fan: Arc<FakeFan>,
    pub _directory: TempDir,
}

pub fn fixture() -> Fixture {
    fixture_with_fan(true)
}

pub fn fixture_with_fan(valid: bool) -> Fixture {
    let directory = tempfile::tempdir().expect("创建临时目录");

    let store = Arc::new(
        ConfigStore::open(directory.path().join("config.json"))
            .expect("打开配置"),
    );

    let fan = Arc::new(FakeFan::new(valid));

    let temperature = Arc::new(TemperatureService::new(
        store.clone(),
        Arc::new(FakeCpu),
        Arc::new(FakeDisks),
    ));

    let wwwroot = directory.path().join("wwwroot");

    std::fs::create_dir_all(wwwroot.join("assets"))
        .expect("创建静态目录");

    std::fs::write(
        wwwroot.join("index.html"),
        "<html>u-fanctl</html>",
    )
    .expect("写入首页");

    std::fs::write(
        wwwroot.join("assets").join("app.js"),
        "console.log(1)",
    )
    .expect("写入静态资源");

    let state = AppState {
        config: store,
        fan: fan.clone(),
        temperature,
        wwwroot,
    };

    Fixture {
        app: build_router(state),
        fan,
        _directory: directory,
    }
}
