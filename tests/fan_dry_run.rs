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
