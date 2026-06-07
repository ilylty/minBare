# minBare

用 Rust 实现的 x86_64 裸机系统（no_std、no OS），支持文件系统、多路并发网络协议栈、以及类 Screen 的多路多会话 Shell。

## 核心特性

- **裸机引导**: 基于 BIOS + Multiboot 引导，支持 x86_64 处理器模式。
- **内存管理**: 实现了虚拟/物理内存映射、Bitmap 物理帧分配器和自定义内核堆分配器。
- **硬件驱动**:
  - COM1 串口通信
  - IDE PIO 硬盘控制器驱动
  - PCI 总线扫描
  - RTL8139 网卡 driver (通过物理 DMA 传输)
  - APIC 中断控制器（xAPIC + IOAPIC 路由），提供 10ms 单调时钟。
- **文件系统**: 完整的 FAT16 文件系统（IDE primary slave），支持 `ls`、`cat`、`write`、`mkdir`、`rm`。
- **网络协议栈**: 集成 `smoltcp`，实现 ARP、IPv4、UDP、TCP 网络栈。静态 IP 为 `10.0.2.15/24`。
- **多路 Telnet 会话**:
  - 支持**并发多个 Telnet 客户端**接入。
  - **Screen 虚拟终端**: 独立的 Shell 实例。每个会话有自己独立的工作目录和 4KB 的 Scrollback 回滚缓冲区。可以通过 `screen switch <id>` 在不同的会话间独占切换。
- **分类日志系统 (`klog!`)**: 基于 bitmask 进行模块化过滤（PHY, NIC, NET, TCP, APIC 等），支持将日志过滤配置保存到 FAT16 的 `log.cfg` 中。

## 开发与编译

### 环境准备

- 推荐系统: Windows (PowerShell 5.1)
- 工具链: `rustup` (nightly), `bootimage`
- 模拟器: QEMU (`qemu-system-x86_64.exe`)

### 虚拟磁盘准备

由于 `disk.img` 被排除了版本控制，你在运行前需要创建一个 16MB 的空白 FAT16 硬盘镜像：

```powershell
# 创建 16MB 空白镜像文件
fsutil file createnew disk.img 16777216
```
内核启动时若检测到未格式化的磁盘，会**自动进行 FAT16 格式化并挂载**，无需手动格式化。

### 编译命令

```powershell
# 编译并生成 bootimage 镜像
cargo bootimage
```

### 启动 QEMU 模拟器

通过命令行运行 QEMU，其中包含 RTL8139 网络网卡并转发 Telnet (2323 端口)：

```powershell
& "qemu-system-x86_64" -drive file=disk.img,format=raw,if=ide,index=1 -drive format=raw,file=target/x86_64-bare/debug/bootimage-minbare.bin -serial stdio -no-reboot -m 256M -boot order=a -cpu max -netdev user,id=u1,hostfwd=udp::9999-:9999,hostfwd=tcp::2323-:23 -device rtl8139,netdev=u1
```

## 测试

### Telnet 客户端连接

在宿主机上通过 2323 端口连接到裸机系统：

```powershell
telnet 127.0.0.1 2323
```

### Session 交互测试

在 Shell 中可以像 Linux Screen 一样管理终端：

```bash
# 查看所有会话
screen ls

# 创建新后台会话
screen new mytest

# 切换到会话 1
screen switch 1

# 重命名当前会话
screen name editor

# 杀死指定会话
screen kill 1
```

## 许可协议

本项目基于 [MIT License](LICENSE) 许可协议开源。
