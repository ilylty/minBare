use x86_64::instructions::port::Port;
use crate::serial_println;
use crate::klog;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const IA32_APIC_BASE_MSR: u32 = 0x1B;
const APIC_ENABLE: u64 = 0x800;

const IOAPIC_BASE: u64 = 0xFEC00000;

const LAPIC_TIMER_LVT: u32 = 0x320;
const LAPIC_TIMER_INIT: u32 = 0x380;
const LAPIC_TIMER_CURRENT: u32 = 0x390;
const LAPIC_TIMER_DIV: u32 = 0x3E0;

const LAPIC_TIMER_PERIODIC: u32 = 1 << 17;
const LAPIC_TIMER_MASKED: u32 = 1 << 16;

static mut PHYS_OFFSET: u64 = 0;
static TICKS_PER_MS: AtomicU64 = AtomicU64::new(0);
pub static SLEEP_DONE: AtomicBool = AtomicBool::new(false);

fn lapic_base() -> *mut u32 {
    let base = rdmsr(IA32_APIC_BASE_MSR) & !0xFFF;
    (unsafe { PHYS_OFFSET } + base) as *mut u32
}

fn lapic_read(reg: u32) -> u32 {
    unsafe { (lapic_base().add((reg / 4) as usize)).read_volatile() }
}

fn lapic_write(reg: u32, val: u32) {
    unsafe { (lapic_base().add((reg / 4) as usize)).write_volatile(val); }
}

fn ioapic_read(reg: u8) -> u32 {
    let base = unsafe { PHYS_OFFSET } + IOAPIC_BASE;
    klog!(crate::log::CAT_APIC, " read reg {} base={:#x}", reg, base);
    unsafe {
        let ptr = base as *mut u32;
        ptr.write_volatile(reg as u32);
        let val = ptr.add(4).read_volatile();
        klog!(crate::log::CAT_APIC, " read reg {} = {:#x}", reg, val);
        val
    }
}

fn ioapic_write(reg: u8, val: u32) {
    let base = unsafe { PHYS_OFFSET } + IOAPIC_BASE;
    klog!(crate::log::CAT_APIC, " write reg {} = {:#x} at base={:#x}", reg, val, base);
    unsafe {
        let ptr = base as *mut u32;
        ptr.write_volatile(reg as u32);
        ptr.add(4).write_volatile(val);
    }
}

fn ioapic_set_irq(irq: u8, vector: u8, dest: u8) {
    let reg = 0x10 + irq as u8 * 2;
    let low = vector as u32 | (0 << 8) | (0 << 11) | (0 << 13) | (0 << 15) | (0 << 16);
    let high = (dest as u32) << 24;
    klog!(crate::log::CAT_APIC, " set IRQ{}: vector={} low={:#x} high={:#x}", irq, vector, low, high);
    ioapic_write(reg, low);
    ioapic_write(reg + 1, high);
    let v = ioapic_read(reg);
    klog!(crate::log::CAT_APIC, " verify IRQ{} low={:#x}", irq, v);
}

pub fn route_irq(irq: u8, vector: u8) {
    ioapic_set_irq(irq, vector, 0);
}

pub fn route_pci_irq(irq: u8, vector: u8) {
    let reg = 0x10 + irq as u8 * 2;
    let active_low = 1 << 13;
    let level_triggered = 1 << 15;
    let low = vector as u32 | active_low | level_triggered;
    let high = 0;
    klog!(crate::log::CAT_APIC, " set PCI IRQ{}: vector={} low={:#x} high={:#x}", irq, vector, low, high);
    ioapic_write(reg, low);
    ioapic_write(reg + 1, high);
    let v = ioapic_read(reg);
    klog!(crate::log::CAT_APIC, " verify PCI IRQ{} low={:#x}", irq, v);
}

pub fn init(use_apic: &mut bool, phys_offset: u64) {
    klog!(crate::log::CAT_APIC, " init start phys_offset={:#x}", phys_offset);
    unsafe { PHYS_OFFSET = phys_offset; }

    if !check_apic_support() {
        klog!(crate::log::CAT_APIC, "[WARN] APIC not supported, using PIC");
        pic_init();
        return;
    }

    klog!(crate::log::CAT_APIC, " enabling xAPIC...");
    enable_xapic();

    klog!(crate::log::CAT_APIC, " masking PIC first...");
    let mut pic_data: Port<u8> = Port::new(0x21);
    let mut pic_data_slave: Port<u8> = Port::new(0xA1);
    unsafe {
        pic_data.write(0xFF);
        pic_data_slave.write(0xFF);
    }
    klog!(crate::log::CAT_APIC, " PIC masked");

    klog!(crate::log::CAT_APIC, " probing LAPIC...");
    let id = lapic_read(0x020);
    let ver = lapic_read(0x030);
    klog!(crate::log::CAT_APIC, " LAPIC ID={:#x} version={:#x}", id, ver);

    klog!(crate::log::CAT_APIC, " setting spurious vector...");
    lapic_write(0x0F0, 0x100 | 0xFF);
    let sp = lapic_read(0x0F0);
    klog!(crate::log::CAT_APIC, " spurious readback={:#x}", sp);

    klog!(crate::log::CAT_APIC, " probing...");
    let io_ver = ioapic_read(0x01);
    let io_id = ioapic_read(0x00);
    klog!(crate::log::CAT_APIC, " ID={:#x} version={:#x}", io_id, io_ver);

    klog!(crate::log::CAT_APIC, " routing IRQ0 (PIT)...");
    ioapic_set_irq(0, 0x20, 0);

    klog!(crate::log::CAT_APIC, " routing IRQ1 (keyboard)...");
    ioapic_set_irq(1, 0x21, 0);

    *use_apic = true;
    serial_println!("[OK] xAPIC + IOAPIC initialized");

    lapic_timer_calibrate();
    lapic_timer_set_periodic(10);
}

