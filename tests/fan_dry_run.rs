use u_fanctl::hardware::fan_i2c::I2cFan;
use u_fanctl::hardware::{FanController, FanWriteResult};

#[test]
fn dry_run_initializes_without_hardware() {
    let fan = I2cFan::new();

    assert!(fan.try_initialize());
    assert!(fan.is_valid());
}

#[test]
fn dry_run_never_confirms_a_write() {
    let fan = I2cFan::new();

    assert_eq!(fan.set_speed(5), FanWriteResult::Simulated);
    assert_eq!(fan.set_speed(50), FanWriteResult::Simulated);
    assert_eq!(fan.set_speed(100), FanWriteResult::Simulated);
}

#[test]
fn dry_run_does_not_report_hardware_readback() {
    let fan = I2cFan::new();

    assert_eq!(fan.read_speed(), -1);
}

#[test]
fn dry_run_remains_simulated_after_initialization() {
    let fan = I2cFan::new();

    assert!(fan.try_initialize());
    assert_eq!(fan.set_speed(100), FanWriteResult::Simulated);
    assert_eq!(fan.read_speed(), -1);
}

#[test]
fn dry_run_does_not_require_device_initialization() {
    let fan = I2cFan::new();

    // No initialization required for simulated commands.
    assert_eq!(fan.set_speed(60), FanWriteResult::Simulated);
    assert_eq!(fan.read_speed(), -1);
}

#[test]
fn dry_run_never_reports_a_confirmed_write() {
    let fan = I2cFan::new();

    for percent in [0, 5, 20, 50, 80, 100] {
        assert_ne!(
            fan.set_speed(percent),
            FanWriteResult::Written
        );
    }
}
