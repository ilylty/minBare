use x86_64::instructions::port::Port;
use alloc::vec;
use alloc::vec::Vec;
use crate::klog;

const TX_BUF_SIZE: usize = 1536;
const RX_BUF_SIZE: usize = 8192 + 16;

const REG_IDR0: u16 = 0x00;
const REG_TSD0: u16 = 0x10;
const REG_TSAD0: u16 = 0x20;
const REG_RBSTART: u16 = 0x30;
const REG_CR: u16 = 0x37;
const REG_CAPR: u16 = 0x38;
const REG_IMR: u16 = 0x3C;
const REG_ISR: u16 = 0x3E;
const REG_TCR: u16 = 0x40;
const REG_RCR: u16 = 0x44;
const REG_CONFIG1: u16 = 0x52;

const CR_RESET: u8 = 0x10;
const CR_RE: u8 = 0x08;
const CR_TE: u8 = 0x04;
const CR_BUFE: u8 = 0x01;

const ISR_ROK: u16 = 0x0001;
const ISR_TOK: u16 = 0x0002;

pub struct RxQueue {
    packets: Vec<Vec<u8>>,
}

impl RxQueue {
    pub const fn new() -> Self {
        RxQueue { packets: Vec::new() }
    }

    pub fn push(&mut self, pkt: Vec<u8>) {
        if self.packets.len() < 128 {
            self.packets.push(pkt);
        }
    }

    pub fn pop(&mut self) -> Option<Vec<u8>> {
        if self.packets.is_empty() {
            None
        } else {
            Some(self.packets.remove(0))
        }
    }

    pub fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }
}

pub struct Rtl8139 {
    io_base: u16,
    mac: [u8; 6],
    rx_buf_ptr: *mut u8,
    rx_offset: usize,
    tx_cur: usize,
    tx_phys: [u32; 4],
    tx_ptrs: [*mut u8; 4],
}

