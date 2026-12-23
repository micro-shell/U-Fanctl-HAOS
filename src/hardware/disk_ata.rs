#![allow(unsafe_code)]

use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;

use crate::hardware::smart_data;

const SG_IO: libc::c_ulong = 0x2285;
const SG_DXFER_NONE: libc::c_int = -1;
const SG_DXFER_FROM_DEV: libc::c_int = -3;

// Keep ATA pass-through disabled until hardware-specific validation.
const ALLOW_ATA_SG_IO: bool = false;

const ATA_PASS_THROUGH_16: u8 = 0x85;
const ATA_PROTOCOL_NON_DATA: u8 = 2;
const ATA_PROTOCOL_PIO_DATA_IN: u8 = 3;

const ATA_CHECK_POWER_MODE: u8 = 0xE5;
const ATA_SMART_READ_DATA: u8 = 0xB0;
const SMART_FEATURE: u16 = 0xD0;
const SMART_LBA_MID: u16 = 0x4F;
const SMART_LBA_HIGH: u16 = 0xC2;

const SENSE_LENGTH: usize = 32;
const ATA_RETURN_DESCRIPTOR: u8 = 0x09;
const ATA_RETURN_DESCRIPTOR_LENGTH: usize = 12;

const ATA_STATUS_ERR: u8 = 0x01;
const ATA_STATUS_DF: u8 = 0x20;
const ATA_STATUS_BSY: u8 = 0x80;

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
    sense_len: usize,
}

pub fn is_ata(name: &str) -> bool {
    name.starts_with("sd") || name.starts_with("hd")
}

pub fn power_state(device: &Path) -> DiskPowerState {
    if !ALLOW_ATA_SG_IO {
        return DiskPowerState::Unknown;
    }

    match is_sleeping(device) {
        Some(true) => DiskPowerState::Sleeping,
        Some(false) => DiskPowerState::Awake,
        None => DiskPowerState::Unknown,
    }
}

pub fn is_sleeping(device: &Path) -> Option<bool> {
    if !ALLOW_ATA_SG_IO {
        return None;
    }

    let fd = open_device(device)?;
    let mode = check_power_mode(fd.as_raw_fd())?;

    match classify_power_mode(mode) {
        DiskPowerState::Sleeping => Some(true),
        DiskPowerState::Awake => Some(false),
        DiskPowerState::Unknown => None,
    }
}

pub fn read_smart_temperature(device: &Path) -> Option<f64> {
    if !ALLOW_ATA_SG_IO {
        return None;
    }

    let fd = open_device(device)?;
    let mode = check_power_mode(fd.as_raw_fd())?;

    if classify_power_mode(mode) != DiskPowerState::Awake {
        return None;
    }

    read_smart_data(fd.as_raw_fd())
}

