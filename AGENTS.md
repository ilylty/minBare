# minBare Agent Context

## Goal
- 用 Rust 实现 x86_64 裸机系统（no_std、no OS），包含中断、内存管理、文件系统、基础 UDP+TCP 网络栈和 Telnet 服务端，在 QEMU for Windows 上运行。

## Environment
- Workspace: `H:\project\rust\minBare`
- OS/Shell: Windows PowerShell 5.1
- QEMU path: `J:\Program Files\qemu\qemu-system-x86_64.exe`
- Boot mode: BIOS + Multiboot via `bootloader 0.9` + `bootimage`
- Target spec: `x86_64-bare.json`
- Build std: `.cargo/config.toml` has `build-std = ["core", "compiler_builtins", "alloc"]`
- Disk image: `disk.img`, 16MB FAT16, attached as IDE primary slave
- Network device: QEMU `rtl8139`, found as PCI `10EC:8139`, I/O BAR usually `0xC000`, IRQ usually `11`

## Current Status
- Kernel boots through `bootloader::entry_point!` and reads `BootInfo`.
- Serial output/input works through COM1.
- IDT is initialized for exceptions, PIT timer, keyboard, APIC timer, and NIC IRQ vector `0x2B`.
- xAPIC MMIO + IOAPIC works; x2APIC MSR path is avoided due QEMU TCG hang.
- **APIC periodic timer** (10ms) provides `timestamp_ms()` for monotonic clock; `sleep_ms()` polls on it.
- Heap allocator and bitmap physical frame allocator work.
- IDE PIO + FAT16 filesystem mount works.
- Shell supports filesystem, network, and logging commands.
- PCI scanning locates RTL8139.
- RTL8139 PIO driver can initialize NIC, read MAC, allocate physical DMA buffers, transmit/receive Ethernet frames.
- smoltcp 0.11 integrated for Ethernet + ARP + IPv4 + **UDP + TCP**.
- **TCP listener on port 23**: supports multiple concurrent connections. Each connection creates a new `ShellSession`.
- **Session Management (Screen)**: supports multiple virtual terminals. Session 0 is the default console.
- **Output Routing**: `session_write(sid, data, newline)` handles Serial (`\n`) and TCP (`\r\n` via `to_crlf`) correctly.
- **Scrollback**: each session maintains a 4KB scrollback buffer, flushed upon attaching a channel.
- **Exclusive Access**: `screen switch <id>` allows attaching to an idle session; occupied sessions are protected.
- Guest static IP is hardcoded: `10.0.2.15/24`.
- QEMU user-net gateway from guest perspective is `10.0.2.2`.
- **Logging system**: `klog!` macro with auto `[CATEGORY]` prefix, bitmask-based filtering, config loaded from `log.cfg` on FAT16.
- `auto_udp_debug_test()` is commented out; interactive shell runs on boot.
- Latest verified: multiple telnet clients connect to `127.0.0.1:2323`, independent shell sessions working.

## Important Implementation Notes
- QEMU command must include RTL8139 + TCP port forwarding for telnet:
```powershell
& "J:\Program Files\qemu\qemu-system-x86_64.exe" -drive file=disk.img,format=raw,if=ide,index=1 -drive format=raw,file=target\x86_64-bare\debug\bootimage-minbare.bin -serial stdio -no-reboot -m 256M -boot order=a -cpu max -netdev user,id=u1,hostfwd=udp::9999-:9999,hostfwd=tcp::2323-:23 -device rtl8139,netdev=u1
```
- **TCP Multiplexing**: `network.rs` uses a listener socket + `connections` pool. When listener enters `Established`, it's moved to pool and a new listener is started.
- **Telnet I/O**: `session_write` uses `to_crlf` for TCP channels to prevent "staircase" effect.
- **Atomic Context**: `CURRENT_SESSION_ID` and `SERIAL_VIEWING` track which session owns the current I/O context.
- **Deadlock Avoidance**: Shell commands must drop `SESSIONS` lock before calling `shell_println!` (as it re-acquires the lock).
- PCI IRQ needs IOAPIC route as **active-low + level-triggered**, not default edge/high:
  - `route_pci_irq(irq, vector)` sets low bits `vector | (1 << 13) | (1 << 15)`.
