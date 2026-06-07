use core::sync::atomic::{AtomicU32, Ordering};
use alloc::vec::Vec;

pub const CAT_PHY: u32 = 1 << 0;
pub const CAT_NIC: u32 = 1 << 1;
pub const CAT_NET: u32 = 1 << 2;
pub const CAT_TCP: u32 = 1 << 3;
pub const CAT_UDP: u32 = 1 << 4;
pub const CAT_APIC: u32 = 1 << 5;
pub const CAT_IDE: u32 = 1 << 6;
pub const CAT_FAT: u32 = 1 << 7;
pub const CAT_SHELL: u32 = 1 << 8;
pub const CAT_INT: u32 = 1 << 9;
pub const CAT_MEM: u32 = 1 << 10;
pub const CAT_PCI: u32 = 1 << 11;
pub const CAT_AUTO: u32 = 1 << 12;

static LOG_MASK: AtomicU32 = AtomicU32::new(0xFFFF_FFFF);

pub fn init() {
    let cfg_data = match crate::filesystem::read_file("log.cfg") {
        Some(data) => data,
        None => {
            crate::serial_println!("[LOG] log.cfg not found, all logs enabled");
            return;
        }
    };
    
    let text = match core::str::from_utf8(&cfg_data) {
        Ok(s) => s,
        Err(_) => {
            crate::serial_println!("[LOG] log.cfg invalid UTF-8");
            return;
        }
    };
    
    let mut mask = 0xFFFF_FFFF;
    let mut count = 0;
    
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        
        let parts: Vec<&str> = line.split('=').collect();
        if parts.len() != 2 {
            continue;
        }
        
        let cat_name = parts[0].trim();
        let enabled = parts[1].trim() == "on";
        
        let bit = match cat_name {
            "PHY" => CAT_PHY,
            "NIC" => CAT_NIC,
            "NET" => CAT_NET,
            "TCP" => CAT_TCP,
            "UDP" => CAT_UDP,
            "APIC" => CAT_APIC,
            "IDE" => CAT_IDE,
            "FAT" => CAT_FAT,
            "SHELL" => CAT_SHELL,
            "INT" => CAT_INT,
            "MEM" => CAT_MEM,
            "PCI" => CAT_PCI,
            "AUTO" => CAT_AUTO,
            _ => 0,
        };
        
        if bit != 0 {
            if enabled {
                mask |= bit;
            } else {
                mask &= !bit;
            }
            count += 1;
        }
    }
    
    LOG_MASK.store(mask, Ordering::Relaxed);
    crate::serial_println!("[LOG] loaded {} rules from log.cfg (mask=0x{:08x})", count, mask);
}

pub fn enabled(cat: u32) -> bool {
    LOG_MASK.load(Ordering::Relaxed) & cat != 0
}

pub fn set(cat: u32, on: bool) {
    let mut mask = LOG_MASK.load(Ordering::Relaxed);
    if on {
        mask |= cat;
    } else {
        mask &= !cat;
    }
    LOG_MASK.store(mask, Ordering::Relaxed);
}

pub fn get_mask() -> u32 {
    LOG_MASK.load(Ordering::Relaxed)
}

pub fn category_name(cat: u32) -> &'static str {
    match cat {
        CAT_PHY   => "PHY",
        CAT_NIC   => "NIC",
        CAT_NET   => "NET",
        CAT_TCP   => "TCP",
        CAT_UDP   => "UDP",
        CAT_APIC  => "APIC",
        CAT_IDE   => "IDE",
        CAT_FAT   => "FAT",
        CAT_SHELL => "SHELL",
        CAT_INT   => "INT",
        CAT_MEM   => "MEM",
        CAT_PCI   => "PCI",
        CAT_AUTO  => "AUTO",
        _         => "???",
    }
}

#[macro_export]
macro_rules! klog {
    ($cat:expr, $($arg:tt)*) => {{
        if $crate::log::enabled($cat) {
            $crate::serial_print!("[{}] ", $crate::log::category_name($cat));
            $crate::serial_println!($($arg)*);
        }
    }};
}

#[macro_export]
macro_rules! klog_print {
    ($cat:expr, $($arg:tt)*) => {{
        if $crate::log::enabled($cat) {
            $crate::serial_print!("[{}] ", $crate::log::category_name($cat));
            $crate::serial_print!($($arg)*);
        }
    }};
}
