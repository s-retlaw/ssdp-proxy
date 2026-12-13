//! The relay: listeners, per-search pool, and the single state-owning actor.

use crate::config::{Config, ReplyMode};
use crate::mapping::{Alloc, MappingTable};
use crate::net::{self, RawSender, SSDP_ADDR, SSDP_GROUP, SSDP_PORT};
use crate::packet::build_ipv4_udp;
use crate::ratelimit::RateLimiter;
use crate::ssdp::{self, Kind, StFilter};
use anyhow::Result;
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

const SWEEP_EVERY: Duration = Duration::from_millis(500);
const BUCKET_IDLE: Duration = Duration::from_secs(60);
const RECV_BUF: usize = 9000;

/// The relay's own addresses, detected at startup.
#[derive(Debug, Clone, Copy)]
pub struct Addrs {
    /// Our address on the client network.
    pub clients: Ipv4Addr,
    /// Our address on the device network.
    pub devices: Ipv4Addr,
}

impl Addrs {
    fn is_own(&self, ip: Ipv4Addr) -> bool {
        ip == self.clients || ip == self.devices
    }
}

/// Why a packet was not relayed. Counted for the stats line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DropReason {
    OwnAddress,
    ForeignSource,
    NotSsdp,
    WrongKind,
    StDenied,
    RateLimited,
    NotifyRateLimited,
    ReplyCapReached,
    TableFull,
    NoMapping,
    SendFailed,
}

/// Checks for a datagram received on the client-network SSDP listener.
/// Returns the search's ST on success.
pub fn classify_search<'a>(
    cfg: &Config,
    filter: &StFilter,
    own: &Addrs,
    src: SocketAddrV4,
    data: &'a [u8],
) -> Result<(&'a str, Option<u64>), DropReason> {
    common_source_checks(own, src)?;
    if !cfg.clients.subnet.contains(*src.ip()) {
        return Err(DropReason::ForeignSource);
    }
    let msg = ssdp::parse(data).ok_or(DropReason::NotSsdp)?;
    if msg.kind != Kind::MSearch {
        return Err(DropReason::WrongKind);
    }
    let st = msg.st().ok_or(DropReason::StDenied)?;
    if !filter.allows(st) {
        return Err(DropReason::StDenied);
    }
    Ok((st, msg.mx()))
}

/// Checks for a datagram received on a pool socket (a reply to our search).
pub fn classify_reply(
    cfg: &Config,
    own: &Addrs,
    src: SocketAddrV4,
    data: &[u8],
) -> Result<(), DropReason> {
    common_source_checks(own, src)?;
    if !cfg.device_source_allowed(*src.ip()) {
        return Err(DropReason::ForeignSource);
    }
    let msg = ssdp::parse(data).ok_or(DropReason::NotSsdp)?;
    if msg.kind != Kind::Response {
        return Err(DropReason::WrongKind);
    }
    Ok(())
}

/// Checks for a datagram received on the device-network SSDP listener.
/// Only NOTIFY with an allowed NT is relayed; device-network M-SEARCH never is.
pub fn classify_notify(
    cfg: &Config,
    filter: &StFilter,
    own: &Addrs,
    src: SocketAddrV4,
    data: &[u8],
) -> Result<(), DropReason> {
    common_source_checks(own, src)?;
    if !cfg.device_source_allowed(*src.ip()) {
        return Err(DropReason::ForeignSource);
    }
    let msg = ssdp::parse(data).ok_or(DropReason::NotSsdp)?;
    if msg.kind != Kind::Notify {
        return Err(DropReason::WrongKind);
    }
    let nt = msg.nt().ok_or(DropReason::StDenied)?;
    if !filter.allows(nt) {
        return Err(DropReason::StDenied);
    }
    Ok(())
}

fn common_source_checks(own: &Addrs, src: SocketAddrV4) -> Result<(), DropReason> {
    let ip = *src.ip();
    if own.is_own(ip) {
        return Err(DropReason::OwnAddress);
    }
    if ip.is_multicast() || ip.is_broadcast() || ip.is_unspecified() || src.port() == 0 {
        return Err(DropReason::ForeignSource);
    }
    Ok(())
}