pub fn init(pci: &crate::pci::PciDevice) -> Option<Rtl8139> {
    let io_base = pci.io_base;
    klog!(crate::log::CAT_NIC, " init io_base={:#x}", io_base);

    unsafe { Port::<u8>::new(io_base + REG_CONFIG1).write(0x00); }
    unsafe { Port::<u8>::new(io_base + REG_CR).write(CR_RESET); }

    let mut timeout = 1000u32;
    loop {
        let cr: u8 = unsafe { Port::<u8>::new(io_base + REG_CR).read() };
        if cr & CR_RESET == 0 {
            break;
        }
        timeout -= 1;
        if timeout == 0 {
            klog!(crate::log::CAT_NIC, " reset timeout");
            return None;
        }
        spin_loop_hint();
    }

    let rx_frame = match crate::memory::allocate_contiguous_frames(3) {
        Some(f) => f,
        None => {
            klog!(crate::log::CAT_NIC, " failed to allocate RX DMA pages");
            return None;
        }
    };
    let buf_phys = rx_frame.start_address().as_u64();
    let aligned_ptr = crate::memory::phys_to_virt(buf_phys) as *mut u8;
    unsafe { core::ptr::write_bytes(aligned_ptr, 0, RX_BUF_SIZE); }
    let buf_addr = buf_phys as u32;
    klog!(crate::log::CAT_NIC, " RX buffer virt={:#x} phys={:#x} size={}", aligned_ptr as u64, buf_phys, RX_BUF_SIZE);
    unsafe { Port::<u32>::new(io_base + REG_RBSTART).write(buf_addr); }

    let rcr: u32 = 0x0000_000F | (1 << 7) | (7 << 13);
    klog!(crate::log::CAT_NIC, " RCR={:#x}", rcr);
    unsafe { Port::<u32>::new(io_base + REG_RCR).write(rcr); }

    let tcr: u32 = (6 << 8) | (3 << 24);
    klog!(crate::log::CAT_NIC, " TCR={:#x}", tcr);
    unsafe { Port::<u32>::new(io_base + REG_TCR).write(tcr); }

    unsafe { Port::<u16>::new(io_base + REG_IMR).write(ISR_ROK | ISR_TOK); }
    unsafe { Port::<u8>::new(io_base + REG_CR).write(CR_RE | CR_TE); }
    let cr_after: u8 = unsafe { Port::<u8>::new(io_base + REG_CR).read() };
    klog!(crate::log::CAT_NIC, " CR after enable={:#x}", cr_after);

    let mut mac = [0u8; 6];
    for i in 0..6 {
        mac[i] = unsafe { Port::<u8>::new(io_base + REG_IDR0 + i as u16).read() };
    }

    klog!(crate::log::CAT_NIC,
        "MAC={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    );
    klog!(crate::log::CAT_NIC, " ready");

    let mut tx_phys = [0u32; 4];
    let mut tx_ptrs = [core::ptr::null_mut(); 4];
    for i in 0..4 {
        let frame = match crate::memory::allocate_contiguous_frames(1) {
            Some(f) => f,
            None => {
                klog!(crate::log::CAT_NIC, " failed to allocate TX{} DMA page", i);
                return None;
            }
        };
        let phys = frame.start_address().as_u64();
        let ptr = crate::memory::phys_to_virt(phys) as *mut u8;
        unsafe { core::ptr::write_bytes(ptr, 0, TX_BUF_SIZE); }
        tx_phys[i] = phys as u32;
        tx_ptrs[i] = ptr;
        klog!(crate::log::CAT_NIC, " TX{} buffer virt={:#x} phys={:#x}", i, ptr as u64, phys);
    }

    Some(Rtl8139 {
        io_base,
        mac,
        rx_buf_ptr: aligned_ptr,
        rx_offset: 0,
        tx_cur: 0,
        tx_phys,
        tx_ptrs,
    })
}

pub fn handle_interrupt(device: &mut Rtl8139, queue: &mut RxQueue) {
    let isr: u16 = unsafe { Port::<u16>::new(device.io_base + REG_ISR).read() };
    if isr == 0 || isr == 0xFFFF {
        return;
    }

    klog!(crate::log::CAT_NIC, " IRQ ISR={:#x}", isr);
    unsafe { Port::<u16>::new(device.io_base + REG_ISR).write(isr); }

    if isr & ISR_ROK != 0 {
        while receive_one(device, queue) {}
    }

    if isr & ISR_TOK != 0 {
        for i in 0..4 {
            let tsd: u32 = unsafe { Port::<u32>::new(device.io_base + REG_TSD0 + (i as u16) * 4).read() };
            if tsd & (1 << 15) != 0 {
                if tsd & (1 << 14) == 0 {
                    klog!(crate::log::CAT_NIC, " TX{} error: {:#x}", i, tsd);
                }
            }
        }
    }
}

fn receive_one(device: &mut Rtl8139, queue: &mut RxQueue) -> bool {
    let cr: u8 = unsafe { Port::<u8>::new(device.io_base + REG_CR).read() };
    if cr & CR_BUFE != 0 {
        return false;
    }

    klog!(crate::log::CAT_NIC, " RX pending offset={}", device.rx_offset);
    let header_ptr = unsafe { device.rx_buf_ptr.add(device.rx_offset) } as *const u16;
    let rx_status = unsafe { header_ptr.read_unaligned() };
    if rx_status & 0x0001 == 0 {
        return false;
    }

    let rx_len = unsafe { header_ptr.add(1).read_unaligned() } as usize;
    klog!(crate::log::CAT_NIC, " RX header status={:#x} len={}", rx_status, rx_len);
    if rx_len < 60 || rx_len > 1536 {
        device.rx_offset = 0;
        unsafe { Port::<u16>::new(device.io_base + REG_CAPR).write(0); }
        return false;
    }

    let data_ptr = unsafe { (header_ptr as *const u8).add(4) };
    let payload_len = rx_len - 4;
    let mut packet = vec![0u8; payload_len];
    unsafe {
        core::ptr::copy_nonoverlapping(data_ptr, packet.as_mut_ptr(), payload_len);
    }

    queue.push(packet);
    klog!(crate::log::CAT_NIC, " RX queued payload_len={} next_offset={}", payload_len, device.rx_offset);

    device.rx_offset = (device.rx_offset + rx_len + 4 + 3) & !3;
    device.rx_offset %= RX_BUF_SIZE;
    let capr = (device.rx_offset as u16).wrapping_sub(16);
    unsafe { Port::<u16>::new(device.io_base + REG_CAPR).write(capr); }

    true
}

pub fn send(device: &mut Rtl8139, data: &[u8]) -> bool {
    let tx_id = device.tx_cur;
    device.tx_cur = (device.tx_cur + 1) % 4;

    let tsd_addr = device.io_base + REG_TSD0 + (tx_id as u16) * 4;
    let tsad_addr = device.io_base + REG_TSAD0 + (tx_id as u16) * 4;

    let tsd_status = unsafe { Port::<u32>::new(tsd_addr).read() };
    klog!(crate::log::CAT_NIC, " TX{} attempt: tsd_status={:#x} len={}", tx_id, tsd_status, data.len());

    let buf = unsafe { core::slice::from_raw_parts_mut(device.tx_ptrs[tx_id], TX_BUF_SIZE) };
    let copy_len = core::cmp::min(core::cmp::max(data.len(), 60), TX_BUF_SIZE);
    for b in buf.iter_mut().take(copy_len) {
        *b = 0;
    }
    let input_len = core::cmp::min(data.len(), copy_len);
    buf[..input_len].copy_from_slice(&data[..input_len]);

    let phys_addr = device.tx_phys[tx_id] as u64;
    let size = copy_len as u32;

    klog!(crate::log::CAT_NIC, " TX{} DMA: virt={:#x} phys={:#x} size={}", tx_id, buf.as_ptr() as u64, phys_addr, size);

    unsafe { 
        Port::<u32>::new(tsad_addr).write(phys_addr as u32);
        Port::<u32>::new(tsd_addr).write(size & 0x1FFF);
    }

    let tsad_after: u32 = unsafe { Port::<u32>::new(tsad_addr).read() };
    let tsd_after: u32 = unsafe { Port::<u32>::new(tsd_addr).read() };
    klog!(crate::log::CAT_NIC, " TX{} command written TSAD={:#x} TSD={:#x}", tx_id, tsad_after, tsd_after);

    let mut timeout = 2000u32;
    loop {
        let tsd = unsafe { Port::<u32>::new(tsd_addr).read() };
        if tsd & (1 << 15) != 0 {
            klog!(crate::log::CAT_NIC, " TX{} complete TSD={:#x}", tx_id, tsd);
            break;
        }
        timeout -= 1;
        if timeout == 0 {
            klog!(crate::log::CAT_NIC, " TX{} post-send wait timeout TSD={:#x}", tx_id, tsd);
            break;
        }
        spin_loop_hint();
    }
    true
}

pub fn mac(device: &Rtl8139) -> [u8; 6] {
    device.mac
}

fn spin_loop_hint() {
    for _ in 0..1000 {
        core::hint::spin_loop();
    }
}
