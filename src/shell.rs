use crate::keyboard;
use crate::filesystem;
use crate::memory;
use crate::ide;
use crate::network;
use crate::klog;
use alloc::vec;
use alloc::vec::Vec;
use alloc::string::{String, ToString};
use spin::Mutex;
use core::sync::atomic::{AtomicU16, Ordering};

const LINE_BUF_SIZE: usize = 256;
const SCROLLBACK_MAX: usize = 4096;

static CURRENT_SESSION_ID: AtomicU16 = AtomicU16::new(0);
static SERIAL_VIEWING: AtomicU16 = AtomicU16::new(0);
static CURRENT_CHANNEL: Mutex<Option<ChannelTarget>> = Mutex::new(None);
static SESSIONS: Mutex<Vec<ShellSession>> = Mutex::new(Vec::new());

#[derive(Clone, Debug)]
enum ChannelTarget {
    Serial,
    Tcp(u16),
}

struct LineBuffer {
    buf: [u8; LINE_BUF_SIZE],
    len: usize,
}

impl LineBuffer {
    const fn new() -> Self {
        LineBuffer { buf: [0; LINE_BUF_SIZE], len: 0 }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }

    fn clear(&mut self) {
        self.len = 0;
    }
}

fn process_char(line: &mut LineBuffer, c: u8) -> (bool, Vec<u8>) {
    if c == b'\n' || c == b'\r' {
        line.buf[line.len] = 0;
        return (true, b"\r\n".to_vec());
    }
    if c == b'\x7f' {
        if line.len > 0 {
            line.len -= 1;
            return (false, vec![0x08, 0x20, 0x08]);
        }
        return (false, vec![]);
    }
    if line.len < LINE_BUF_SIZE - 1 {
        line.buf[line.len] = c;
        line.len += 1;
        return (false, vec![c]);
    }
    (false, vec![])
}

struct ShellSession {
    id: u16,
    line: LineBuffer,
    cwd: String,
    name: String,
    attached: Vec<ChannelTarget>,
    scrollback: Vec<u8>,
    tcp_rx_buf: Vec<u8>,
    tcp_rx_pos: usize,
    tcp_last_cr: bool,
}

impl ShellSession {
    fn new(id: u16, name: &str, channel: ChannelTarget) -> Self {
        ShellSession {
            id,
            line: LineBuffer::new(),
            cwd: filesystem::pwd(),
            name: String::from(name),
            attached: alloc::vec![channel],
            scrollback: Vec::new(),
            tcp_rx_buf: Vec::new(),
            tcp_rx_pos: 0,
            tcp_last_cr: false,
        }
    }

    fn new_detached(id: u16, name: &str) -> Self {
        ShellSession {
            id,
            line: LineBuffer::new(),
            cwd: filesystem::pwd(),
            name: String::from(name),
            attached: Vec::new(),
            scrollback: Vec::new(),
            tcp_rx_buf: Vec::new(),
            tcp_rx_pos: 0,
            tcp_last_cr: false,
        }
    }
}

// ── Output Macros ──

macro_rules! shell_print {
    () => {};
    ($($arg:tt)*) => {{
        let __s = alloc::format!($($arg)*);
        session_write_channel(__s.as_bytes());
    }};
}

macro_rules! shell_println {
    () => {{
        session_write_ln_channel(b"");
    }};
    ($($arg:tt)*) => {{
        let __s = alloc::format!($($arg)*);
        session_write_ln_channel(__s.as_bytes());
    }};
}

fn to_crlf(data: &[u8]) -> Vec<u8> {
    let mut res = Vec::with_capacity(data.len() + 16);
    let mut i = 0;
    while i < data.len() {
        if data[i] == b'\n' {
            if i == 0 || data[i - 1] != b'\r' {
                res.push(b'\r');
            }
            res.push(b'\n');
        } else {
            res.push(data[i]);
        }
        i += 1;
    }
    res
}

// ── Serial I/O ──

fn serial_read() -> Option<u8> {
    unsafe {
        let lsr: u8 = x86_64::instructions::port::Port::new(0x3FD).read();
        if lsr & 1 != 0 {
            Some(x86_64::instructions::port::Port::new(0x3F8).read())
        } else {
            None
        }
    }
}

fn serial_write_bytes(data: &[u8]) {
    if let Ok(s) = core::str::from_utf8(data) {
        crate::serial_print!("{}", s);
    }
}

// ── Session Write ──

fn session_write_channel(data: &[u8]) {
    let sid = CURRENT_SESSION_ID.load(Ordering::Relaxed);
    session_write(sid, data, false);
}

fn session_write_ln_channel(data: &[u8]) {
    let sid = CURRENT_SESSION_ID.load(Ordering::Relaxed);
    session_write(sid, data, true);
}

