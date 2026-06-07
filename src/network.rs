use alloc::vec;
use alloc::vec::Vec;
use crate::klog;
use crate::rtl8139::{self, Rtl8139, RxQueue};
use smoltcp::iface::{Interface, Config, SocketSet, SocketHandle};
use smoltcp::phy::{Device, DeviceCapabilities, RxToken, TxToken, Medium};
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, IpCidr, Ipv4Address, Ipv4Cidr, HardwareAddress, IpEndpoint};
use smoltcp::socket::udp::{self, UdpMetadata};
use smoltcp::socket::tcp::{self, Socket as TcpSocket, State as TcpState};
use smoltcp::storage::PacketMetadata;
use spin::Mutex;

const DEVICE_MTU: usize = 1536;

unsafe impl Send for Rtl8139 {}
unsafe impl Sync for Rtl8139 {}

pub(crate) struct RxTokenOwned {
    buffer: Vec<u8>,
}

impl RxToken for RxTokenOwned {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buf = self.buffer;
        f(&mut buf)
    }
}

pub(crate) struct TxTokenBorrowed<'a> {
    device: &'a mut Rtl8139Device,
}

impl<'a> TxToken for TxTokenBorrowed<'a> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buf = vec![0u8; len];
        let result = f(&mut buf);
        let ok = rtl8139::send(&mut self.device.rtl, &buf);
        klog!(crate::log::CAT_PHY, " send {} bytes ok={}", len, ok);
        result
    }
}

pub(crate) struct Rtl8139Device {
    pub(crate) rtl: Rtl8139,
    pub(crate) queue: RxQueue,
}

impl Device for Rtl8139Device {
    type RxToken<'a> = RxTokenOwned;
    type TxToken<'a> = TxTokenBorrowed<'a>;

    fn receive(&mut self, _timestamp: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let pkt = self.queue.pop()?;
        klog!(crate::log::CAT_PHY, " rx packet len={}", pkt.len());
        Some((RxTokenOwned { buffer: pkt }, TxTokenBorrowed { device: self }))
    }

    fn transmit(&mut self, _timestamp: Instant) -> Option<Self::TxToken<'_>> {
        Some(TxTokenBorrowed { device: self })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.max_transmission_unit = DEVICE_MTU;
        caps.max_burst_size = Some(4);
        caps.medium = Medium::Ethernet;
        caps
    }
}

struct TcpConn {
    handle: SocketHandle,
    id: u16,
}

struct NetworkStack {
    device: Rtl8139Device,
    iface: Interface,
    sockets: SocketSet<'static>,
    udp_handle: SocketHandle,
    listener_handle: SocketHandle,
    connections: Vec<TcpConn>,
    new_connections: Vec<u16>,
    closed_connections: Vec<u16>,
    next_tcp_id: u16,
    local_port: u16,
}

static NET_STACK: Mutex<Option<NetworkStack>> = Mutex::new(None);

pub fn init() {
    klog!(crate::log::CAT_NET, " Initializing");

    let pci = match crate::pci::find_rtl8139() {
        Some(d) => d,
        None => {
            klog!(crate::log::CAT_NET, " No RTL8139 found, network disabled");
            return;
        }
    };

    crate::apic::route_pci_irq(pci.interrupt_line, 0x2B);

    let rtl = match rtl8139::init(&pci) {
        Some(d) => d,
        None => {
            klog!(crate::log::CAT_NET, " RTL8139 init failed");
            return;
        }
    };

    let mac_bytes = rtl8139::mac(&rtl);
    let hw_addr = EthernetAddress(mac_bytes);

    let mut device = Rtl8139Device { rtl, queue: RxQueue::new() };

    let config = Config::new(HardwareAddress::Ethernet(hw_addr));
    let mut iface = Interface::new(config, &mut device, Instant::from_millis(0));

    let ip = Ipv4Address::new(10, 0, 2, 15);
    let cidr = Ipv4Cidr::new(ip.into(), 24);
    iface.update_ip_addrs(|addrs| {
        addrs.push(IpCidr::Ipv4(cidr)).ok();
    });
    let gw = Ipv4Address::new(10, 0, 2, 2);
    iface.routes_mut().add_default_ipv4_route(gw.into()).ok();

    let mut sockets = SocketSet::new(vec![]);

    let rx_meta: Vec<PacketMetadata<UdpMetadata>> = (0..16).map(|_| PacketMetadata::EMPTY).collect();
    let rx_payload = vec![0u8; 8192];
    let rx_buffer = udp::PacketBuffer::new(rx_meta, rx_payload);

    let tx_meta: Vec<PacketMetadata<UdpMetadata>> = (0..16).map(|_| PacketMetadata::EMPTY).collect();
    let tx_payload = vec![0u8; 8192];
    let tx_buffer = udp::PacketBuffer::new(tx_meta, tx_payload);

    let udp_socket = udp::Socket::new(rx_buffer, tx_buffer);
    let udp_handle = sockets.add(udp_socket);

    let local_port: u16 = 9999;
    let sock = sockets.get_mut::<udp::Socket>(udp_handle);
    sock.bind(local_port).ok();

    let tcp_rx = tcp::SocketBuffer::new(vec![0u8; 8192]);
    let tcp_tx = tcp::SocketBuffer::new(vec![0u8; 8192]);
    let mut tcp_sock = TcpSocket::new(tcp_rx, tcp_tx);
    if let Err(e) = tcp_sock.listen(23) {
        klog!(crate::log::CAT_NET, " TCP listen failed: {:?}", e);
    }
    let listener_handle = sockets.add(tcp_sock);

    klog!(crate::log::CAT_NET, " Ready - IP: {} UDP port: {} TCP port: 23", ip, local_port);

    *NET_STACK.lock() = Some(NetworkStack {
        device,
        iface,
        sockets,
        udp_handle,
        listener_handle,
        connections: Vec::new(),
        new_connections: Vec::new(),
        closed_connections: Vec::new(),
        next_tcp_id: 1,
        local_port,
    });
}