enum Event {
    Client(SocketAddrV4, Vec<u8>),
    Device(SocketAddrV4, Vec<u8>),
    Reply(u16, SocketAddrV4, Vec<u8>),
}

#[derive(Default)]
struct Stats {
    searches_forwarded: u64,
    searches_deduped: u64,
    replies_delivered: u64,
    notifies_relayed: u64,
    dropped: BTreeMap<DropReason, u64>,
}

struct Relay {
    cfg: Config,
    addrs: Addrs,
    filter: StFilter,
    table: MappingTable,
    limiter: RateLimiter,
    notify_limiter: RateLimiter,
    pool: Vec<Arc<UdpSocket>>,
    raw: Option<RawSender>,
    relay_udp: Option<std::net::UdpSocket>,
    stats: Stats,
}

impl Relay {
    fn drop_pkt(&mut self, reason: DropReason, side: &str, src: SocketAddrV4) {
        *self.stats.dropped.entry(reason).or_default() += 1;
        debug!(?reason, side, %src, "dropped");
    }

    fn handle(&mut self, ev: Event, now: Instant) {
        match ev {
            Event::Client(src, data) => self.on_search(src, &data, now),
            Event::Reply(port, src, data) => self.on_reply(port, src, &data, now),
            Event::Device(src, data) => self.on_device(src, &data, now),
        }
    }

    fn on_search(&mut self, src: SocketAddrV4, data: &[u8], now: Instant) {
        let (st, mx) = match classify_search(&self.cfg, &self.filter, &self.addrs, src, data) {
            Ok(v) => v,
            Err(r) => return self.drop_pkt(r, "clients", src),
        };
        if !self.limiter.allow(*src.ip(), now) {
            return self.drop_pkt(DropReason::RateLimited, "clients", src);
        }
        let mx = mx
            .unwrap_or(self.cfg.default_mx_secs)
            .min(self.cfg.mx_cap_secs);
        let ttl = Duration::from_secs(mx + self.cfg.expiry_grace_secs);
        let alloc = match self.table.get_or_insert(src, st, now, ttl) {
            Some(a) => a,
            None => {
                warn!(client = %src, st, active = self.table.active(), "mapping table full, search dropped");
                return self.drop_pkt(DropReason::TableFull, "clients", src);
            }
        };
        let port = alloc.port();
        let sock = &self.pool[(port - self.cfg.port_range.start) as usize];
        match sock.try_send_to(data, SocketAddr::V4(SSDP_ADDR)) {
            Ok(_) => match alloc {
                Alloc::New(_) => {
                    self.stats.searches_forwarded += 1;
                    debug!(client = %src, st, port, mx, "search forwarded");
                }
                Alloc::Existing(_) => {
                    self.stats.searches_deduped += 1;
                    debug!(client = %src, st, port, "repeat search forwarded on existing mapping");
                }
            },
            Err(e) => {
                warn!(client = %src, port, error = %e, "forwarding search failed");
                self.drop_pkt(DropReason::SendFailed, "devices", src);
            }
        }
    }

    fn on_reply(&mut self, port: u16, src: SocketAddrV4, data: &[u8], now: Instant) {
        if let Err(r) = classify_reply(&self.cfg, &self.addrs, src, data) {
            return self.drop_pkt(r, "pool", src);
        }
        let (cap, per_device) = (
            self.cfg.max_replies_per_search,
            self.cfg.max_replies_per_device,
        );
        let Some(m) = self.table.lookup(port, now) else {
            return self.drop_pkt(DropReason::NoMapping, "pool", src);
        };
        if !m.reply_allowed(*src.ip(), cap, per_device) {
            m.capped += 1;
            return self.drop_pkt(DropReason::ReplyCapReached, "pool", src);
        }
        let client = m.client;
        let result = match self.cfg.reply_mode {
            ReplyMode::Spoof => match (
                build_ipv4_udp(src, client, self.cfg.reply_ttl, data),
                &self.raw,
            ) {
                (Some(pkt), Some(raw)) => raw.send(&pkt, *client.ip()).map(|_| ()),
                _ => Err(std::io::Error::other("cannot build packet")),
            },
            ReplyMode::RelayAddr => match &self.relay_udp {
                Some(s) => s.send_to(data, client).map(|_| ()),
                None => Err(std::io::Error::other("no relay_addr socket")),
            },
        };
        match result {
            Ok(()) => {
                // Re-borrow: the send above needed &self.
                if let Some(m) = self.table.lookup(port, now) {
                    m.note_reply(*src.ip());
                }
                self.stats.replies_delivered += 1;
                debug!(from = %src, to = %client, port, "reply delivered");
            }
            Err(e) => {
                warn!(from = %src, to = %client, error = %e, "delivering reply failed");
                self.drop_pkt(DropReason::SendFailed, "clients", src);
            }
        }
    }

