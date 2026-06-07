use x86_64::structures::idt::{InterruptDescriptorTable, InterruptStackFrame, PageFaultErrorCode};
use x86_64::instructions::port::Port;
use crate::{serial_println, klog};
use crate::keyboard;
use crate::apic;
use core::sync::atomic::{AtomicU64, Ordering};

static mut IDT: InterruptDescriptorTable = InterruptDescriptorTable::new();
static mut USE_APIC: bool = false;
static TICK_COUNT: AtomicU64 = AtomicU64::new(0);

pub fn timestamp_ms() -> u64 {
    TICK_COUNT.load(Ordering::Relaxed)
}

pub fn init(phys_offset: u64) {
    unsafe {
        IDT.breakpoint.set_handler_fn(breakpoint_handler);
        IDT.page_fault.set_handler_fn(page_fault_handler);
        IDT[32].set_handler_fn(timer_handler);
        IDT[33].set_handler_fn(keyboard_handler);
        IDT[0x22].set_handler_fn(apic_timer_handler);
        IDT[0x2B].set_handler_fn(nic_handler);
        IDT.load();
    }

    unsafe { apic::init(&mut USE_APIC, phys_offset); }

    init_pit();

    enable_interrupts();
}

fn init_pit() {
    // PIT channel 0, mode 2 (rate generator), divisor = 65535 (~18.2Hz, 55ms period)
    // QEMU TCG hlt doesn't save host CPU; lower freq reduces host load
    unsafe {
        let mut cmd: Port<u8> = Port::new(0x43);
        cmd.write(0x34);
        let mut data: Port<u8> = Port::new(0x40);
        data.write(0xFF);
        data.write(0xFF);
    }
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

fn eoi() {
    if unsafe { USE_APIC } {
        apic::eoi();
    } else {
        unsafe {
            let mut port: Port<u8> = Port::new(0x20);
            port.write(0x20);
        }
    }
}

extern "x86-interrupt" fn timer_handler(_stack_frame: InterruptStackFrame) {
    if !unsafe { USE_APIC } {
        TICK_COUNT.fetch_add(55, Ordering::Relaxed);
    }
    eoi();
}

extern "x86-interrupt" fn nic_handler(_stack_frame: InterruptStackFrame) {
    crate::network::handle_nic_interrupt();
    eoi();
}

extern "x86-interrupt" fn keyboard_handler(_stack_frame: InterruptStackFrame) {
    keyboard::handle_irq1();
    eoi();
}

extern "x86-interrupt" fn apic_timer_handler(_stack_frame: InterruptStackFrame) {
    TICK_COUNT.fetch_add(10, Ordering::Relaxed);
    crate::apic::SLEEP_DONE.store(true, core::sync::atomic::Ordering::Relaxed);
    apic::eoi();
}

fn enable_interrupts() {
    x86_64::instructions::interrupts::enable();
}

extern "x86-interrupt" fn breakpoint_handler(stack_frame: InterruptStackFrame) {
    klog!(crate::log::CAT_INT, " Breakpoint at {:#x}", stack_frame.instruction_pointer);
}

extern "x86-interrupt" fn page_fault_handler(
    stack_frame: InterruptStackFrame,
    error_code: PageFaultErrorCode,
) {
    serial_println!("[PANIC] Page fault at {:#x}", stack_frame.instruction_pointer);
    serial_println!("[PANIC] Error code: {:?}", error_code);
    serial_println!("[PANIC] CR2: {:#x}", x86_64::registers::control::Cr2::read());
    loop {}
}