fn create_tcp_socket() -> TcpSocket<'static> {
    let tcp_rx = tcp::SocketBuffer::new(vec![0u8; 8192]);
    let tcp_tx = tcp::SocketBuffer::new(vec![0u8; 8192]);
    TcpSocket::new(tcp_rx, tcp_tx)
}

pub fn poll() {
    let timestamp = crate::interrupts::timestamp_ms();
    let instant = Instant::from_millis(timestamp as i64);

    x86_64::instructions::interrupts::disable();
    let mut guard = NET_STACK.lock();
    let stack = match guard.as_mut() {
        Some(s) => s,
        None => {
            x86_64::instructions::interrupts::enable();
            return;
        }
    };

    rtl8139::handle_interrupt(&mut stack.device.rtl, &mut stack.device.queue);
    let _changed = stack.iface.poll(instant, &mut stack.device, &mut stack.sockets);

    {
        let listener = stack.sockets.get_mut::<TcpSocket>(stack.listener_handle);
        match listener.state() {
            TcpState::Established => {
                let tcp_id = stack.next_tcp_id;
                stack.next_tcp_id += 1;
                klog!(crate::log::CAT_TCP, " New connection tcp_id={}", tcp_id);
                let handle = stack.listener_handle;
                stack.connections.push(TcpConn { handle, id: tcp_id });
                stack.new_connections.push(tcp_id);

                let mut new_listener = create_tcp_socket();
                new_listener.listen(23).ok();
                stack.listener_handle = stack.sockets.add(new_listener);
            }
            TcpState::Closed | TcpState::TimeWait => {
                let mut new_listener = create_tcp_socket();
                new_listener.listen(23).ok();
                stack.sockets.remove(stack.listener_handle);
                stack.listener_handle = stack.sockets.add(new_listener);
            }
            _ => {}
        }
    }

    let mut to_remove = Vec::new();
    for (i, conn) in stack.connections.iter().enumerate() {
        let tcp = stack.sockets.get_mut::<TcpSocket>(conn.handle);
        match tcp.state() {
            TcpState::CloseWait => {
                klog!(crate::log::CAT_TCP, " conn {} CloseWait, closing", conn.id);
                tcp.close();
                stack.closed_connections.push(conn.id);
                to_remove.push(i);
            }
            TcpState::Closed | TcpState::TimeWait => {
                klog!(crate::log::CAT_TCP, " conn {} closed, removing", conn.id);
                stack.closed_connections.push(conn.id);
                to_remove.push(i);
            }
            _ => {}
        }
    }
    for &i in to_remove.iter().rev() {
        let conn = stack.connections.swap_remove(i);
        stack.sockets.remove(conn.handle);
    }

    drop(guard);
    x86_64::instructions::interrupts::enable();
}

pub fn handle_nic_interrupt() {
    let mut guard = match NET_STACK.try_lock() {
        Some(g) => g,
        None => return,
    };
    let stack = match guard.as_mut() {
        Some(s) => s,
        None => return,
    };
    rtl8139::handle_interrupt(&mut stack.device.rtl, &mut stack.device.queue);
}

pub fn tcp_is_connected() -> bool {
    false // Deprecated: use specific conn
}

pub fn tcp_get_new_conns() -> Vec<u16> {
    let mut guard = NET_STACK.lock();
    if let Some(s) = guard.as_mut() {
        core::mem::replace(&mut s.new_connections, Vec::new())
    } else {
        Vec::new()
    }
}

pub fn tcp_get_closed_conns() -> Vec<u16> {
    let mut guard = NET_STACK.lock();
    if let Some(s) = guard.as_mut() {
        core::mem::replace(&mut s.closed_connections, Vec::new())
    } else {
        Vec::new()
    }
}