fn session_write(sid: u16, data: &[u8], newline: bool) {
    let targets: Vec<ChannelTarget> = {
        let sessions = SESSIONS.lock();
        sessions.iter()
            .find(|s| s.id == sid)
            .map(|s| s.attached.clone())
            .unwrap_or_default()
    };

    let tcp_data = to_crlf(data);

    for ch in &targets {
        match ch {
            ChannelTarget::Serial => {
                serial_write_bytes(data);
                if newline { serial_write_bytes(b"\n"); }
            }
            ChannelTarget::Tcp(tid) => {
                network::tcp_send_id(*tid, &tcp_data);
                if newline { network::tcp_send_id(*tid, b"\r\n"); }
            }
        }
    }

    // Always write to scrollback
    let mut sessions = SESSIONS.lock();
    if let Some(session) = sessions.iter_mut().find(|s| s.id == sid) {
        let mut sb_data = data.to_vec();
        if newline { sb_data.extend_from_slice(b"\n"); }
        let sb = &mut session.scrollback;
        sb.extend_from_slice(&sb_data);
        if sb.len() > SCROLLBACK_MAX {
            let excess = sb.len() - SCROLLBACK_MAX;
            sb.drain(0..excess);
        }
    }
}

fn flush_scrollback(sid: u16) {
    let (scrollback, targets) = {
        let mut sessions = SESSIONS.lock();
        let session = match sessions.iter_mut().find(|s| s.id == sid) {
            Some(s) => s,
            None => return,
        };
        let sb = core::mem::replace(&mut session.scrollback, Vec::new());
        let targets = session.attached.clone();
        (sb, targets)
    };
    for ch in &targets {
        match ch {
            ChannelTarget::Serial => serial_write_bytes(&scrollback),
            ChannelTarget::Tcp(tid) => {
                let crlf = to_crlf(&scrollback);
                network::tcp_send_id(*tid, &crlf);
            }
        }
    }
}

// ── Current Channel Tracking ──

fn set_current_channel(ch: ChannelTarget) {
    *CURRENT_CHANNEL.lock() = Some(ch);
}

fn get_current_channel() -> Option<ChannelTarget> {
    CURRENT_CHANNEL.lock().clone()
}

// ── TCP Per-Session Reader ──

fn tcp_read_byte_for_session(sid: u16) -> Option<u8> {
    let tcp_id = {
        let sessions = SESSIONS.lock();
        sessions.iter().find(|s| s.id == sid)
            .and_then(|s| s.attached.iter().find_map(|ch| {
                if let ChannelTarget::Tcp(tid) = ch { Some(*tid) } else { None }
            }))
    }?;

    let (buf, pos) = {
        let sessions = SESSIONS.lock();
        if let Some(session) = sessions.iter().find(|s| s.id == sid) {
            (session.tcp_rx_buf.clone(), session.tcp_rx_pos)
        } else {
            return None;
        }
    };
    let mut pos = pos;
    let mut last_cr = { SESSIONS.lock().iter().find(|s| s.id == sid).map(|s| s.tcp_last_cr).unwrap_or(false) };

    while pos < buf.len() {
        if buf[pos] == 0xFF {
            if buf.get(pos + 1).map_or(false, |&cmd| cmd == 0xFA) {
                while pos + 3 <= buf.len() && !(buf[pos + 1] == 0xFF && buf.get(pos + 2).map_or(false, |&b| b == 0xF0)) {
                    pos += 1;
                }
                pos += 3;
            } else {
                pos += 3;
            }
            continue;
        }
        if buf[pos] == b'\n' && last_cr {
            last_cr = false;
            pos += 1;
            if pos >= buf.len() {
                let mut sessions = SESSIONS.lock();
                if let Some(s) = sessions.iter_mut().find(|s| s.id == sid) {
                    s.tcp_rx_buf.clear();
                    s.tcp_rx_pos = 0;
                    s.tcp_last_cr = false;
                }
                return None;
            }
            continue;
        }
        let b = buf[pos];
        last_cr = b == b'\r';
        pos += 1;

        {
            let mut sessions = SESSIONS.lock();
            if let Some(s) = sessions.iter_mut().find(|s| s.id == sid) {
                s.tcp_rx_pos = pos;
                s.tcp_last_cr = last_cr;
                if pos >= buf.len() {
                    s.tcp_rx_buf.clear();
                    s.tcp_rx_pos = 0;
                }
            }
        }
        return Some(b);
    }

    let data = network::tcp_recv_id(tcp_id)?;
    if data.is_empty() {
        return None;
    }

    let mut sessions = SESSIONS.lock();
    if let Some(s) = sessions.iter_mut().find(|s| s.id == sid) {
        s.tcp_rx_buf = data;
        s.tcp_rx_pos = 0;
        s.tcp_last_cr = false;
    }
    drop(sessions);
    tcp_read_byte_for_session(sid)
}

// ── Init ──

pub fn init() {
    let mut sessions = SESSIONS.lock();
    sessions.push(ShellSession::new(0, "console", ChannelTarget::Serial));
    drop(sessions);

    SERIAL_VIEWING.store(0, Ordering::Relaxed);
    CURRENT_SESSION_ID.store(0, Ordering::Relaxed);

    shell_println!();
    shell_println!("Welcome to minBare Shell");
    shell_print!("screen 0> ");
}