    fn on_device(&mut self, src: SocketAddrV4, data: &[u8], now: Instant) {
        if let Err(r) = classify_notify(&self.cfg, &self.filter, &self.addrs, src, data) {
            return self.drop_pkt(r, "devices", src);
        }
        if !self.cfg.relay_notify {
            return;
        }
        if !self.notify_limiter.allow(*src.ip(), now) {
            return self.drop_pkt(DropReason::NotifyRateLimited, "devices", src);
        }
        let dst = SocketAddrV4::new(SSDP_GROUP, SSDP_PORT);
        let result = match (
            build_ipv4_udp(src, dst, self.cfg.multicast_ttl, data),
            &self.raw,
        ) {
            (Some(pkt), Some(raw)) => raw.send(&pkt, SSDP_GROUP).map(|_| ()),
            _ => Err(std::io::Error::other("cannot build packet")),
        };
        match result {
            Ok(()) => {
                self.stats.notifies_relayed += 1;
                debug!(from = %src, "NOTIFY relayed to client network");
            }
            Err(e) => {
                warn!(from = %src, error = %e, "relaying NOTIFY failed");
                self.drop_pkt(DropReason::SendFailed, "clients", src);
            }
        }
    }

    fn sweep(&mut self, now: Instant) {
        for (port, m) in self.table.sweep(now) {
            let responders: Vec<String> = m
                .responders
                .iter()
                .map(|(ip, n)| format!("{ip}x{n}"))
                .collect();
            info!(
                client = %m.client,
                st = %m.st,
                port,
                searches = m.searches,
                replies = m.replies,
                capped = m.capped,
                responders = %responders.join(","),
                ms = now.duration_since(m.created).as_millis() as u64,
                "mapping closed"
            );
        }
        self.limiter.prune(now, BUCKET_IDLE);
        self.notify_limiter.prune(now, BUCKET_IDLE);
    }

    fn log_stats(&self) {
        let s = &self.stats;
        let dropped: Vec<String> = s
            .dropped
            .iter()
            .map(|(k, v)| format!("{k:?}={v}"))
            .collect();
        info!(
            searches = s.searches_forwarded,
            repeats = s.searches_deduped,
            replies = s.replies_delivered,
            notifies = s.notifies_relayed,
            active = self.table.active(),
            dropped = %dropped.join(","),
            "stats"
        );
    }
}

fn v4(addr: SocketAddr) -> Option<SocketAddrV4> {
    match addr {
        SocketAddr::V4(a) => Some(a),
        SocketAddr::V6(_) => None,
    }
}