- RTL8139 DMA buffers must use real physical frames, not ordinary heap `Vec` pointers.
  - NIC registers need guest physical addresses.
  - CPU accesses those buffers through `physical_memory_offset + phys`.
- `memory::phys_to_virt(phys)` returns `PHYS_MEM_OFFSET + phys`.
- `memory::virt_to_phys(addr)` only subtracts offset for high physical-memory-map virtual addresses; kernel identity-mapped addresses are returned unchanged.
- Bitmap allocator semantics: `0 = free`, `1 = used/reserved`.
- RTL8139 TX send sequence:
  - do not wait for TSD bit 15 before first send;
  - write `TSAD = phys_addr`, then `TSD = size`;
  - after command, observe TSD completion bits.
- RTL8139 RX path processes pending ISR/RX ring both in IRQ handler and during `network::poll()`.
- Avoid deadlock: do not re-enable interrupts while holding `NET_STACK` lock. IRQ handler uses `try_lock`.
- smoltcp 0.11 `RxToken::consume` and `TxToken::consume` both use `&mut [u8]`, not `&[u8]`.
- smoltcp 0.11 TCP: `SocketBuffer` is `RingBuffer<u8>` (no `PacketMetadata` needed). Listener socket itself becomes the connection (no separate `accept()` method). After connection closes, call `listen(23)` again.
- **Timestamp**: APIC timer runs in periodic 10ms mode (vector `0x22`). `timestamp_ms()` returns monotonically increasing ms count. `sleep_ms()` uses `enable_and_hlt()` loop against `timestamp_ms()`. PIT handler only increments counter if APIC is unavailable (fallback).
- **Telnet I/O**: `shell_print!` and `shell_println!` macros write to both serial and TCP. Telnet IAC sequences (0xFF) are filtered in `tcp_read_byte()`. `\r\n` pairs are deduplicated to avoid double-prompt.
- **Logging**: `klog!(CAT_XXX, "message")` auto-prepends `[XXX]`. Categories: PHY, NIC, NET, TCP, UDP, APIC, IDE, FAT, SHELL, INT, MEM, PCI, AUTO. `log.cfg` on FAT16 loaded at boot via `log::init()`. `serial_println!("[OK] ...")` always prints (boot status, not gated).

## Relevant Files
- `src/main.rs`: Kernel entry, calls `poll_serial`, `poll_accept`, `poll_tcp`.
- `src/interrupts.rs`: IDT, APIC-based `timestamp_ms()`, keyboard IRQ, APIC timer IRQ, NIC IRQ vector `0x2B`.
- `src/apic.rs`: xAPIC/IOAPIC init, IRQ routing, PCI IRQ active-low/level routing, periodic APIC timer for timestamp, `sleep_ms()`.
- `src/memory.rs`: Heap allocator, bitmap physical frame allocator, contiguous frame allocation, phys/virt conversion.
- `src/pci.rs`: PCI config-space access through `0xCF8/0xCFC`, RTL8139 discovery.
- `src/rtl8139.rs`: RTL8139 PIO driver, physical DMA RX/TX buffers, TX/RX/IRQ handling.
- `src/network.rs`: smoltcp `Device` implementation, multi-TCP connections pool, `tcp_send_id()`/`tcp_recv_id()`/`tcp_close_id()`, `tcp_get_new_conns()`.
- `src/shell.rs`: Multi-session shell, `SessionManager`, `screen` commands, `to_crlf` output routing.
- `src/log.rs`: Logging system: category bitmask, `klog!` macro with auto `[CATEGORY]` prefix, `log.cfg` parser, `enabled()`/`set()`/`get_mask()`.
- `src/ide.rs`: IDE PIO LBA28 driver.
- `src/fat16.rs`: FAT16 implementation.
- `src/filesystem.rs`: VFS wrapper over FAT16.
- `src/serial.rs`: Serial macros (`serial_print!`, `serial_println!`).
- `src/keyboard.rs`: PS/2 keyboard.
- `Cargo.toml`: `bootloader`, `x86_64`, `spin`, `linked_list_allocator`, `uart_16550`, `smoltcp` (features: `alloc`, `proto-ipv4`, `socket-udp`, `socket-tcp`, `medium-ethernet`).

## Common Commands

### Build
```powershell
cargo build
cargo bootimage
```