fn pic_init() {
    let mut cmd: Port<u8> = Port::new(0x20);
    let mut data: Port<u8> = Port::new(0x21);
    let mut cmd_slave: Port<u8> = Port::new(0xA0);
    let mut data_slave: Port<u8> = Port::new(0xA1);

    unsafe {
        cmd.write(0x11);
        cmd_slave.write(0x11);
        data.write(0x20);
        data_slave.write(0x28);
        data.write(0x04);
        data_slave.write(0x02);
        data.write(0x01);
        data_slave.write(0x01);
        data.write(0xFC);
        data_slave.write(0xFF);
    }
}

fn rdmsr(msr: u32) -> u64 {
    unsafe {
        let low: u32;
        let high: u32;
        core::arch::asm!("rdmsr", out("eax") low, out("edx") high, in("ecx") msr, options(nomem, nostack));
        (low as u64) | ((high as u64) << 32)
    }
}

fn wrmsr(msr: u32, value: u64) {
    unsafe {
        let low = value as u32;
        let high = (value >> 32) as u32;
        core::arch::asm!("wrmsr", in("ecx") msr, in("eax") low, in("edx") high, options(nostack));
    }
}

fn check_apic_support() -> bool {
    unsafe {
        let edx: u32;
        core::arch::asm!(
            "mov eax, 1",
            "cpuid",
            out("eax") _,
            out("ecx") _,
            out("edx") edx,
            options(nomem, nostack)
        );
        (edx & (1 << 9)) != 0
    }
}

fn enable_xapic() {
    let base = rdmsr(IA32_APIC_BASE_MSR);
    wrmsr(IA32_APIC_BASE_MSR, base | APIC_ENABLE);
}

pub fn eoi() {
    lapic_write(0x0B0, 0);
}

pub fn lapic_ticks_per_ms() -> u64 {
    TICKS_PER_MS.load(Ordering::Relaxed)
}

fn lapic_timer_calibrate() {
    klog!(crate::log::CAT_APIC, " calibrating...");

    x86_64::instructions::interrupts::disable();

    // save port 0x61 state
    let mut port61: Port<u8> = Port::new(0x61);
    let saved61: u8 = unsafe { port61.read() };

    // PIT channel 2: mode 0, lobyte/hibyte, binary; count = 11931 (~10ms)
    unsafe {
        let mut pit_cmd: Port<u8> = Port::new(0x43);
        pit_cmd.write(0xB0);
        let mut pit_data: Port<u8> = Port::new(0x42);
        pit_data.write(0x9B);
        pit_data.write(0x2E);
    }

    // enable gate for PIT channel 2
    unsafe { port61.write(saved61 | 1); }

    // APIC timer: divide by 16
    lapic_write(LAPIC_TIMER_DIV, 0x3);

    // APIC timer: max count (starts counting down)
    lapic_write(LAPIC_TIMER_INIT, 0xFFFF_FFFF);

    // wait for PIT channel 2 to finish (bit 5 goes high)
    loop {
        let val: u8 = unsafe { port61.read() };
        if val & (1 << 5) != 0 {
            break;
        }
    }

    let remaining = lapic_read(LAPIC_TIMER_CURRENT);
    let elapsed = 0xFFFF_FFFFu64 - remaining as u64;

    // restore PIT channel 2 gate
    unsafe { port61.write(saved61); }

    // ticks per ms = elapsed / 10
    let tpm = elapsed / 10;
    TICKS_PER_MS.store(tpm, Ordering::Relaxed);
    klog!(crate::log::CAT_APIC, " calibrated: {} ticks in ~10ms, {} ticks/ms", elapsed, tpm);

    x86_64::instructions::interrupts::enable();
}

pub fn lapic_timer_set_periodic(ms: u32) {
    let tpm = TICKS_PER_MS.load(Ordering::Relaxed);
    if tpm == 0 {
        klog!(crate::log::CAT_APIC, " not calibrated, skip");
        return;
    }
    let count = (ms as u64 * tpm) as u32;
    klog!(crate::log::CAT_APIC, " set periodic {}ms (count={})", ms, count);

    SLEEP_DONE.store(false, Ordering::Relaxed);
    lapic_write(LAPIC_TIMER_DIV, 0x3);
    // LVT: vector 0x22, periodic (bit 17), unmasked
    lapic_write(LAPIC_TIMER_LVT, 0x22 | LAPIC_TIMER_PERIODIC);
    lapic_write(LAPIC_TIMER_INIT, count);
}

pub fn lapic_timer_set_oneshot(ms: u32) {
    let tpm = TICKS_PER_MS.load(Ordering::Relaxed);
    if tpm == 0 {
        klog!(crate::log::CAT_APIC, " not calibrated, skip");
        return;
    }
    let count = (ms as u64 * tpm) as u32;

    SLEEP_DONE.store(false, Ordering::Relaxed);
    lapic_write(LAPIC_TIMER_DIV, 0x3);
    // LVT: vector 0x22, one-shot, unmasked
    lapic_write(LAPIC_TIMER_LVT, 0x22);
    lapic_write(LAPIC_TIMER_INIT, count);
}

pub fn lapic_timer_cancel() {
    // mask the timer
    lapic_write(LAPIC_TIMER_LVT, 0x22 | LAPIC_TIMER_MASKED);
    lapic_write(LAPIC_TIMER_INIT, 0);
}

pub fn sleep_ms(ms: u32) {
    let target = crate::interrupts::timestamp_ms() + ms as u64;
    while crate::interrupts::timestamp_ms() < target {
        x86_64::instructions::interrupts::enable_and_hlt();
    }
}