fn show_prompt(sid: u16) {
    let name = {
        let sessions = SESSIONS.lock();
        sessions.iter().find(|s| s.id == sid)
            .map(|s| s.name.clone())
            .unwrap_or_default()
    };
    let cwd = {
        let sessions = SESSIONS.lock();
        sessions.iter().find(|s| s.id == sid)
            .map(|s| s.cwd.clone())
            .unwrap_or_default()
    };
    let prompt = alloc::format!("{} {}> ", name, cwd);
    session_write(sid, prompt.as_bytes(), false);
}

// ── Poll ──

fn complete_line(sid: u16) {
    let cmd = {
        let sessions = SESSIONS.lock();
        sessions.iter().find(|s| s.id == sid)
            .map(|s| s.line.as_str().trim().to_string())
            .unwrap_or_default()
    };
    {
        let mut sessions = SESSIONS.lock();
        if let Some(session) = sessions.iter_mut().find(|s| s.id == sid) {
            session.line.clear();
        }
    }
    if !cmd.is_empty() {
        execute(sid, &cmd);
    }
    show_prompt(sid);
}

pub fn poll_serial() {
    let c = match keyboard::pop_key().or_else(serial_read) {
        Some(c) => c,
        None => return,
    };

    let sid = SERIAL_VIEWING.load(Ordering::Relaxed);
    CURRENT_SESSION_ID.store(sid, Ordering::Relaxed);
    set_current_channel(ChannelTarget::Serial);

    let (complete, echo) = {
        let mut sessions = SESSIONS.lock();
        let session = match sessions.iter_mut().find(|s| s.id == sid) {
            Some(s) => s,
            None => return,
        };
        process_char(&mut session.line, c)
    };

    if !echo.is_empty() {
        session_write(sid, &echo, false);
    }

    if complete {
        session_write(sid, b"\r\n", false);
        complete_line(sid);
    }
}

pub fn poll_accept() {
    let new_conns = network::tcp_get_new_conns();
    for tcp_id in new_conns {
        let (next_id, name) = {
            let sessions = SESSIONS.lock();
            let next_id = if sessions.is_empty() { 1u16 } else {
                sessions.iter().map(|s| s.id).max().unwrap_or(0) + 1
            };
            let name = alloc::format!("telnet-{}", tcp_id);
            (next_id, name)
        };

        let mut sessions = SESSIONS.lock();
        sessions.push(ShellSession::new(next_id, &name, ChannelTarget::Tcp(tcp_id)));
        drop(sessions);

        CURRENT_SESSION_ID.store(next_id, Ordering::Relaxed);
        shell_println!("Connected to minBare (session {})", next_id);
        show_prompt(next_id);

        klog!(crate::log::CAT_SHELL, " New session {} (tcp={})", next_id, tcp_id);
    }

    let closed = network::tcp_get_closed_conns();
    for tcp_id in closed {
        let mut sessions = SESSIONS.lock();
        let detached = sessions.iter().filter(|s| {
            s.attached.iter().any(|ch| matches!(ch, ChannelTarget::Tcp(tid) if *tid == tcp_id))
        }).map(|s| s.id).collect::<Vec<_>>();

        for sid in &detached {
            if let Some(session) = sessions.iter_mut().find(|s| s.id == *sid) {
                session.attached.retain(|ch| !matches!(ch, ChannelTarget::Tcp(tid) if *tid == tcp_id));
                klog!(crate::log::CAT_SHELL, " Session {} detached (tcp {} closed)", sid, tcp_id);
            }
        }
    }
}

pub fn poll_tcp() {
    let tcp_sessions: Vec<(u16, u16)> = {
        let sessions = SESSIONS.lock();
        sessions.iter()
            .filter_map(|s| {
                s.attached.iter().find_map(|ch| {
                    if let ChannelTarget::Tcp(tid) = ch { Some((s.id, *tid)) } else { None }
                })
            })
            .collect()
    };

    for (sid, tcp_id) in tcp_sessions {
        CURRENT_SESSION_ID.store(sid, Ordering::Relaxed);
        set_current_channel(ChannelTarget::Tcp(tcp_id));

        let c = match tcp_read_byte_for_session(sid) {
            Some(c) => c,
            None => continue,
        };

        let (complete, echo) = {
            let mut sessions = SESSIONS.lock();
            let session = match sessions.iter_mut().find(|s| s.id == sid) {
                Some(s) => s,
                None => continue,
            };
            process_char(&mut session.line, c)
        };

        if !echo.is_empty() {
            session_write(sid, &echo, false);
        }

        if complete {
            session_write(sid, b"\r\n", false);
            complete_line(sid);
        }
    }
}

// ── Execute ──