### Kill QEMU
```powershell
Stop-Process -Name "qemu-system-x86_64" -ErrorAction SilentlyContinue
```

### Build After Killing QEMU
Use this when `llvm-objcopy.exe: permission denied` happens because QEMU still holds the boot image.
```powershell
Stop-Process -Name "qemu-system-x86_64" -ErrorAction SilentlyContinue; cargo bootimage
```

### Run QEMU Interactive Serial + Network + Telnet
```powershell
& "J:\Program Files\qemu\qemu-system-x86_64.exe" -drive file=disk.img,format=raw,if=ide,index=1 -drive format=raw,file=target\x86_64-bare\debug\bootimage-minbare.bin -serial stdio -no-reboot -m 256M -boot order=a -cpu max -netdev user,id=u1,hostfwd=udp::9999-:9999,hostfwd=tcp::2323-:23 -device rtl8139,netdev=u1
```

### Automated Multi-Session Test
```powershell
# Start QEMU with TCP serial, then run this:
$tcp = New-Object System.Net.Sockets.TcpClient
$tcp.Connect("127.0.0.1", 4444)
$ns = $tcp.GetStream(); $writer = New-Object System.IO.StreamWriter($ns); $writer.AutoFlush = $true
$writer.WriteLine("screen new my-test")
Start-Sleep -Milliseconds 500
$writer.WriteLine("screen ls")
Start-Sleep -Milliseconds 500
$writer.WriteLine("screen switch 1")
Start-Sleep -Milliseconds 500
$output = ""; while ($ns.DataAvailable) { $buf = New-Object byte[] 4096; $n = $ns.Read($buf, 0, 4096); $output += [System.Text.Encoding]::ASCII.GetString($buf, 0, $n) }
Write-Host $output
$tcp.Close()
```

### Telnet Client Test
```powershell
telnet 127.0.0.1 2323
```

### UDP Host Listener On 8888
Keep this running before QEMU auto UDP tests.
```powershell
$udp = New-Object System.Net.Sockets.UdpClient(8888)
$ep = New-Object System.Net.IPEndPoint([System.Net.IPAddress]::Any, 0)
while ($true) {
  $data = $udp.Receive([ref]$ep)
  Write-Host ("From {0}: {1}" -f $ep, [System.Text.Encoding]::ASCII.GetString($data))
}
```

### Send UDP From Host To Guest
Only works when QEMU has `hostfwd=udp::9999-:9999` and guest has socket bound to port 9999.
```powershell
$client = New-Object System.Net.Sockets.UdpClient
$bytes = [System.Text.Encoding]::ASCII.GetBytes("hi_kernel")
$client.Send($bytes, $bytes.Length, "127.0.0.1", 9999)
$client.Close()
```

### Automated TCP Serial Test
```powershell
$tcp = New-Object System.Net.Sockets.TcpClient
$tcp.Connect("127.0.0.1", 4444)
$ns = $tcp.GetStream()
$writer = New-Object System.IO.StreamWriter($ns)
$writer.AutoFlush = $true
Start-Sleep -Seconds 4
$writer.WriteLine("help")
Start-Sleep -Milliseconds 500
$output = ""; while ($ns.DataAvailable) { $buf = New-Object byte[] 4096; $n = $ns.Read($buf, 0, 4096); $output += [System.Text.Encoding]::ASCII.GetString($buf, 0, $n) }
Write-Host $output
$tcp.Close()
```

### Run QEMU And Save Serial Log
```powershell
& "J:\Program Files\qemu\qemu-system-x86_64.exe" -drive file=disk.img,format=raw,if=ide,index=1 -drive format=raw,file=target\x86_64-bare\debug\bootimage-minbare.bin -serial stdio -no-reboot -m 256M -boot order=a -cpu max -netdev user,id=u1,hostfwd=udp::9999-:9999,hostfwd=tcp::2323-:23 -device rtl8139,netdev=u1 2>&1 | Tee-Object -FilePath qemu-serial.log
```

### Helpful Searches
```powershell
# Find all klog! calls by category
rg "CAT_NIC|CAT_PHY|CAT_NET|CAT_TCP" src
# Find all remaining serial_println! calls
rg "serial_println!" src
# Search serial log for specific subsystems
rg "NIC|NET|APIC|TCP" qemu-serial.log
# Check smoltcp TCP API
rg "pub fn" "$env:USERPROFILE\.cargo\registry\src\index.crates.io-*\smoltcp-0.11.0\src\socket\tcp.rs" | Select-String "listen|connect|recv|send|close|abort|state"
```

