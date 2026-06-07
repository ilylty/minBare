use x86_64::instructions::port::Port;
use crate::{klog, serial_println};

const DATA: u16 = 0;
const ERROR: u16 = 1;
const SECTOR_COUNT: u16 = 2;
const LBA_LOW: u16 = 3;
const LBA_MID: u16 = 4;
const LBA_HIGH: u16 = 5;
const DRIVE_HEAD: u16 = 6;
const STATUS: u16 = 7;
const CONTROL: u16 = 0x206;

const STATUS_BSY: u8 = 0x80;
const STATUS_DRDY: u8 = 0x40;
const STATUS_DRQ: u8 = 0x08;
const STATUS_ERR: u8 = 0x01;

const CMD_READ: u8 = 0x20;
const CMD_WRITE: u8 = 0x30;
const CMD_IDENTIFY: u8 = 0xEC;

#[derive(Clone, Copy, Debug)]
pub struct IdeDrive {
    base: u16,
    slave: bool,
}

impl IdeDrive {
    pub fn new(base: u16, slave: bool) -> Option<Self> {
        let mut drive = IdeDrive { base, slave };
        if drive.identify() {
            Some(drive)
        } else {
            None
        }
    }

    fn read(&mut self, reg: u16) -> u8 {
        unsafe { Port::new(self.base + reg).read() }
    }

    fn write(&mut self, reg: u16, val: u8) {
        unsafe { Port::new(self.base + reg).write(val) }
    }

    fn poll(&mut self) -> bool {
        for _ in 0..20_000_000 {
            let status = self.read(STATUS);
            if status & STATUS_BSY == 0 {
                if status & STATUS_ERR != 0 {
                    let err_reg = self.read(ERROR);
                    klog!(crate::log::CAT_IDE, " poll ERR status={:#x} error={:#x}", status, err_reg);
                    return false;
                }
                return true;
            }
        }
        klog!(crate::log::CAT_IDE, " poll timeout");
        false
    }

    fn poll_drq(&mut self) -> bool {
        for _ in 0..20_000_000 {
            let status = self.read(STATUS);
            if status & STATUS_BSY == 0 && status & STATUS_DRQ != 0 {
                return true;
            }
            if status & STATUS_ERR != 0 {
                klog!(crate::log::CAT_IDE, " poll_drq ERR status={:#x}", status);
                return false;
            }
        }
        klog!(crate::log::CAT_IDE, " poll_drq timeout");
        false
    }

    fn identify(&mut self) -> bool {
        let head = if self.slave { 0xF0 } else { 0xE0 };
        self.write(DRIVE_HEAD, head);
        self.write(SECTOR_COUNT, 0);
        self.write(LBA_LOW, 0);
        self.write(LBA_MID, 0);
        self.write(LBA_HIGH, 0);
        self.write(STATUS, CMD_IDENTIFY);

        let status = self.read(STATUS);
        if status == 0 {
            return false;
        }
        if !self.poll_drq() {
            return false;
        }
        let mut data_port: Port<u16> = Port::new(self.base + DATA);
        for _ in 0..256 {
            let _: u16 = unsafe { data_port.read() };
        }
        true
    }

    pub fn read_sectors(&mut self, lba: u64, count: u16, buf: &mut [u8]) -> bool {
        let head = if self.slave { 0xF0 } else { 0xE0 };

        self.write(DRIVE_HEAD, head | (((lba >> 24) & 0x0F) as u8));
        self.write(SECTOR_COUNT, count as u8);
        self.write(LBA_LOW, (lba & 0xFF) as u8);
        self.write(LBA_MID, ((lba >> 8) & 0xFF) as u8);
        self.write(LBA_HIGH, ((lba >> 16) & 0xFF) as u8);
        self.write(STATUS, CMD_READ);

        for s in 0..count as usize {
            if !self.poll_drq() {
                return false;
            }
            let mut data_port: Port<u16> = Port::new(self.base + DATA);
            for w in 0..256 {
                let val: u16 = unsafe { data_port.read() };
                let off = s * 512 + w * 2;
                buf[off] = (val & 0xFF) as u8;
                buf[off + 1] = (val >> 8) as u8;
            }
        }
        true
    }

    pub fn write_sectors(&mut self, lba: u64, count: u16, buf: &[u8]) -> bool {
        let head = if self.slave { 0xF0 } else { 0xE0 };

        self.write(DRIVE_HEAD, head | (((lba >> 24) & 0x0F) as u8));
        self.write(SECTOR_COUNT, count as u8);
        self.write(LBA_LOW, (lba & 0xFF) as u8);
        self.write(LBA_MID, ((lba >> 8) & 0xFF) as u8);
        self.write(LBA_HIGH, ((lba >> 16) & 0xFF) as u8);
        self.write(STATUS, CMD_WRITE);

        for _ in 0..4 { self.read(STATUS); }

        for s in 0..count as usize {
            if !self.poll_drq() {
                return false;
            }
            let mut data_port: Port<u16> = Port::new(self.base + DATA);
            for w in 0..256 {
                let off = s * 512 + w * 2;
                let val = (buf[off] as u16) | ((buf[off + 1] as u16) << 8);
                unsafe { data_port.write(val); }
            }
        }
        self.poll()
    }
}

pub fn init_drives() {
    if IdeDrive::new(0x1F0, false).is_some() {
        serial_println!("[OK] IDE primary master");
    }
    if IdeDrive::new(0x1F0, true).is_some() {
        serial_println!("[OK] IDE primary slave");
    }
    if IdeDrive::new(0x170, false).is_some() {
        serial_println!("[OK] IDE secondary master");
    }
    if IdeDrive::new(0x170, true).is_some() {
        serial_println!("[OK] IDE secondary slave");
    }
}