fn execute(sid: u16, cmd_str: &str) {
    CURRENT_SESSION_ID.store(sid, Ordering::Relaxed);

    // Restore session cwd
    let cwd = {
        let sessions = SESSIONS.lock();
        sessions.iter().find(|s| s.id == sid)
            .map(|s| s.cwd.clone())
            .unwrap_or(String::from("/"))
    };
    filesystem::cd(&cwd);

    let parts: Vec<&str> = cmd_str.split_whitespace().collect();
    if parts.is_empty() {
        return;
    }

    match parts[0] {
        "help" => cmd_help(),
        "ls" => cmd_ls(&parts),
        "cat" => cmd_cat(&parts),
        "write" => cmd_write(cmd_str),
        "rm" => cmd_rm(&parts),
        "mkdir" => cmd_mkdir(&parts),
        "rmdir" => cmd_rmdir(&parts),
        "cd" => cmd_cd(&parts),
        "pwd" => shell_println!("{}", filesystem::pwd()),
        "sync" => { filesystem::sync(); shell_println!("synced"); }
        "format" => cmd_format(),
        "alloc" => cmd_alloc(),
        "info" => cmd_info(),
        "ide" => cmd_ide(&parts),
        "clear" => shell_print!("\x1b[2J\x1b[H"),
        "poweroff" => {
            shell_println!("Shutting down...");
            unsafe {
                let mut pm1a_cnt: x86_64::instructions::port::Port<u16> = x86_64::instructions::port::Port::new(0x604);
                pm1a_cnt.write(0x2000);
            }
            loop { x86_64::instructions::hlt(); }
        }
        "timer" => cmd_timer(),
        "sleep" => cmd_sleep(&parts),
        "pci" => cmd_pci(),
        "net" => cmd_net(),
        "log" => cmd_log(&parts),
        "tcp" => cmd_tcp(&parts),
        "udp" => cmd_udp(&parts),
        "screen" => cmd_screen(sid, &parts),
        _ => shell_println!("Unknown: '{}'. Try 'help'", cmd_str),
    }

    // Save session cwd
    let new_cwd = filesystem::pwd();
    let mut sessions = SESSIONS.lock();
    if let Some(session) = sessions.iter_mut().find(|s| s.id == sid) {
        session.cwd = new_cwd;
    }
}

// ── Help ──

fn cmd_help() {
    shell_println!("Commands:");
    shell_println!("  help              this help");
    shell_println!("  ls [path]         list directory");
    shell_println!("  cat <file>        read file contents");
    shell_println!("  write <f> <text>  write text to file");
    shell_println!("  rm <file>         delete file");
    shell_println!("  mkdir <dir>       create directory");
    shell_println!("  rmdir <dir>       remove empty dir");
    shell_println!("  cd <dir>          change directory");
    shell_println!("  pwd               print working dir");
    shell_println!("  sync              flush to disk");
    shell_println!("  format            format disk (FAT16)");
    shell_println!("  alloc             test heap alloc");
    shell_println!("  info              system info");
    shell_println!("  timer             APIC timer info");
    shell_println!("  sleep <ms>        sleep N ms");
    shell_println!("  ide read <lba>    raw IDE read");
    shell_println!("  clear             clear screen");
    shell_println!("  poweroff          shut down system");
    shell_println!("  pci               list PCI devices");
    shell_println!("  net               show network info");
    shell_println!("  log status        show log mask");
    shell_println!("  log set <cat> <on|off>  toggle category");
    shell_println!("  log save          save config to disk");
    shell_println!("  tcp status        show TCP status");
    shell_println!("  udp send <ip:port> <msg>  send UDP packet");
    shell_println!("  udp recv          receive UDP packet");
    shell_println!("  screen ls         list sessions");
    shell_println!("  screen new [name] create new session");
    shell_println!("  screen switch <id>switch to session");
    shell_println!("  screen name <name>rename current session");
    shell_println!("  screen kill [id]  kill session");
}

// ── File Commands ──

fn cmd_ls(parts: &[&str]) {
    let path = if parts.len() > 1 { parts[1] } else { "" };
    let entries = filesystem::list(path);
    if entries.is_empty() {
        shell_println!("(empty)");
    }
    for e in &entries {
        let name = e.display_name();
        let kind = if e.is_dir() { "DIR " } else { "FILE" };
        shell_println!("  [{}] {} ({} bytes)", kind, name, e.size);
    }
}

fn cmd_cat(parts: &[&str]) {
    if parts.len() < 2 {
        shell_println!("Usage: cat <file>");
        return;
    }
    let path = parts[1];

    let entries = filesystem::list(path);
    let is_dir = entries.iter().any(|e| {
        let n = e.display_name();
        n == "." || n == ".." || e.is_dir()
    });
    if is_dir && !entries.is_empty() {
        shell_println!("{}: is a directory", path);
        return;
    }

    match filesystem::read_file(path) {
        Some(data) => {
            let text = String::from_utf8_lossy(&data);
            shell_println!("{}", text);
        }
        None => shell_println!("{}: not found", path),
    }
}