fn spawn_listener<F>(sock: Arc<UdpSocket>, tx: mpsc::Sender<Event>, name: &'static str, wrap: F)
where
    F: Fn(SocketAddrV4, Vec<u8>) -> Event + Send + 'static,
{
    tokio::spawn(async move {
        let mut buf = vec![0u8; RECV_BUF];
        loop {
            match sock.recv_from(&mut buf).await {
                Ok((n, from)) => {
                    let Some(from) = v4(from) else { continue };
                    if tx.send(wrap(from, buf[..n].to_vec())).await.is_err() {
                        return;
                    }
                }
                Err(e) => {
                    warn!(socket = name, error = %e, "recv failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    });
}

pub async fn run(cfg: Config, addrs: Addrs) -> Result<()> {
    let clients = Arc::new(UdpSocket::from_std(net::multicast_listener(
        &cfg.clients.iface,
        addrs.clients,
    )?)?);
    let devices = Arc::new(UdpSocket::from_std(net::multicast_listener(
        &cfg.devices.iface,
        addrs.devices,
    )?)?);

    let mut pool = Vec::with_capacity(cfg.port_range.len());
    for port in cfg.port_range.start..=cfg.port_range.end {
        let s = net::pool_socket(&cfg.devices.iface, addrs.devices, port, cfg.multicast_ttl)?;
        pool.push(Arc::new(UdpSocket::from_std(s)?));
    }

    let raw = if cfg.reply_mode == ReplyMode::Spoof || cfg.relay_notify {
        Some(RawSender::new(&cfg.clients.iface, addrs.clients)?)
    } else {
        None
    };
    let relay_udp = if cfg.reply_mode == ReplyMode::RelayAddr {
        Some(net::client_udp(&cfg.clients.iface, addrs.clients)?)
    } else {
        None
    };

    let (tx, mut rx) = mpsc::channel::<Event>(1024);
    spawn_listener(clients, tx.clone(), "clients", Event::Client);
    spawn_listener(devices, tx.clone(), "devices", Event::Device);
    for (i, s) in pool.iter().enumerate() {
        let port = cfg.port_range.start + i as u16;
        spawn_listener(s.clone(), tx.clone(), "pool", move |src, d| {
            Event::Reply(port, src, d)
        });
    }
    drop(tx);

    info!(
        clients = %format!("{} {}", cfg.clients.iface, addrs.clients),
        devices = %format!("{} {}", cfg.devices.iface, addrs.devices),
        ports = %format!("{}-{}", cfg.port_range.start, cfg.port_range.end),
        reply_mode = ?cfg.reply_mode,
        relay_notify = cfg.relay_notify,
        st_allow = %cfg.st_allow.join(","),
        "ssdp-proxy running"
    );

    let mut relay = Relay {
        filter: StFilter::new(&cfg.st_allow),
        table: MappingTable::new(
            cfg.port_range.start,
            cfg.port_range.end,
            cfg.mapping_limit(),
        ),
        limiter: RateLimiter::new(cfg.rate_per_sec, cfg.burst),
        notify_limiter: RateLimiter::new(cfg.notify_rate_per_sec, cfg.notify_burst),
        pool,
        raw,
        relay_udp,
        stats: Stats::default(),
        addrs,
        cfg,
    };

    let mut sweep = tokio::time::interval(SWEEP_EVERY);
    sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let stats_every = match relay.cfg.stats_interval_secs {
        0 => Duration::from_secs(u64::MAX / 4),
        n => Duration::from_secs(n),
    };
    let mut stats =
        tokio::time::interval_at(tokio::time::Instant::now() + stats_every, stats_every);
    let mut sigterm = signal(SignalKind::terminate())?;
    let mut sigint = signal(SignalKind::interrupt())?;

    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Some(ev) => relay.handle(ev, Instant::now()),
                None => anyhow::bail!("all listeners stopped"),
            },
            _ = sweep.tick() => relay.sweep(Instant::now()),
            _ = stats.tick() => relay.log_stats(),
            _ = sigterm.recv() => break,
            _ = sigint.recv() => break,
        }
    }
    relay.sweep(Instant::now() + Duration::from_secs(3600));
    relay.log_stats();
    info!("ssdp-proxy stopping");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIDES: &str = r#"
        clients = { iface = "eth0", subnet = "192.168.1.0/24" }
        devices = { iface = "eth1", subnet = "192.168.5.0/24" }
    "#;

    fn cfg() -> Config {
        Config::from_toml(SIDES).unwrap()
    }
    fn own() -> Addrs {
        Addrs {
            clients: Ipv4Addr::new(192, 168, 1, 10),
            devices: Ipv4Addr::new(192, 168, 5, 10),
        }
    }
    fn sa(s: &str) -> SocketAddrV4 {
        s.parse().unwrap()
    }
    const SEARCH: &[u8] = b"M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nST: roku:ecp\r\nMX: 3\r\n\r\n";
    const NOTIFY: &[u8] = b"NOTIFY * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nNT: roku:ecp\r\nNTS: ssdp:alive\r\n\r\n";
    const REPLY: &[u8] =
        b"HTTP/1.1 200 OK\r\nST: roku:ecp\r\nLOCATION: http://192.168.5.20:8060/\r\n\r\n";

    #[test]
    fn search_accepted_from_client_network() {
        let c = cfg();
        let f = StFilter::new(&c.st_allow);
        assert_eq!(
            classify_search(&c, &f, &own(), sa("192.168.1.50:5000"), SEARCH),
            Ok(("roku:ecp", Some(3)))
        );
    }

    #[test]
    fn search_rejections() {
        let c = cfg();
        let f = StFilter::new(&c.st_allow);
        let o = own();
        // Own address (loop prevention)
        assert_eq!(
            classify_search(&c, &f, &o, sa("192.168.1.10:1900"), SEARCH),
            Err(DropReason::OwnAddress)
        );
        // Device-network host, or a source outside the client subnet
        assert_eq!(
            classify_search(&c, &f, &o, sa("192.168.5.20:1900"), SEARCH),
            Err(DropReason::ForeignSource)
        );
        assert_eq!(
            classify_search(&c, &f, &o, sa("192.168.2.5:1900"), SEARCH),
            Err(DropReason::ForeignSource)
        );
        assert_eq!(
            classify_search(&c, &f, &o, sa("192.168.1.50:0"), SEARCH),
            Err(DropReason::ForeignSource)
        );
        // Not M-SEARCH
        assert_eq!(
            classify_search(&c, &f, &o, sa("192.168.1.50:5000"), NOTIFY),
            Err(DropReason::WrongKind)
        );
        assert_eq!(
            classify_search(&c, &f, &o, sa("192.168.1.50:5000"), b"junk"),
            Err(DropReason::NotSsdp)
        );
        // ST not allowed / missing
        let other =
            b"M-SEARCH * HTTP/1.1\r\nST: urn:schemas-upnp-org:device:MediaRenderer:1\r\n\r\n";
        assert_eq!(
            classify_search(&c, &f, &o, sa("192.168.1.50:5000"), other),
            Err(DropReason::StDenied)
        );
        let none = b"M-SEARCH * HTTP/1.1\r\nMX: 1\r\n\r\n";
        assert_eq!(
            classify_search(&c, &f, &o, sa("192.168.1.50:5000"), none),
            Err(DropReason::StDenied)
        );
    }

    #[test]
    fn reply_checks() {
        let c = cfg();
        let o = own();
        assert_eq!(
            classify_reply(&c, &o, sa("192.168.5.20:1900"), REPLY),
            Ok(())
        );
        // Ephemeral source port is fine (DIAL device 192.168.5.40).
        assert_eq!(
            classify_reply(&c, &o, sa("192.168.5.40:36905"), REPLY),
            Ok(())
        );
        assert_eq!(
            classify_reply(&c, &o, sa("192.168.5.10:1900"), REPLY),
            Err(DropReason::OwnAddress)
        );
        assert_eq!(
            classify_reply(&c, &o, sa("192.168.1.50:1900"), REPLY),
            Err(DropReason::ForeignSource)
        );
        assert_eq!(
            classify_reply(&c, &o, sa("192.168.5.20:1900"), SEARCH),
            Err(DropReason::WrongKind)
        );
        let restricted =
            Config::from_toml(&format!("{SIDES}\ndevice_sources = [\"192.168.5.20\"]")).unwrap();
        assert_eq!(
            classify_reply(&restricted, &o, sa("192.168.5.40:1900"), REPLY),
            Err(DropReason::ForeignSource)
        );
    }

    #[test]
    fn media_never_relays_searches() {
        let c = cfg();
        let f = StFilter::new(&c.st_allow);
        let o = own();
        assert_eq!(
            classify_notify(&c, &f, &o, sa("192.168.5.20:1900"), NOTIFY),
            Ok(())
        );
        assert_eq!(
            classify_notify(&c, &f, &o, sa("192.168.5.20:1900"), SEARCH),
            Err(DropReason::WrongKind)
        );
        assert_eq!(
            classify_notify(&c, &f, &o, sa("192.168.5.10:41900"), NOTIFY),
            Err(DropReason::OwnAddress)
        );
        let other = b"NOTIFY * HTTP/1.1\r\nNT: urn:schemas-upnp-org:device:MediaRenderer:1\r\nNTS: ssdp:alive\r\n\r\n";
        assert_eq!(
            classify_notify(&c, &f, &o, sa("192.168.5.20:1900"), other),
            Err(DropReason::StDenied)
        );
    }
}
