#![no_std]
#![no_main]
#![feature(abi_x86_interrupt)]

extern crate alloc;

mod interrupts;
mod memory;
mod filesystem;
mod serial;
mod keyboard;
mod shell;
mod ide;
mod apic;
mod log;
mod fat16;
mod pci;
mod rtl8139;
mod network;

use core::panic::PanicInfo;
use bootloader::{entry_point, BootInfo};

entry_point!(kernel_main);

fn kernel_main(boot_info: &'static BootInfo) -> ! {
    serial::init();
    serial_println!("[OK] Serial initialized");

    let offset = boot_info.physical_memory_offset;
    serial_println!("[OK] physical memory offset = {:#x}", offset);

    interrupts::init(offset);
    serial_println!("[OK] IDT initialized");
    serial_println!("[OK] PIC remapped");

    memory::init(&boot_info.memory_map, offset);
    serial_println!("[OK] Heap allocated");

    ide::init_drives();

    filesystem::init();
    serial_println!("[OK] FAT16 ready");

    log::init();

    network::init();
    // auto_udp_debug_test();

    serial_println!("[OK] Kernel running");
    serial_println!("Type 'help' for commands");

    shell::init();
    loop {
        shell::poll_serial();
        shell::poll_accept();
        shell::poll_tcp();
        network::poll();
        x86_64::instructions::interrupts::enable_and_hlt();
    }
}

fn auto_udp_debug_test() {
    serial_println!("[AUTO] UDP debug test begin");
    serial_println!("[AUTO] Target host: 10.0.2.2:8888");
    serial_println!("[AUTO] Phase 1: warmup polls");

    for i in 0..3 {
        serial_println!("[AUTO] warmup poll {}", i);
        network::poll();
        apic::sleep_ms(100);
    }

    serial_println!("[AUTO] Phase 2: ARP priming UDP send");
    let ok0 = network::udp_send([10, 0, 2, 2], 8888, b"udp-test-prime");
    serial_println!("[AUTO] prime udp_send returned {}", ok0);

    serial_println!("[AUTO] Phase 3: ARP receive window");
    for i in 0..10 {
        serial_println!("[AUTO] arp poll {}", i);
        network::poll();
        apic::sleep_ms(100);
    }

    serial_println!("[AUTO] Phase 4: sending 100 UDP packets");
    let mut ok_count = 0u32;
    for i in 0..100u32 {
        let mut msg = [0u8; 32];
        let prefix = b"udp-test-";
        for j in 0..prefix.len() {
            msg[j] = prefix[j];
        }
        let hundreds = (i / 100) as u8;
        let tens = ((i / 10) % 10) as u8;
        let ones = (i % 10) as u8;
        msg[9] = b'0' + hundreds;
        msg[10] = b'0' + tens;
        msg[11] = b'0' + ones;

        serial_println!("[AUTO] send packet {} payload=udp-test-{}{}{}", i, msg[9] as char, msg[10] as char, msg[11] as char);
        if network::udp_send([10, 0, 2, 2], 8888, &msg[..12]) {
            ok_count += 1;
        }
        network::poll();
        apic::sleep_ms(20);
    }

    serial_println!("[AUTO] Phase 5: sent {}/100 packets, final polls", ok_count);
    for i in 0..10 {
        serial_println!("[AUTO] final poll {}", i);
        network::poll();
        apic::sleep_ms(100);
    }

    serial_println!("[AUTO] UDP debug test done, poweroff now");
    poweroff();
}

fn poweroff() -> ! {
    unsafe {
        let mut pm1a_cnt: x86_64::instructions::port::Port<u16> = x86_64::instructions::port::Port::new(0x604);
        pm1a_cnt.write(0x2000);
    }
    loop { x86_64::instructions::hlt(); }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    serial_println!("[PANIC] {}", info);
    loop {}
}
