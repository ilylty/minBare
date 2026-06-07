use alloc::vec::Vec;
use alloc::string::String;
use spin::Mutex;
use crate::fat16::{Fat16, DirEntry};
use crate::ide::IdeDrive;
use crate::serial_println;

static FS: Mutex<Option<Fat16>> = Mutex::new(None);

const IDE_BASE: u16 = 0x1F0;
const IDE_SLAVE: bool = true;

pub fn init() {
    let mut drive = match IdeDrive::new(IDE_BASE, IDE_SLAVE) {
        Some(d) => d,
        None => {
            serial_println!("[WARN] No IDE drive for FAT16");
            return;
        }
    };

    let mut sector = [0u8; 512];
    let is_fat16 = drive.read_sectors(0, 1, &mut sector)
        && sector[54..62] == *b"FAT16   "
        && sector[510] == 0x55
        && sector[511] == 0xAA;

    if is_fat16 {
        match crate::fat16::mount(drive) {
            Some(fs) => {
                *FS.lock() = Some(fs);
                return;
            }
            None => {
                serial_println!("[WARN] FAT16 mount failed, reformatting");
            }
        }
    }

    serial_println!("[FAT16] Formatting disk...");
    if !crate::fat16::format(&mut drive) {
        serial_println!("[ERR] Format failed");
        return;
    }

    let drive2 = IdeDrive::new(IDE_BASE, IDE_SLAVE);
    if let Some(d) = drive2 {
        if let Some(fs) = crate::fat16::mount(d) {
            *FS.lock() = Some(fs);
        }
    }
}

pub fn format_disk() -> bool {
    let mut guard = FS.lock();
    *guard = None;

    let mut drive = match IdeDrive::new(IDE_BASE, IDE_SLAVE) {
        Some(d) => d,
        None => return false,
    };

    if !crate::fat16::format(&mut drive) {
        return false;
    }

    if let Some(d) = IdeDrive::new(IDE_BASE, IDE_SLAVE) {
        if let Some(fs) = crate::fat16::mount(d) {
            *guard = Some(fs);
            return true;
        }
    }
    false
}

pub fn list(path: &str) -> Vec<DirEntry> {
    match FS.lock().as_mut() {
        Some(fs) => fs.list_dir(path),
        None => Vec::new(),
    }
}

pub fn read_file(path: &str) -> Option<Vec<u8>> {
    match FS.lock().as_mut() {
        Some(fs) => fs.read_file(path),
        None => None,
    }
}

pub fn write_file(path: &str, data: &[u8]) -> bool {
    match FS.lock().as_mut() {
        Some(fs) => fs.write_file(path, data),
        None => false,
    }
}

pub fn delete_file(path: &str) -> bool {
    match FS.lock().as_mut() {
        Some(fs) => fs.delete_file(path),
        None => false,
    }
}

pub fn mkdir(path: &str) -> bool {
    match FS.lock().as_mut() {
        Some(fs) => fs.mkdir(path),
        None => false,
    }
}

pub fn rmdir(path: &str) -> bool {
    match FS.lock().as_mut() {
        Some(fs) => fs.rmdir(path),
        None => false,
    }
}

pub fn cd(path: &str) -> bool {
    match FS.lock().as_mut() {
        Some(fs) => fs.cd(path),
        None => false,
    }
}

pub fn pwd() -> String {
    match FS.lock().as_ref() {
        Some(fs) => fs.pwd(),
        None => String::from("/"),
    }
}

pub fn sync() {
    if let Some(fs) = FS.lock().as_mut() {
        fs.sync();
    }
}

pub fn is_available() -> bool {
    FS.lock().is_some()
}