pub fn tcp_ids() -> Vec<u16> {
    let guard = NET_STACK.lock();
    if let Some(s) = guard.as_ref() {
        s.connections.iter().map(|c| c.id).collect()
    } else {
        Vec::new()
    }
}

pub fn tcp_recv_id(id: u16) -> Option<Vec<u8>> {
    x86_64::instructions::interrupts::disable();
    let mut guard = NET_STACK.lock();
    let stack = guard.as_mut()?;
    let handle = stack.connections.iter().find(|c| c.id == id)?.handle;
    let tcp = stack.sockets.get_mut::<TcpSocket>(handle);
    if !tcp.can_recv() {
        x86_64::instructions::interrupts::enable();
        return None;
    }
    let mut buf = vec![0u8; 1024];
    match tcp.recv_slice(&mut buf) {
        Ok(n) if n > 0 => {
            buf.truncate(n);
            x86_64::instructions::interrupts::enable();
            Some(buf)
        }
        _ => {
            x86_64::instructions::interrupts::enable();
            None
        }
    }
}

pub fn tcp_send_id(id: u16, data: &[u8]) -> bool {
    x86_64::instructions::interrupts::disable();
    let mut guard = NET_STACK.lock();
    let stack = match guard.as_mut() {
        Some(s) => s,
        None => { x86_64::instructions::interrupts::enable(); return false; }
    };
    let handle = match stack.connections.iter().find(|c| c.id == id) {
        Some(c) => c.handle,
        None => { x86_64::instructions::interrupts::enable(); return false; }
    };
    let tcp = stack.sockets.get_mut::<TcpSocket>(handle);
    if !tcp.can_send() {
        x86_64::instructions::interrupts::enable();
        return false;
    }
    match tcp.send_slice(data) {
        Ok(n) => {
            klog!(crate::log::CAT_TCP, " tcp {} queued {} bytes", id, n);
            stack.iface.poll(
                Instant::from_millis(crate::interrupts::timestamp_ms() as i64),
                &mut stack.device,
                &mut stack.sockets,
            );
            x86_64::instructions::interrupts::enable();
            true
        }
        Err(e) => {
            klog!(crate::log::CAT_TCP, " tcp {} send failed: {:?}", id, e);
            x86_64::instructions::interrupts::enable();
            false
        }
    }
}

pub fn tcp_close_id(id: u16) {
    x86_64::instructions::interrupts::disable();
    let mut guard = NET_STACK.lock();
    let stack = match guard.as_mut() {
        Some(s) => s,
        None => { x86_64::instructions::interrupts::enable(); return; }
    };
    if let Some(conn) = stack.connections.iter().find(|c| c.id == id) {
        let tcp = stack.sockets.get_mut::<TcpSocket>(conn.handle);
        tcp.close();
    }
    x86_64::instructions::interrupts::enable();
}

pub fn tcp_recv() -> Option<Vec<u8>> {
    None // Deprecated
}

pub fn tcp_send(_data: &[u8]) -> bool {
    false // Deprecated
}

pub fn tcp_close() {
    // Deprecated
}

pub fn udp_send(dest_ip: [u8; 4], dest_port: u16, data: &[u8]) -> bool {
    x86_64::instructions::interrupts::disable();
    let mut guard = NET_STACK.lock();
    let stack = match guard.as_mut() {
        Some(s) => s,
        None => {
            x86_64::instructions::interrupts::enable();
            return false;
        }
    };

    let endpoint = IpEndpoint::new(Ipv4Address::from_bytes(&dest_ip).into(), dest_port);

    let sock = stack.sockets.get_mut::<udp::Socket>(stack.udp_handle);
    match sock.send_slice(data, endpoint) {
        Ok(()) => {
            stack.iface.poll(
                Instant::from_millis(crate::interrupts::timestamp_ms() as i64),
                &mut stack.device,
                &mut stack.sockets,
            );
            drop(guard);
            x86_64::instructions::interrupts::enable();
            true
        }
        Err(_) => {
            drop(guard);
            x86_64::instructions::interrupts::enable();
            false
        }
    }
}

pub fn udp_recv() -> Option<([u8; 4], u16, Vec<u8>)> {
    let mut guard = NET_STACK.lock();
    let stack = guard.as_mut()?;

    let sock = stack.sockets.get_mut::<udp::Socket>(stack.udp_handle);
    match sock.recv() {
        Ok((data, meta)) => {
            let src_ip = match meta.endpoint.addr {
                smoltcp::wire::IpAddress::Ipv4(ipv4) => ipv4.0,
            };
            Some((src_ip, meta.endpoint.port, data.to_vec()))
        }
        Err(_) => None,
    }
}

pub fn get_mac() -> Option<[u8; 6]> {
    NET_STACK.lock().as_ref().map(|s| rtl8139::mac(&s.device.rtl))
}

pub fn get_ip() -> Option<[u8; 4]> {
    NET_STACK.lock().as_ref().map(|_| [10, 0, 2, 15])
}
