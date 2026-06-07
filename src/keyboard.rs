use spin::Mutex;

static LAST_KEY: Mutex<Option<u8>> = Mutex::new(None);
static SHIFT: Mutex<bool> = Mutex::new(false);

const KEY_MAP: &[(u8, char, char)] = &[
    (0x10, 'q', 'Q'), (0x11, 'w', 'W'), (0x12, 'e', 'E'),
    (0x13, 'r', 'R'), (0x14, 't', 'T'), (0x15, 'y', 'Y'),
    (0x16, 'u', 'U'), (0x17, 'i', 'I'), (0x18, 'o', 'O'),
    (0x19, 'p', 'P'), (0x1e, 'a', 'A'), (0x1f, 's', 'S'),
    (0x20, 'd', 'D'), (0x21, 'f', 'F'), (0x22, 'g', 'G'),
    (0x23, 'h', 'H'), (0x24, 'j', 'J'), (0x25, 'k', 'K'),
    (0x26, 'l', 'L'), (0x2c, 'z', 'Z'), (0x2d, 'x', 'X'),
    (0x2e, 'c', 'C'), (0x2f, 'v', 'V'), (0x30, 'b', 'B'),
    (0x31, 'n', 'N'), (0x32, 'm', 'M'),
    (0x02, '1', '!'), (0x03, '2', '@'), (0x04, '3', '#'),
    (0x05, '4', '$'), (0x06, '5', '%'), (0x07, '6', '^'),
    (0x08, '7', '&'), (0x09, '8', '*'), (0x0a, '9', '('),
    (0x0b, '0', ')'),
    (0x0c, '-', '_'), (0x0d, '=', '+'),
    (0x1a, '[', '{'), (0x1b, ']', '}'),
    (0x2b, '\\', '|'),
    (0x27, ';', ':'), (0x28, '\'', '"'),
    (0x33, ',', '<'), (0x34, '.', '>'), (0x35, '/', '?'),
    (0x29, '`', '~'),
    (0x39, ' ', ' '),
    (0x1c, '\n', '\n'), (0x0e, '\x7f', '\x7f'),
    (0x0f, '\t', '\t'),
];

fn scancode_to_char(scancode: u8) -> Option<char> {
    let shifted = *SHIFT.lock();
    for &(code, lower, upper) in KEY_MAP {
        if code == scancode {
            return Some(if shifted { upper } else { lower });
        }
    }
    None
}

pub fn handle_irq1() {
    let scancode = unsafe { x86_64::instructions::port::Port::new(0x60).read() };

    match scancode {
        0x2a | 0x36 => *SHIFT.lock() = true,
        0xaa | 0xb6 => *SHIFT.lock() = false,
        code if code < 0x80 => {
            if let Some(c) = scancode_to_char(code) {
                *LAST_KEY.lock() = Some(c as u8);
            }
        }
        _ => {}
    }
}

pub fn pop_key() -> Option<u8> {
    LAST_KEY.lock().take()
}
