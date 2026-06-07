use x86_64::instructions::port::Port;
use crate::klog;

pub const PCI_CONFIG_ADDRESS: u16 = 0xCF8;
pub const PCI_CONFIG_DATA: u16 = 0xCFC;

pub fn read_config32(bus: u8, device: u8, function: u8, offset: u8) -> u32 {
    let address: u32 = (1u32 << 31)
        | ((bus as u32) << 16)
        | ((device as u32) << 11)
        | ((function as u32) << 8)
        | ((offset as u32) & 0xFC);
    unsafe {
        let mut addr_port: Port<u32> = Port::new(PCI_CONFIG_ADDRESS);
        let mut data_port: Port<u32> = Port::new(PCI_CONFIG_DATA);
        addr_port.write(address);
        data_port.read()
    }
}

pub fn read_config16(bus: u8, device: u8, function: u8, offset: u8) -> u16 {
    let val = read_config32(bus, device, function, offset & 0xFC);
    ((val >> ((offset & 2) * 8)) & 0xFFFF) as u16
}

pub fn write_config16(bus: u8, device: u8, function: u8, offset: u8, value: u16) {
    let address: u32 = (1u32 << 31)
        | ((bus as u32) << 16)
        | ((device as u32) << 11)
        | ((function as u32) << 8)
        | ((offset as u32) & 0xFC);
    unsafe {
        let mut addr_port: Port<u32> = Port::new(PCI_CONFIG_ADDRESS);
        let mut data_port: Port<u32> = Port::new(PCI_CONFIG_DATA);
        addr_port.write(address);
        let mut current = data_port.read();
        let shift = (offset & 2) * 8;
        current &= !(0xFFFF << shift);
        current |= (value as u32) << shift;
        addr_port.write(address);
        data_port.write(current);
    }
}

#[derive(Debug, Clone)]
pub struct PciDevice {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub class_code: u8,
    pub subclass: u8,
    pub io_base: u16,
    pub interrupt_line: u8,
}

pub fn find_rtl8139() -> Option<PciDevice> {
    for bus in 0..=255u16 {
        for device in 0..32u8 {
            for function in 0..8u8 {
                let vendor_device = read_config32(bus as u8, device, function, 0x00);
                let vendor_id = (vendor_device & 0xFFFF) as u16;
                let device_id = ((vendor_device >> 16) & 0xFFFF) as u16;

                if vendor_id == 0xFFFF {
                    continue;
                }

                if vendor_id == 0x10EC && device_id == 0x8139 {
                    let bar0 = read_config32(bus as u8, device, function, 0x10);
                    let io_base = (bar0 & 0xFFFC) as u16;

                    let mut cmd = read_config16(bus as u8, device, function, 0x04);
                    cmd |= 0x0001;
                    cmd |= 0x0004;
                    write_config16(bus as u8, device, function, 0x04, cmd);

                    let class_rev = read_config32(bus as u8, device, function, 0x08);
                    let class_code = ((class_rev >> 24) & 0xFF) as u8;
                    let subclass = ((class_rev >> 16) & 0xFF) as u8;

                    let int_line_pin = read_config32(bus as u8, device, function, 0x3C);
                    let interrupt_line = (int_line_pin & 0xFF) as u8;

                    klog!(crate::log::CAT_PCI,
                        "RTL8139 found: bus={} dev={} func={} io={:#x} irq={}",
                        bus, device, function, io_base, interrupt_line
                    );

                    return Some(PciDevice {
                        bus: bus as u8,
                        device,
                        function,
                        vendor_id,
                        device_id,
                        class_code,
                        subclass,
                        io_base,
                        interrupt_line,
                    });
                }
            }
        }
    }
    None
}

pub fn scan_all() -> [(u8, u8, u8, u16, u16, u8, u8); 32] {
    let mut results: [(u8, u8, u8, u16, u16, u8, u8); 32] = [(0, 0, 0, 0, 0, 0, 0); 32];
    let mut count = 0;

    for device in 0..32u8 {
        for function in 0..8u8 {
            let vendor_device = read_config32(0, device, function, 0x00);
            let vendor_id = (vendor_device & 0xFFFF) as u16;
            let device_id = ((vendor_device >> 16) & 0xFFFF) as u16;

            if vendor_id == 0xFFFF {
                continue;
            }

            let class_rev = read_config32(0, device, function, 0x08);
            let class_code = ((class_rev >> 24) & 0xFF) as u8;
            let subclass = ((class_rev >> 16) & 0xFF) as u8;

            if count < 32 {
                results[count] = (0, device, function, vendor_id, device_id, class_code, subclass);
                count += 1;
            }
        }
    }

    results
}