fn cmd_write(full_cmd: &str) {
    let mut iter = full_cmd.splitn(3, ' ').skip(1);
    let path = match iter.next() {
        Some(p) => p,
        None => { shell_println!("Usage: write <file> <text>"); return; }
    };
    let text = match iter.next() {
        Some(t) => t,
        None => { shell_println!("Usage: write <file> <text>"); return; }
    };
    if filesystem::write_file(path, text.as_bytes()) {
        shell_println!("[OK] wrote {} bytes to {}", text.len(), path);
    } else {
        shell_println!("[ERR] write failed");
    }
}

fn cmd_rm(parts: &[&str]) {
    if parts.len() < 2 {
        shell_println!("Usage: rm <file>");
        return;
    }
    if filesystem::delete_file(parts[1]) {
        shell_println!("[OK] deleted {}", parts[1]);
    } else {
        shell_println!("[ERR] delete failed");
    }
}

fn cmd_mkdir(parts: &[&str]) {
    if parts.len() < 2 {
        shell_println!("Usage: mkdir <dir>");
        return;
    }
    if filesystem::mkdir(parts[1]) {
        shell_println!("[OK] created {}", parts[1]);
    } else {
        shell_println!("[ERR] mkdir failed");
    }
}

fn cmd_rmdir(parts: &[&str]) {
    if parts.len() < 2 {
        shell_println!("Usage: rmdir <dir>");
        return;
    }
    if filesystem::rmdir(parts[1]) {
        shell_println!("[OK] removed {}", parts[1]);
    } else {
        shell_println!("[ERR] rmdir failed (not empty?)");
    }
}

fn cmd_cd(parts: &[&str]) {
    let path = if parts.len() > 1 { parts[1] } else { "/" };
    if filesystem::cd(path) {
        shell_println!("{}", filesystem::pwd());
    } else {
        shell_println!("[ERR] cd failed");
    }
}

fn cmd_format() {
    shell_println!("Formatting disk...");
    if filesystem::format_disk() {
        shell_println!("[OK] FAT16 formatted and mounted");
    } else {
        shell_println!("[ERR] format failed");
    }
}

fn cmd_alloc() {
    use alloc::boxed::Box;
    use alloc::vec;
    let x = Box::new(42u64);
    shell_println!("Box(42) = {}", *x);
    let v = vec![1u64, 2, 3, 4, 5];
    shell_println!("Vec[0..4] = {} {} {} {}", v[0], v[1], v[2], v[3]);
}

fn cmd_info() {
    let alloc = memory::get_frame_allocator();
    let total_mb = (alloc.total_frames * 4096) / (1024 * 1024);
    let used_mb = (alloc.used_frames * 4096) / (1024 * 1024);
    shell_println!("Physical memory: {} MB total", total_mb);
    shell_println!("Used frames: {} ({} MB)", alloc.used_frames, used_mb);
    shell_println!("Free frames: {} ({} MB)",
        alloc.total_frames - alloc.used_frames,
        (alloc.total_frames - alloc.used_frames) * 4096 / (1024 * 1024));
    shell_println!("FAT16: {}", if filesystem::is_available() { "mounted" } else { "not available" });
}

fn cmd_timer() {
    let tpm = crate::apic::lapic_ticks_per_ms();
    shell_println!("APIC Timer: {} ticks/ms", tpm);
}

fn cmd_sleep(parts: &[&str]) {
    if parts.len() < 2 {
        shell_println!("Usage: sleep <ms>");
        return;
    }
    if let Ok(ms) = parts[1].parse::<u32>() {
        shell_println!("Sleeping {}ms...", ms);
        crate::apic::sleep_ms(ms);
        shell_println!("Done");
    } else {
        shell_println!("Bad number: {}", parts[1]);
    }
}

fn cmd_ide(parts: &[&str]) {
    if parts.len() < 3 {
        shell_println!("Usage: ide read <lba> [count=1]");
        return;
    }
    if parts[1] != "read" {
        shell_println!("Usage: ide read <lba> [count=1]");
        return;
    }
    let lba: u64 = match parts[2].parse() {
        Ok(v) => v,
        Err(_) => { shell_println!("Bad LBA"); return; }
    };
    let count: u16 = parts.get(3).and_then(|s| s.parse().ok()).unwrap_or(1);
    let mut buf = alloc::vec![0u8; count as usize * 512];
    let mut drive = match ide::IdeDrive::new(0x1F0, true) {
        Some(d) => d,
        None => { shell_println!("No IDE drive"); return; }
    };
    if !drive.read_sectors(lba, count, &mut buf) {
        shell_println!("Read failed");
        return;
    }
    for s in 0..count as usize {
        shell_print!("Sector {}: ", lba + s as u64);
        for i in 0..8 {
            for j in 0..4 {
                let off = s * 512 + i * 8 + j;
                shell_print!("{:02x} ", buf[off]);
            }
            shell_print!(" ");
        }
        shell_println!();
    }
    shell_println!("[OK] Read {} sector(s) from LBA {}", count, lba);
}

fn cmd_pci() {
    shell_println!("PCI devices:");
    let devs = crate::pci::scan_all();
    for (bus, dev, func, vid, did, cls, sub) in &devs {
        if *vid == 0 {
            break;
        }
        shell_println!("  {:02x}:{:02x}.{} {:04x}:{:04x} class={:02x}:{:02x}",
            bus, dev, func, vid, did, cls, sub);
    }
}