### Quick Build-and-Run Cycle
```powershell
Stop-Process -Name "qemu-system-x86_64" -ErrorAction SilentlyContinue; Start-Sleep -Seconds 1; cargo bootimage 2>&1 | Select-Object -Last 3
```

### Check Build Errors Only
```powershell
cargo build 2>&1 | Select-String "error"
```

### Check Warnings Only
```powershell
cargo build 2>&1 | Select-String "warning.*unused"
```

## Shell Commands Reference

| Command                    | Description                           |
| -------------------------- | ------------------------------------- |
| `help`                     | List all commands                     |
| `ls [path]`                | List directory                        |
| `cat <file>`               | Read file contents                    |
| `write <f> <text>`         | Write text to file                    |
| `rm <file>`                | Delete file                           |
| `mkdir <dir>`              | Create directory                      |
| `rmdir <dir>`              | Remove empty dir                      |
| `cd <dir>`                 | Change directory                      |
| `pwd`                      | Print working dir                     |
| `sync`                     | Flush FAT16 to disk                   |
| `format`                   | Format disk (FAT16)                   |
| `info`                     | System info (memory, FAT16)           |
| `timer`                    | APIC timer ticks/ms                   |
| `sleep <ms>`               | Sleep N ms                            |
| `pci`                      | List PCI devices                      |
| `net`                      | Show IP and MAC                       |
| `log status`               | Show all log categories and mask      |
| `log set <cat> <on\|off>`  | Toggle log category                   |
| `log save`                 | Save log config to `log.cfg` on FAT16 |
| `tcp status`               | Show TCP socket state                 |
| `udp send <ip:port> <msg>` | Send UDP packet                       |
| `udp recv`                 | Receive UDP packet                    |
| `screen ls`                | List all sessions                     |
| `screen new [name]`        | Create new session                    |
| `screen switch <id>`       | Switch current channel to session     |
| `screen name <name>`       | Rename current session                |
| `screen kill [id]`         | Kill a session                        |
| `screen detach`            | Back to session 0                     |
| `clear`                    | Clear screen                          |
| `poweroff`                 | Shut down system                      |

## Log Categories

| Category | Constant    | Covers                               |
| -------- | ----------- | ------------------------------------ |
| PHY      | `CAT_PHY`   | `[NET/PHY]` - smoltcp Device layer   |
| NIC      | `CAT_NIC`   | RTL8139 driver init/TX/RX/IRQ        |
| NET      | `CAT_NET`   | `[NET]` - network stack init/ready   |
| TCP      | `CAT_TCP`   | `[TCP]` - TCP connection state       |
| UDP      | `CAT_UDP`   | UDP send/recv                        |
| APIC     | `CAT_APIC`  | `[APIC]`, `[IOAPIC]`, `[APIC Timer]` |
| IDE      | `CAT_IDE`   | `[IDE]` driver                       |
| FAT      | `CAT_FAT`   | FAT16 filesystem                     |
| SHELL    | `CAT_SHELL` | Shell I/O                            |
| INT      | `CAT_INT`   | `[INT]` interrupt handling           |
| MEM      | `CAT_MEM`   | `[MMIO]` memory allocator            |
| PCI      | `CAT_PCI`   | `[PCI]` bus scanning                 |
| AUTO     | `CAT_AUTO`  | `[AUTO]` auto test                   |

## Current Test Procedure
1. Build: `cargo bootimage`
2. Run QEMU with network + telnet forwarding command above.
3. Kernel boots to interactive shell (serial + telnet).
4. **Telnet test**: `telnet 127.0.0.1 2323` → type `help`, `ls`, `log status` etc.
5. **Screen test**: `screen new test` -> `screen ls` -> `screen switch 1`.
6. **Logging test**: `log set NIC off` → subsequent RTL8139 debug logs suppressed.
7. **Persist logs**: `log save` → creates `log.cfg` on FAT16, loaded on next boot.
8. **UDP test**: Start host listener on 8888, then from shell: `udp send 10.0.2.2:8888 hello`.

