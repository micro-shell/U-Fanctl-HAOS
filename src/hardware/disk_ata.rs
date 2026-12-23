#![allow(unsafe_code)]

use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;

use crate::hardware::smart_data;

const SG_IO: libc::c_ulong = 0x2285;
const SG_DXFER_NONE: libc::c_int = -1;
const SG_DXFER_FROM_DEV: libc::c_int = -3;

const ATA_PASS_THROUGH_16: u8 = 0x85;
const ATA_PROTOCOL_NON_DATA: u8 = 2;
const ATA_PROTOCOL_PIO_DATA_IN: u8 = 3;

const ATA_CHECK_POWER_MODE: u8 = 0xE5;
const ATA_SMART_READ_DATA: u8 = 0xB0;
const SMART_FEATURE: u16 = 0xD0;
const SMART_LBA_MID: u16 = 0x4F;
const SMART_LBA_HIGH: u16 = 0xC2;

const SENSE_LENGTH: usize = 32;
const POWER_MODE_STANDBY: u8 = 0x00;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskPowerState {
    Sleeping,
    Awake,
    Unknown,
}

#[repr(C)]
struct SgIoHdr {
    interface_id: libc::c_int,
    dxfer_direction: libc::c_int,
    cmd_len: libc::c_uchar,
    mx_sb_len: libc::c_uchar,
    iovec_count: libc::c_ushort,
    dxfer_len: libc::c_uint,
    dxferp: *mut libc::c_void,
    cmdp: *mut libc::c_uchar,
    sbp: *mut libc::c_void,
    timeout: libc::c_uint,
    flags: libc::c_uint,
    pack_id: libc::c_int,
    usr_ptr: *mut libc::c_void,
    status: libc::c_uchar,
    masked_status: libc::c_uchar,
    msg_status: libc::c_uchar,
    sb_len_wr: libc::c_uchar,
    host_status: libc::c_ushort,
    driver_status: libc::c_ushort,
    resid: libc::c_int,
    duration: libc::c_uint,
    info: libc::c_uint,
}

struct SgOutcome {
    status: u8,
    host_status: u16,
    driver_status: u16,
}

pub fn is_ata(name: &str) -> bool {
    name.starts_with("sd") || name.starts_with("hd")
}

/// ATA 磁盘电源状态。
/// 无法读取或无法可靠解析时返回 Unknown。
pub fn power_state(device: &Path) -> DiskPowerState {
    match is_sleeping(device) {
        Some(true) => DiskPowerState::Sleeping,
        Some(false) => DiskPowerState::Awake,
        None => DiskPowerState::Unknown,
    }
}

/// 保留原接口，避免影响现有调用者。
pub fn is_sleeping(device: &Path) -> Option<bool> {
    let fd = open_device(device)?;
    let mode = check_power_mode(fd.as_raw_fd())?;
    Some(mode == POWER_MODE_STANDBY)
}

/// 调用方应先确认磁盘处于 Awake 状态。
pub fn read_smart_temperature(device: &Path) -> Option<f64> {
    let fd = open_device(device)?;
    read_smart_data(fd.as_raw_fd())
}

fn read_smart_data(fd: libc::c_int) -> Option<f64> {
    let cdb = ata_cdb(
        ATA_PROTOCOL_PIO_DATA_IN,
        2,
        true,
        true,
        SMART_FEATURE,
        1,
        0,
        SMART_LBA_MID,
        SMART_LBA_HIGH,
        0,
        ATA_SMART_READ_DATA,
    );

    let mut data = [0u8; 512];
    let mut sense = [0u8; SENSE_LENGTH];

    let outcome = sg_io(
        fd,
        &cdb,
        SG_DXFER_FROM_DEV,
        data.as_mut_ptr(),
        data.len() as u32,
        &mut sense,
    )?;

    if outcome.status != 0
        || outcome.host_status != 0
        || outcome.driver_status != 0
    {
        return None;
    }

    smart_data::parse_ata_temperature(&data)
}

fn check_power_mode(fd: libc::c_int) -> Option<u8> {
    let cdb = ata_cdb(
        ATA_PROTOCOL_NON_DATA,
        0,
        true,
        false,
        0,
        0,
        0,
        0,
        0,
        0,
        ATA_CHECK_POWER_MODE,
    );

    let mut sense = [0u8; SENSE_LENGTH];

    let outcome = sg_io(
        fd,
        &cdb,
        SG_DXFER_NONE,
        std::ptr::null_mut(),
        0,
        &mut sense,
    )?;

    // CHECK CONDITION 可能是请求 ATA 返回描述符的正常结果，
    // 因此不能简单要求 status == 0。
    // 但主机或驱动层发生错误时不能信任返回数据。
    if outcome.host_status != 0 {
        return None;
    }

    if outcome.status != 0 && outcome.status != 0x02 {
        return None;
    }

    // 某些驱动会以 driver_status 报告 sense 信息。
    // 具体语义依赖内核和控制器，后续还需硬件验证。
    if outcome.driver_status != 0 && outcome.driver_status & 0x0F != 0x08 {
        return None;
    }

    let descriptor = ata_status_descriptor(&sense)?;
    descriptor.get(3).copied()
}