fn classify_power_mode(mode: u8) -> DiskPowerState {
    match mode {
        0x00 | 0x80 => DiskPowerState::Sleeping,
        0xFF => DiskPowerState::Awake,
        _ => DiskPowerState::Unknown,
    }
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

    if outcome.status != 0 || outcome.host_status != 0 || outcome.driver_status != 0 {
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

    let outcome = sg_io(fd, &cdb, SG_DXFER_NONE, std::ptr::null_mut(), 0, &mut sense)?;

    if outcome.host_status != 0 {
        return None;
    }

    if outcome.status != 0 && outcome.status != 0x02 {
        return None;
    }

    if outcome.driver_status != 0 && outcome.driver_status & 0x0F != 0x08 {
        return None;
    }

    let descriptor = ata_status_descriptor(&sense, outcome.sense_len)?;
    let ata_status = descriptor[11];

    if ata_status & (ATA_STATUS_ERR | ATA_STATUS_DF | ATA_STATUS_BSY) != 0 {
        return None;
    }

    Some(descriptor[3])
}

fn ata_status_descriptor(
    sense: &[u8; SENSE_LENGTH],
    sense_len: usize,
) -> Option<&[u8]> {
    if sense_len < 8 || sense_len > SENSE_LENGTH {
        return None;
    }

    let response_code = sense[0] & 0x7F;

    if response_code != 0x72 && response_code != 0x73 {
        return None;
    }

    let additional_length = sense[7] as usize;
    let valid_end = 8usize.checked_add(additional_length)?;

    if valid_end > sense_len {
        return None;
    }

    let mut offset = 8;

    while offset + 2 <= valid_end {
        let descriptor_type = sense[offset];
        let length = sense[offset + 1] as usize;

        let start = offset + 2;
        let end = start.checked_add(length)?;

        if end > valid_end {
            return None;
        }

        if descriptor_type == ATA_RETURN_DESCRIPTOR {
            if length < ATA_RETURN_DESCRIPTOR_LENGTH {
                return None;
            }

            return sense.get(start..end);
        }

        offset = end;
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

    // SAFETY: all pointers remain valid during this ioctl call.
    let result = unsafe { libc::ioctl(fd, SG_IO as _, &mut header) };

    if result < 0 {
        return None;
    }

    Some(SgOutcome {
        status: header.status,
        host_status: header.host_status,
        driver_status: header.driver_status,
        sense_len: header.sb_len_wr as usize,
    })
}

fn open_device(path: &Path) -> Option<OwnedFd> {
    let path = CString::new(path.as_os_str().to_str()?).ok()?;

    // SAFETY: path is a valid NUL-terminated C string.
    let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK) };

    if fd < 0 {
        None
    } else {
        // SAFETY: fd was returned by open().
        Some(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_sense(mode: u8) -> [u8; SENSE_LENGTH] {
        let mut sense = [0u8; SENSE_LENGTH];

        sense[0] = 0x72;
        sense[7] = 0x0E;
        sense[8] = ATA_RETURN_DESCRIPTOR;
        sense[9] = ATA_RETURN_DESCRIPTOR_LENGTH as u8;
        sense[13] = mode;
        sense[21] = 0x50;

        sense
    }

    #[test]
    fn recognizes_ata_device_names() {
        assert!(is_ata("sda"));
        assert!(is_ata("sdb"));
        assert!(is_ata("hda"));
        assert!(!is_ata("nvme0n1"));
    }

    #[test]
    fn missing_device_is_unknown() {
        assert_eq!(
            power_state(Path::new("/nonexistent-hs201p-test-device")),
            DiskPowerState::Unknown
        );
    }

    #[test]
    fn ata_sg_io_is_disabled() {
        assert!(!ALLOW_ATA_SG_IO);

        assert_eq!(
            power_state(Path::new("/dev/sda")),
            DiskPowerState::Unknown
        );

        assert_eq!(is_sleeping(Path::new("/dev/sda")), None);
        assert_eq!(read_smart_temperature(Path::new("/dev/sda")), None);
    }

    #[test]
    fn classifies_known_power_modes() {
        assert_eq!(classify_power_mode(0x00), DiskPowerState::Sleeping);
        assert_eq!(classify_power_mode(0x80), DiskPowerState::Sleeping);
        assert_eq!(classify_power_mode(0xFF), DiskPowerState::Awake);
        assert_eq!(classify_power_mode(0x12), DiskPowerState::Unknown);
    }

    #[test]
    fn parses_valid_ata_descriptor() {
        let sense = valid_sense(0xFF);
        let descriptor = ata_status_descriptor(&sense, 22).unwrap();

        assert_eq!(descriptor[3], 0xFF);
        assert_eq!(descriptor[11], 0x50);
    }

    #[test]
    fn rejects_truncated_sense() {
        let sense = valid_sense(0xFF);
        assert!(ata_status_descriptor(&sense, 12).is_none());
    }

    #[test]
    fn rejects_invalid_response_code() {
        let mut sense = valid_sense(0xFF);
        sense[0] = 0x70;

        assert!(ata_status_descriptor(&sense, 22).is_none());
    }

    #[test]
    fn rejects_short_ata_descriptor() {
        let mut sense = valid_sense(0xFF);
        sense[9] = 4;

        assert!(ata_status_descriptor(&sense, 22).is_none());
    }

    #[test]
    fn rejects_invalid_additional_length() {
        let mut sense = valid_sense(0xFF);
        sense[7] = 30;

        assert!(ata_status_descriptor(&sense, 22).is_none());
    }
}
