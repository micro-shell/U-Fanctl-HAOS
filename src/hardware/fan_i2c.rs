#![allow(unsafe_code)]

use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tracing::{info, warn};

use crate::domain::fan;
use crate::hardware::{FanController, FanWriteResult};

const DEVICE_PATH: &str = "/dev/i2c-0";
const ADDRESS: libc::c_ulong = 0x54;
const PWM_REGISTER: u8 = 0xF0;

// HAOS safety lock. Do not enable hardware writes yet.
const ALLOW_HARDWARE_WRITES: bool = false;

const SMBUS_BYTE_DATA: u32 = 2;
const I2C_SLAVE: libc::c_ulong = 0x0703;
const I2C_SMBUS: libc::c_ulong = 0x0720;
const WARN_INTERVAL: Duration = Duration::from_secs(30);

const SMBUS_WRITE: u8 = 0;
const SMBUS_READ: u8 = 1;

#[repr(C)]
struct SmbusIoctlData {
    read_write: u8,
    command: u8,
    size: u32,
    data: *mut u8,
}

struct FanState {
    handle: Option<OwnedFd>,
    valid: bool,
    last_warn: Option<Instant>,
}

pub struct I2cFan {
    state: Mutex<FanState>,
}

impl I2cFan {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(FanState {
                handle: None,
                valid: false,
                last_warn: None,
            }),
        }
    }
}

impl Default for I2cFan {
    fn default() -> Self {
        Self::new()
    }
}

impl FanController for I2cFan {
    fn try_initialize(&self) -> bool {
        if !ALLOW_HARDWARE_WRITES {
            info!("HAOS dry-run: skipping I2C initialization");
            return true;
        }

        let mut state = self.state.lock();

        if state.valid {
            return true;
        }

        if !std::path::Path::new(DEVICE_PATH).exists() {
            warn!(device = DEVICE_PATH, "未找到 I2C 设备，风扇控制不可用");
            return false;
        }

        let Some(fd) = open_device() else {
            warn!(device = DEVICE_PATH, errno = errno(), "打开 I2C 设备失败");
            return false;
        };

        if !ioctl_slave(fd.as_raw_fd(), ADDRESS) {
            warn!(address = ADDRESS, errno = errno(), "设置 I2C 从地址失败");
            return false;
        }

        state.handle = Some(fd);
        state.valid = true;
        state.last_warn = None;
        info!("I2C 风扇控制已就绪");
        true
    }

    fn set_speed(&self, percent: i32) -> FanWriteResult {
        if !ALLOW_HARDWARE_WRITES {
            info!(
                requested_percent = percent,
                "HAOS dry-run: PWM write blocked"
            );
            return FanWriteResult::Simulated;
        }

        let mut state = self.state.lock();

        if !state.valid {
            return FanWriteResult::Unavailable;
        }

        let value = fan::percent_to_byte(percent);

        if transfer(&state, SMBUS_WRITE, &mut [value]) {
            state.last_warn = None;
            return FanWriteResult::Written;
        }

        let now = Instant::now();

        if state
            .last_warn
            .map_or(true, |last| now.duration_since(last) >= WARN_INTERVAL)
        {
            warn!(errno = errno(), "写入风扇转速失败");
            state.last_warn = Some(now);
        }

        FanWriteResult::Failed
    }

    fn read_speed(&self) -> i32 {
        if !ALLOW_HARDWARE_WRITES {
            return -1;
        }

        let state = self.state.lock();

        if !state.valid {
            return -1;
        }

        let mut buffer = [0u8; 1];

        if !transfer(&state, SMBUS_READ, &mut buffer) {
            return -1;
        }

        fan::byte_to_percent(buffer[0])
    }

    fn is_valid(&self) -> bool {
        if !ALLOW_HARDWARE_WRITES {
            return true;
        }

        self.state.lock().valid
    }
}

fn transfer(state: &FanState, direction: u8, buffer: &mut [u8; 1]) -> bool {
    let Some(handle) = state.handle.as_ref() else {
        return false;
    };

    let mut data = SmbusIoctlData {
        read_write: direction,
        command: PWM_REGISTER,
        size: SMBUS_BYTE_DATA,
        data: buffer.as_mut_ptr(),
    };

    // SAFETY: The ioctl structure matches the Linux SMBus ABI.
    // The data pointer references a valid one-byte stack buffer.
    unsafe { libc::ioctl(handle.as_raw_fd(), I2C_SMBUS as _, &mut data) >= 0 }
}

fn open_device() -> Option<OwnedFd> {
    let path = CString::new(DEVICE_PATH).ok()?;

    // SAFETY: path is a valid NUL-terminated C string.
    let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDWR) };

    if fd < 0 {
        None
    } else {
        // SAFETY: fd is a valid descriptor returned by open().
        Some(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

fn ioctl_slave(fd: std::os::fd::RawFd, address: libc::c_ulong) -> bool {
    // SAFETY: I2C_SLAVE expects the slave address as an unsigned long.
    unsafe { libc::ioctl(fd, I2C_SLAVE as _, address) >= 0 }
}

fn errno() -> i32 {
    // SAFETY: __errno_location returns the current thread's errno pointer.
    unsafe { *libc::__errno_location() }
}
