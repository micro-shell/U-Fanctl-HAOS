use clap::Parser;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use u_fanctl::cli::Cli;
use u_fanctl::config::ConfigStore;
use u_fanctl::hardware::cpu_hwmon::HwmonCpuSensor;
use u_fanctl::hardware::fan_i2c::I2cFan;
use u_fanctl::hardware::ha_disk_temperature::{HomeAssistantDiskSensor, Mapping};
use u_fanctl::hardware::{CpuSensor, DiskSensor, FanController, SysfsDiskSensor};
use u_fanctl::server::bind::{self, Bound};
use u_fanctl::server::paths;
use u_fanctl::service::control;
use u_fanctl::service::temperature::TemperatureService;
use u_fanctl::{version, AppState};

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
const HA_OPTIONS: &str = "/data/options.json";

#[derive(Deserialize)]
struct HaOptions {
    ssd_temperature_entity: String,
    ssd_standby_entity: String,
    hdd_temperature_entity: String,
    hdd_standby_entity: String,
}

fn ha_mappings() -> anyhow::Result<Option<Vec<Mapping>>> {
    if !Path::new(HA_OPTIONS).exists() {
        return Ok(None);
    }
    // Fail closed: HAOS options must be present and valid. Do not silently
    // fall back to hardware access when HAOS configuration is malformed.
    let data = std::fs::read_to_string(HA_OPTIONS)?;
    let options: HaOptions = serde_json::from_str(&data)?;
    let mappings = vec![
        Mapping {
            device: "/dev/sda".into(),
            temperature_entity: options.ssd_temperature_entity,
            standby_entity: options.ssd_standby_entity,
        },
        Mapping {
            device: "/dev/sdb".into(),
            temperature_entity: options.hdd_temperature_entity,
            standby_entity: options.hdd_standby_entity,
        },
    ];
    for m in &mappings {
        if !valid_entity(&m.temperature_entity, "sensor.")
            || !valid_entity(&m.standby_entity, "binary_sensor.")
        {
            anyhow::bail!("invalid Home Assistant temperature/standby entity configuration");
        }
    }
    Ok(Some(mappings))
}

fn valid_entity(entity: &str, prefix: &str) -> bool {
    entity.starts_with(prefix)
        && entity.len() > prefix.len()
        && entity.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'.')
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if cli.help {
        let mut command = <Cli as clap::CommandFactory>::command();
        let _ = command.print_help();
        println!();
        return ExitCode::SUCCESS;
    }
    if cli.version {
        println!("{}", version::CURRENT);
        return ExitCode::SUCCESS;
    }
    init_tracing();
    let config_path = paths::resolve_config_path(cli.config.as_deref());
    let store = match ConfigStore::open(config_path) {
        Ok(store) => Arc::new(store),
        Err(error) => {
            eprintln!("错误: {error}");
            return ExitCode::from(1);
        }
    };
    let socket = paths::resolve_socket_path(cli.socket.as_deref());
    if cli.port == Some(0) {
        eprintln!("错误: 端口无效：0");
        return ExitCode::from(2);
    }
    let port = cli.port.unwrap_or_else(|| u16::try_from(store.current().system.port).unwrap_or(3233));
    if socket.is_none() && port == 0 {
        eprintln!("错误: 端口无效：0");
        return ExitCode::from(2);
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("错误: 初始化运行时失败：{error}");
            return ExitCode::from(1);
        }
    };
    match runtime.block_on(run(store, socket, port)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("错误: {error}");
            ExitCode::from(1)
        }
    }
}

async fn run(store: Arc<ConfigStore>, socket: Option<PathBuf>, port: u16) -> anyhow::Result<()> {
    let fan: Arc<dyn FanController> = Arc::new(I2cFan::new());
    let cpu: Arc<dyn CpuSensor> = Arc::new(HwmonCpuSensor);
    let shutdown = CancellationToken::new();
    let mut ha_task = None;
    let (disk, ha_display_only): (Arc<dyn DiskSensor>, bool) = match ha_mappings()? {
        Some(mappings) => {
            // Do not log SUPERVISOR_TOKEN or send it to the browser.
            if std::env::var("SUPERVISOR_TOKEN").map_or(true, |v| v.is_empty()) {
                anyhow::bail!("Home Assistant API credential unavailable");
            }
            let sensor = HomeAssistantDiskSensor::new(mappings);
            ha_task = Some(tokio::spawn(sensor.clone().poll(shutdown.clone())));
            info!("Home Assistant disk temperature display-only mode enabled");
            (sensor, true)
        }
        None => (Arc::new(SysfsDiskSensor), false),
    };
    let temperature = Arc::new(if ha_display_only {
        TemperatureService::new_display_only(store.clone(), cpu, disk)
    } else {
        TemperatureService::new(store.clone(), cpu, disk)
    });
    let state = AppState {
        config: store.clone(),
        fan,
        temperature,
        wwwroot: paths::wwwroot(),
    };
    let app = u_fanctl::build_router(state.clone());
    let bound = bind::bind(socket.as_deref(), port).await?;
    match &bound {
        Bound::Unix { path, .. } => info!("U-Fanctl {} Socket {}", version::CURRENT, path.display()),
        Bound::Tcp { .. } => warn!("U-Fanctl {} localhost-only TCP {}", version::CURRENT, port),
    }

    let mut worker = control::spawn(state, shutdown.clone());
    let server_shutdown = shutdown.clone();
    let mut server = Box::pin(bind::serve(bound, app, async move {
        server_shutdown.cancelled().await;
    }));

    enum ExitReason {
        Signal,
        Worker(anyhow::Result<()>),
        Server(std::io::Result<()>),
    }
    let reason = tokio::select! {
        biased;
        _ = shutdown_signal() => ExitReason::Signal,
        result = &mut worker => ExitReason::Worker(result.map_err(anyhow::Error::from)),
        result = &mut server => ExitReason::Server(result),
    };

    let outcome = match reason {
        ExitReason::Signal => {
            info!("收到停止信号，正在关闭温控服务");
            shutdown.cancel();
            if tokio::time::timeout(SHUTDOWN_TIMEOUT, &mut server).await.is_err() {
                warn!("HTTP 服务优雅退出超时");
            }
            if tokio::time::timeout(SHUTDOWN_TIMEOUT, &mut worker).await.is_err() {
                warn!("温控任务停止超时，取消异步任务");
                worker.abort();
                let _ = worker.await;
            }
            info!("U-Fanctl 已正常停止");
            Ok(())
        }
        ExitReason::Worker(result) => {
            shutdown.cancel();
            error!(?result, "温控任务未收到停止信号便结束，终止服务");
            let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, &mut server).await;
            Err(anyhow::anyhow!("temperature control worker exited unexpectedly"))
        }
        ExitReason::Server(result) => {
            shutdown.cancel();
            if tokio::time::timeout(SHUTDOWN_TIMEOUT, &mut worker).await.is_err() {
                worker.abort();
                let _ = worker.await;
            }
            match result {
                Ok(()) => Err(anyhow::anyhow!("HTTP server exited without shutdown signal")),
                Err(error) => Err(error.into()),
            }
        }
    };
    shutdown.cancel();
    if let Some(mut task) = ha_task {
        if tokio::time::timeout(SHUTDOWN_TIMEOUT, &mut task).await.is_err() {
            task.abort();
            let _ = task.await;
        }
    }
    outcome
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).with_target(false).init();
}

async fn shutdown_signal() {
    let ctrl_c = async { let _ = tokio::signal::ctrl_c().await; };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = terminate => {} }
}
