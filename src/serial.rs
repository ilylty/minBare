use spin::Mutex;
use uart_16550::SerialPort;

pub(crate) static SERIAL: Mutex<SerialPort> = Mutex::new(unsafe { SerialPort::new(0x3F8) });

pub fn init() {
    SERIAL.lock().init();
}

#[macro_export]
macro_rules! serial_print {
    ($($arg:tt)*) => {{
        let _ = core::fmt::Write::write_fmt(
            &mut *$crate::serial::SERIAL.lock(),
            core::format_args!($($arg)*),
        );
    }};
}

#[macro_export]
macro_rules! serial_println {
    () => { $crate::serial_print!("\n") };
    ($($arg:tt)*) => { $crate::serial_print!("{}\n", core::format_args!($($arg)*)) };
}