fn cmd_net() {
    match network::get_ip() {
        Some(ip) => shell_println!("IP: {}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]),
        None => shell_println!("Network not available"),
    }
    match network::get_mac() {
        Some(mac) => shell_println!("MAC: {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]),
        None => {}
    }
}

fn cmd_log(parts: &[&str]) {
    if parts.len() < 2 {
        shell_println!("Usage: log status|set|save");
        return;
    }
    match parts[1] {
        "status" => {
            let mask = crate::log::get_mask();
            shell_println!("Log mask: 0x{:08x}", mask);
            for (name, bit) in [
                ("PHY",  crate::log::CAT_PHY),
                ("NIC",  crate::log::CAT_NIC),
                ("NET",  crate::log::CAT_NET),
                ("TCP",  crate::log::CAT_TCP),
                ("UDP",  crate::log::CAT_UDP),
                ("APIC", crate::log::CAT_APIC),
                ("IDE",  crate::log::CAT_IDE),
                ("FAT",  crate::log::CAT_FAT),
                ("SHELL",crate::log::CAT_SHELL),
                ("INT",  crate::log::CAT_INT),
                ("MEM",  crate::log::CAT_MEM),
                ("PCI",  crate::log::CAT_PCI),
                ("AUTO", crate::log::CAT_AUTO),
            ].iter() {
                let on = mask & bit != 0;
                shell_println!("  {:5} = {}", name, if on { "ON" } else { "OFF" });
            }
        }
        "set" => {
            if parts.len() < 4 {
                shell_println!("Usage: log set <category> <on|off>");
                return;
            }
            let cat = match parts[2].to_uppercase().as_str() {
                "PHY"  => crate::log::CAT_PHY,
                "NIC"  => crate::log::CAT_NIC,
                "NET"  => crate::log::CAT_NET,
                "TCP"  => crate::log::CAT_TCP,
                "UDP"  => crate::log::CAT_UDP,
                "APIC" => crate::log::CAT_APIC,
                "IDE"  => crate::log::CAT_IDE,
                "FAT"  => crate::log::CAT_FAT,
                "SHELL"=> crate::log::CAT_SHELL,
                "INT"  => crate::log::CAT_INT,
                "MEM"  => crate::log::CAT_MEM,
                "PCI"  => crate::log::CAT_PCI,
                "AUTO" => crate::log::CAT_AUTO,
                _ => { shell_println!("Unknown category: {}", parts[2]); return; }
            };
            let on = match parts[3] {
                "on" | "ON" => true,
                "off" | "OFF" => false,
                _ => { shell_println!("Use 'on' or 'off'"); return; }
            };
            crate::log::set(cat, on);
            shell_println!("[OK] {} = {}", parts[2], if on { "ON" } else { "OFF" });
        }
        "save" => {
            let mut cfg = alloc::string::String::new();
            for (name, bit) in [
                ("PHY",  crate::log::CAT_PHY),
                ("NIC",  crate::log::CAT_NIC),
                ("NET",  crate::log::CAT_NET),
                ("TCP",  crate::log::CAT_TCP),
                ("UDP",  crate::log::CAT_UDP),
                ("APIC", crate::log::CAT_APIC),
                ("IDE",  crate::log::CAT_IDE),
                ("FAT",  crate::log::CAT_FAT),
                ("SHELL",crate::log::CAT_SHELL),
                ("INT",  crate::log::CAT_INT),
                ("MEM",  crate::log::CAT_MEM),
                ("PCI",  crate::log::CAT_PCI),
                ("AUTO", crate::log::CAT_AUTO),
            ].iter() {
                use core::fmt::Write;
                let on = crate::log::get_mask() & bit != 0;
                let _ = write!(cfg, "{}={}\n", name, if on { "on" } else { "off" });
            }
            if crate::filesystem::write_file("log.cfg", cfg.as_bytes()) {
                shell_println!("[OK] log.cfg saved");
            } else {
                shell_println!("[ERR] failed to save log.cfg");
            }
        }
        _ => shell_println!("Usage: log status|set|save"),
    }
}

// ── TCP Commands (for current session) ──

fn cmd_tcp(parts: &[&str]) {
    if parts.len() < 2 {
        shell_println!("Usage: tcp status");
        return;
    }
    match parts[1] {
        "status" => {
            let sid = CURRENT_SESSION_ID.load(Ordering::Relaxed);
            let tcp_channels: Vec<u16> = {
                let sessions = SESSIONS.lock();
                if let Some(session) = sessions.iter().find(|s| s.id == sid) {
                    session.attached.iter().filter_map(|ch| {
                        if let ChannelTarget::Tcp(tid) = ch { Some(*tid) } else { None }
                    }).collect()
                } else {
                    Vec::new()
                }
            };

            if tcp_channels.is_empty() {
                shell_println!("TCP: no connection");
            } else {
                let ids: Vec<String> = tcp_channels.iter().map(|id| alloc::format!("{}", id)).collect();
                shell_println!("TCP: connected (ids: {})", ids.join(", "));
            }
        }
        _ => shell_println!("Usage: tcp status"),
    }
}

// ── UDP Commands ──

fn cmd_udp(parts: &[&str]) {
    if parts.len() < 2 {
        shell_println!("Usage: udp send <ip:port> <msg>");
        shell_println!("       udp recv");
        return;
    }
    match parts[1] {
        "send" => {
            if parts.len() < 4 {
                shell_println!("Usage: udp send <ip:port> <msg>");
                return;
            }
            let addr = parts[2];
            let msg = parts[3..].join(" ");
            let (ip_str, port_str) = match addr.split_once(':') {
                Some((a, b)) => (a, b),
                None => { shell_println!("Usage: udp send <ip:port> <msg>"); return; }
            };
            let ip_parts: Vec<&str> = ip_str.split('.').collect();
            if ip_parts.len() != 4 {
                shell_println!("Bad IP format");
                return;
            }
            let ip: [u8; 4] = match (
                ip_parts[0].parse::<u8>(),
                ip_parts[1].parse::<u8>(),
                ip_parts[2].parse::<u8>(),
                ip_parts[3].parse::<u8>(),
            ) {
                (Ok(a), Ok(b), Ok(c), Ok(d)) => [a, b, c, d],
                _ => { shell_println!("Bad IP"); return; }
            };
            let port: u16 = match port_str.parse() {
                Ok(p) => p,
                Err(_) => { shell_println!("Bad port"); return; }
            };
            if network::udp_send(ip, port, msg.as_bytes()) {
                shell_println!("[OK] sent {} bytes", msg.len());
            } else {
                shell_println!("[ERR] send failed");
            }
        }
        "recv" => {
            match network::udp_recv() {
                Some((ip, port, data)) => {
                    let text = String::from_utf8_lossy(&data);
                    shell_println!("From {}.{}.{}.{}:{}: {}", ip[0], ip[1], ip[2], ip[3], port, text);
                }
                None => shell_println!("No data"),
            }
        }
        _ => shell_println!("Usage: udp send|recv"),
    }
}

// ══════════════════════════════════════════
// ── Screen Commands ──
// ══════════════════════════════════════════

fn cmd_screen(sid: u16, parts: &[&str]) {
    if parts.len() < 2 {
        shell_println!("Usage: screen ls|new|switch|name|kill|detach");
        return;
    }
    match parts[1] {
        "ls" => cmd_screen_ls(sid),
        "new" => cmd_screen_new(sid, parts),
        "switch" => cmd_screen_switch(sid, parts),
        "name" => cmd_screen_name(sid, parts),
        "kill" => cmd_screen_kill(sid, parts),
        "detach" => cmd_screen_detach(sid),
        _ => shell_println!("Usage: screen ls|new|switch|name|kill|detach"),
    }
}

fn cmd_screen_ls(current_sid: u16) {
    let session_info: Vec<(u16, String, String, bool)> = {
        let sessions = SESSIONS.lock();
        sessions.iter().map(|s| {
            let attached: Vec<String> = s.attached.iter().map(|ch| match ch {
                ChannelTarget::Serial => "ser".into(),
                ChannelTarget::Tcp(tid) => alloc::format!("tcp{}", tid),
            }).collect();
            (s.id, s.name.clone(), attached.join(" "), s.id == current_sid)
        }).collect()
    };
    shell_println!("Sessions:");
    for (id, name, attached, is_current) in &session_info {
        let marker = if *is_current { "*" } else { " " };
        shell_println!("{}{}: {}  [{}]", marker, id, name, attached);
    }
}

fn cmd_screen_new(_current_sid: u16, parts: &[&str]) {
    let name = if parts.len() > 2 { parts[2] } else { "" };
    let sessions = SESSIONS.lock();
    let next_id = if sessions.is_empty() { 1u16 } else {
        sessions.iter().map(|s| s.id).max().unwrap_or(0) + 1
    };
    drop(sessions);

    let default_name = alloc::format!("screen-{}", next_id);
    let final_name = if name.is_empty() { &default_name } else { name };
    let mut sessions = SESSIONS.lock();
    sessions.push(ShellSession::new_detached(next_id, final_name));
    drop(sessions);

    shell_println!("Created session {}: {}", next_id, final_name);
}

fn cmd_screen_switch(sid: u16, parts: &[&str]) {
    if parts.len() < 3 {
        shell_println!("Usage: screen switch <id>");
        return;
    }
    let target: u16 = match parts[2].parse() {
        Ok(id) => id,
        Err(_) => { shell_println!("Bad session id"); return; }
    };

    let channel = match get_current_channel() {
        Some(ch) => ch,
        None => { shell_println!("No active channel"); return; }
    };

    if target == sid {
        shell_println!("Already on session {}", sid);
        return;
    }

    // Validate target exists and check if exclusive
    let target_info = {
        let sessions = SESSIONS.lock();
        sessions.iter().find(|s| s.id == target).map(|s| {
            let has_other = s.attached.iter().any(|ch| !channel_eq(ch, &channel));
            (s.name.clone(), has_other)
        })
    };
    let (target_name, has_other) = match target_info {
        Some(info) => info,
        None => { shell_println!("Session {} not found", target); return; }
    };

    if has_other {
        shell_println!("Session {} is occupied by another channel", target);
        return;
    }

    let is_serial = matches!(channel, ChannelTarget::Serial);

    // Move channel from old session to new
    {
        let mut sessions = SESSIONS.lock();
        if let Some(old_s) = sessions.iter_mut().find(|s| s.id == sid) {
            old_s.attached.retain(|ch| !channel_eq(ch, &channel));
        }
        if let Some(new_s) = sessions.iter_mut().find(|s| s.id == target) {
            if !new_s.attached.iter().any(|ch| channel_eq(ch, &channel)) {
                new_s.attached.push(channel);
            }
        }
    }

    if is_serial {
        SERIAL_VIEWING.store(target, Ordering::Relaxed);
    }

    CURRENT_SESSION_ID.store(target, Ordering::Relaxed);

    shell_println!("Switched to session {} ({})", target, target_name);
    flush_scrollback(target);
    show_prompt(target);
}

fn cmd_screen_name(sid: u16, parts: &[&str]) {
    if parts.len() < 3 {
        shell_println!("Usage: screen name <name>");
        return;
    }
    let name = parts[2];
    let ok = {
        let mut sessions = SESSIONS.lock();
        if let Some(session) = sessions.iter_mut().find(|s| s.id == sid) {
            session.name = String::from(name);
            true
        } else {
            false
        }
    };
    if ok {
        shell_println!("Session {} renamed to {}", sid, name);
    } else {
        shell_println!("Session {} not found", sid);
    }
}

fn cmd_screen_kill(sid: u16, parts: &[&str]) {
    let target: u16 = if parts.len() > 2 {
        match parts[2].parse() {
            Ok(id) => id,
            Err(_) => { shell_println!("Bad session id"); return; }
        }
    } else {
        sid
    };

    if target == 0 {
        shell_println!("Cannot kill session 0 (console)");
        return;
    }

    let channel = match get_current_channel() {
        Some(ch) => ch,
        None => { shell_println!("No active channel"); return; }
    };

    let tcp_id_for_close = if let ChannelTarget::Tcp(tid) = &channel { Some(*tid) } else { None };
    let is_serial = matches!(channel, ChannelTarget::Serial);

    // If killing the session we're on, switch to session 0 first
    if target == sid {
        {
            let mut sessions = SESSIONS.lock();
            if let Some(s) = sessions.iter_mut().find(|s| s.id == sid) {
                s.attached.retain(|ch| !channel_eq(ch, &channel));
            }
            if let Some(s0) = sessions.iter_mut().find(|s| s.id == 0) {
                if !s0.attached.iter().any(|ch| channel_eq(ch, &channel)) {
                    s0.attached.push(channel);
                }
            }
        }
        if is_serial {
            SERIAL_VIEWING.store(0, Ordering::Relaxed);
        }
        CURRENT_SESSION_ID.store(0, Ordering::Relaxed);
    }

    let mut sessions = SESSIONS.lock();
    sessions.retain(|s| s.id != target);
    drop(sessions);

    if target == sid {
        if let Some(tid) = tcp_id_for_close {
            network::tcp_close_id(tid);
        }
    }

    shell_println!("Killed session {}", target);

    if target == sid {
        flush_scrollback(0);
        show_prompt(0);
    }
}

fn cmd_screen_detach(sid: u16) {
    let channel = match get_current_channel() {
        Some(ch) => ch,
        None => { shell_println!("No active channel"); return; }
    };

    let is_serial = matches!(channel, ChannelTarget::Serial);
    if is_serial {
        shell_println!("Cannot detach serial from console session");
        return;
    }

    {
        let mut sessions = SESSIONS.lock();
        if let Some(s) = sessions.iter_mut().find(|s| s.id == sid) {
            s.attached.retain(|ch| !channel_eq(ch, &channel));
        }
    }

    shell_println!("Detached from session {}", sid);

    // Re-attach to session 0
    {
        let mut sessions = SESSIONS.lock();
        if let Some(s0) = sessions.iter_mut().find(|s| s.id == 0) {
            if !s0.attached.iter().any(|ch| channel_eq(ch, &channel)) {
                s0.attached.push(channel);
            }
        }
    }
    if is_serial {
        SERIAL_VIEWING.store(0, Ordering::Relaxed);
    }
    CURRENT_SESSION_ID.store(0, Ordering::Relaxed);
    flush_scrollback(0);
    show_prompt(0);
}

fn channel_eq(a: &ChannelTarget, b: &ChannelTarget) -> bool {
    match (a, b) {
        (ChannelTarget::Serial, ChannelTarget::Serial) => true,
        (ChannelTarget::Tcp(a), ChannelTarget::Tcp(b)) => a == b,
        _ => false,
    }
}