fn ata_status_descriptor(sense: &[u8; SENSE_LENGTH]) -> Option<&[u8]> {
    if sense[0] & 0x7F != 0x72 {
        return None;
    }

    let mut offset = 8;

    while offset + 2 <= SENSE_LENGTH {
        let descriptor_type = sense[offset];
        let length = sense[offset + 1] as usize;

        if descriptor_type == 0x09 {
            let start = offset + 2;
            let end = start.checked_add(length)?;

            if end <= SENSE_LENGTH {
                return sense.get(start..end);
            }

            return None;
        }

        offset = offset.checked_add(2 + length)?;
    }

    None
}

#[allow(clippy::too_many_arguments)]
fn ata_cdb(
    protocol: u8,
    transfer_length: u8,
    check_condition: bool,
    from_device: bool,
    features: u16,
    count: u16,
    lba_low: u16,
    lba_mid: u16,
    lba_high: u16,
    device: u8,
    command: u8,
) -> [u8; 16] {
    let mut cdb = [0u8; 16];

    cdb[0] = ATA_PASS_THROUGH_16;
    cdb[1] = protocol << 1;
    cdb[2] = (u8::from(check_condition) << 5)
        | (u8::from(from_device) << 3)
        | (u8::from(transfer_length != 0) << 2)
        | transfer_length;
    cdb[3] = (features >> 8) as u8;
    cdb[4] = features as u8;
    cdb[5] = (count >> 8) as u8;
    cdb[6] = count as u8;
    cdb[7] = (lba_low >> 8) as u8;
    cdb[8] = lba_low as u8;
    cdb[9] = (lba_mid >> 8) as u8;
    cdb[10] = lba_mid as u8;
    cdb[11] = (lba_high >> 8) as u8;
    cdb[12] = lba_high as u8;
    cdb[13] = device;
    cdb[14] = command;

    cdb
}

fn sg_io(
    fd: libc::c_int,
    cdb: &[u8; 16],
    direction: libc::c_int,
    data: *mut u8,
    data_len: u32,
    sense: &mut [u8; SENSE_LENGTH],
) -> Option<SgOutcome> {
    let mut header: SgIoHdr = unsafe { std::mem::zeroed() };

    header.interface_id = libc::c_int::from(b'S');
    header.dxfer_direction = direction;
    header.cmd_len = cdb.len() as u8;
    header.mx_sb_len = SENSE_LENGTH as u8;
    header.dxfer_len = data_len;
    header.dxferp = data as *mut libc::c_void;
    header.cmdp = cdb.as_ptr() as *mut u8;
    header.sbp = sense.as_mut_ptr() as *mut libc::c_void;
    header.timeout = 5000;

    // SAFETY: header 字段完整，所有指针在 ioctl 调用期间有效。
    let result = unsafe { libc::ioctl(fd, SG_IO as _, &mut header) };

    if result < 0 {
        return None;
    }

    Some(SgOutcome {
        status: header.status,
        host_status: header.host_status,
        driver_status: header.driver_status,
    })
}

fn open_device(path: &Path) -> Option<OwnedFd> {
    let path = CString::new(path.as_os_str().to_str()?).ok()?;

    // SAFETY: path 是合法的 NUL 结尾 C 字符串。
    let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK) };

    if fd < 0 {
        None
    } else {
        // SAFETY: fd 是 open 返回的有效文件描述符。
        Some(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_ata_device_names() {
        assert!(is_ata("sda"));
        assert!(is_ata("sdb"));
        assert!(is_ata("hda"));
        assert!(!is_ata("nvme0n1"));
    }

    #[test]
    fn missing_device_is_unknown() {
        let state = power_state(Path::new(
            "/nonexistent-hs201p-test-device",
        ));

        assert_eq!(state, DiskPowerState::Unknown);
    }

    #[test]
    fn ata_status_descriptor_parses_valid_sense() {
        let mut sense = [0u8; SENSE_LENGTH];
        sense[0] = 0x72;
        sense[7] = 0x0E;
        sense[8] = 0x09;
        sense[9] = 0x0C;
        sense[12] = 0x00;

        let descriptor = ata_status_descriptor(&sense);
        assert!(descriptor.is_some());
        assert_eq!(descriptor.unwrap()[3], 0x00);
    }

    #[test]
    fn invalid_sense_returns_none() {
        let sense = [0u8; SENSE_LENGTH];
        assert!(ata_status_descriptor(&sense).is_none());
    }
}
