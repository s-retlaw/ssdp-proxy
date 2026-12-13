//! TOML configuration with defaults matching RUST-RELAY-SPEC.md.

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::fmt;
use std::net::Ipv4Addr;
use std::path::Path;
use std::str::FromStr;

/// An IPv4 prefix such as `192.168.5.0/24`. A bare address means `/32`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct Ipv4Net {
    addr: Ipv4Addr,
    prefix: u8,
}

impl Ipv4Net {
    pub fn new(addr: Ipv4Addr, prefix: u8) -> Result<Self> {
        if prefix > 32 {
            bail!("prefix length {prefix} exceeds 32");
        }
        Ok(Self { addr, prefix })
    }

    fn mask(&self) -> u32 {
        if self.prefix == 0 {
            0
        } else {
            u32::MAX << (32 - self.prefix)
        }
    }

    pub fn network(&self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.addr) & self.mask())
    }

    pub fn contains(&self, ip: Ipv4Addr) -> bool {
        u32::from(ip) & self.mask() == u32::from(self.addr) & self.mask()
    }

    /// True if the two prefixes share any address.
    pub fn overlaps(&self, other: &Ipv4Net) -> bool {
        self.contains(other.network()) || other.contains(self.network())
    }
}

impl FromStr for Ipv4Net {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        let s = s.trim();
        let (a, p) = match s.split_once('/') {
            Some((a, p)) => (
                a,
                p.parse::<u8>()
                    .with_context(|| format!("bad prefix in {s:?}"))?,
            ),
            None => (s, 32),
        };
        let addr = a
            .parse::<Ipv4Addr>()
            .with_context(|| format!("bad IPv4 address in {s:?}"))?;
        Ipv4Net::new(addr, p)
    }
}

impl TryFrom<String> for Ipv4Net {
    type Error = anyhow::Error;
    fn try_from(s: String) -> Result<Self> {
        s.parse()
    }
}

impl fmt::Display for Ipv4Net {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.network(), self.prefix)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Side {
    /// Interface name, e.g. `eth0`.
    pub iface: String,
    /// The subnet the interface's IPv4 address must be in; also the
    /// accepted source range for packets on this side.
    pub subnet: Ipv4Net,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortRange {
    pub start: u16,
    pub end: u16,
}

impl PortRange {
    pub fn len(&self) -> usize {
        (self.end as usize).saturating_sub(self.start as usize) + 1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyMode {
    /// Raw IPv4 send with the responder's IP and port as the source.
    Spoof,
    /// Plain UDP send from the proxy's own address on the client network.
    RelayAddr,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Network where searching clients (phones, laptops, TVs' remote apps) live.
    /// Required in the config file.
    pub clients: Side,
    /// Network where the discoverable devices (Rokus, DIAL/UPnP devices) live.
    /// Required in the config file.
    pub devices: Side,
    /// Device-network hosts whose replies/NOTIFYs are relayed. Empty = the whole devices subnet.
    pub device_sources: Vec<Ipv4Net>,
    /// Allowed M-SEARCH `ST` / NOTIFY `NT` values (case-insensitive).
    pub st_allow: Vec<String>,
    pub port_range: PortRange,
    pub max_mappings: usize,
    pub mx_cap_secs: u64,
    pub default_mx_secs: u64,
    pub expiry_grace_secs: u64,
    /// Per-client search rate (tokens/second) and bucket size.
    pub rate_per_sec: f64,
    pub burst: f64,
    /// NOTIFY rate per device-network source (messages/second) and bucket size.
    pub notify_rate_per_sec: f64,
    pub notify_burst: f64,
    /// Replies delivered per search mapping, in total and per responding
    /// device; extra replies are dropped.
    pub max_replies_per_search: u32,
    pub max_replies_per_device: u32,
    /// IP TTL on replies delivered to clients (they are on-link).
    pub reply_ttl: u8,
    pub reply_mode: ReplyMode,
    /// Relay device NOTIFY (ssdp:alive/byebye) onto the client network's multicast group.
    pub relay_notify: bool,
    /// TTL used for multicast sends on both sides.
    pub multicast_ttl: u8,
    /// Default log filter when RUST_LOG is not set.
    pub log_level: String,
    /// Interval for the summary counters log line; 0 disables it.
    pub stats_interval_secs: u64,
}

/// Defaults for everything except `clients` and `devices`, which must be set
/// in the config file (the values here only fill the struct).
impl Default for Config {
    fn default() -> Self {
        Self {
            clients: Side {
                iface: "eth0".into(),
                subnet: "192.168.1.0/24".parse().unwrap(),
            },
            devices: Side {
                iface: "eth1".into(),
                subnet: "192.168.5.0/24".parse().unwrap(),
            },
            device_sources: Vec::new(),
            st_allow: vec![
                "roku:ecp".into(),
                "urn:dial-multiscreen-org:service:dial:1".into(),
                "ssdp:all".into(),
                "upnp:rootdevice".into(),
            ],
            port_range: PortRange {
                start: 41900,
                end: 41999,
            },
            max_mappings: 100,
            mx_cap_secs: 5,
            default_mx_secs: 3,
            expiry_grace_secs: 2,
            rate_per_sec: 20.0,
            burst: 40.0,
            notify_rate_per_sec: 10.0,
            notify_burst: 30.0,
            max_replies_per_search: 256,
            max_replies_per_device: 32,
            reply_ttl: 2,
            reply_mode: ReplyMode::Spoof,
            relay_notify: true,
            multicast_ttl: 2,
            log_level: "info".into(),
            stats_interval_secs: 900,
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        Self::from_toml(&text).with_context(|| format!("in config {}", path.display()))
    }

    pub fn from_toml(text: &str) -> Result<Self> {
        let table: toml::Table = toml::from_str(text)?;
        for key in ["clients", "devices"] {
            if !table.contains_key(key) {
                bail!("missing required `{key}` setting, e.g. {key} = {{ iface = \"eth0\", subnet = \"192.168.1.0/24\" }}");
            }
        }
        let mut cfg: Config = table.try_into()?;
        cfg.normalize();
        cfg.validate()?;
        Ok(cfg)
    }

    fn normalize(&mut self) {
        for s in &mut self.st_allow {
            *s = s.trim().to_ascii_lowercase();
        }
        if self.device_sources.is_empty() {
            self.device_sources.push(self.devices.subnet);
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.clients.iface == self.devices.iface {
            bail!("clients and devices must use different interfaces");
        }
        if self.clients.subnet.overlaps(&self.devices.subnet) {
            bail!(
                "clients subnet {} overlaps devices subnet {}",
                self.clients.subnet,
                self.devices.subnet
            );
        }
        for src in &self.device_sources {
            if !self.devices.subnet.contains(src.network()) {
                bail!(
                    "device_sources entry {src} is outside devices subnet {}",
                    self.devices.subnet
                );
            }
        }
        if self.port_range.start > self.port_range.end {
            bail!(
                "port_range start {} > end {}",
                self.port_range.start,
                self.port_range.end
            );
        }
        if self.port_range.start < 1024 {
            bail!("port_range must not include privileged ports (<1024)");
        }
        if self.port_range.len() > 4096 {
            bail!("port_range is larger than 4096 ports");
        }
        if self.max_mappings == 0 {
            bail!("max_mappings must be at least 1");
        }
        if self.st_allow.is_empty() || self.st_allow.iter().any(|s| s.is_empty()) {
            bail!("st_allow must list at least one non-empty ST");
        }
        if self.mx_cap_secs == 0 {
            bail!("mx_cap_secs must be at least 1");
        }
        if !(self.rate_per_sec > 0.0 && self.rate_per_sec.is_finite()) {
            bail!("rate_per_sec must be positive");
        }
        if !(self.burst >= 1.0 && self.burst.is_finite()) {
            bail!("burst must be at least 1");
        }
        if !(self.notify_rate_per_sec > 0.0 && self.notify_rate_per_sec.is_finite()) {
            bail!("notify_rate_per_sec must be positive");
        }
        if !(self.notify_burst >= 1.0 && self.notify_burst.is_finite()) {
            bail!("notify_burst must be at least 1");
        }
        if self.max_replies_per_search == 0 || self.max_replies_per_device == 0 {
            bail!("max_replies_per_search and max_replies_per_device must be at least 1");
        }
        if self.reply_ttl == 0 {
            bail!("reply_ttl must be at least 1");
        }
        if self.multicast_ttl == 0 {
            bail!("multicast_ttl must be at least 1");
        }
        Ok(())
    }

    /// Effective number of concurrent mappings: never more than the port range.
    pub fn mapping_limit(&self) -> usize {
        self.max_mappings.min(self.port_range.len())
    }

    pub fn device_source_allowed(&self, ip: Ipv4Addr) -> bool {
        self.device_sources.iter().any(|n| n.contains(ip))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = r#"
        clients = { iface = "eth0", subnet = "192.168.1.0/24" }
        devices = { iface = "eth1", subnet = "192.168.5.0/24" }
    "#;

    fn with_base(extra: &str) -> Result<Config> {
        // Later keys must not repeat BASE keys; tests that override a side
        // build their own text.
        Config::from_toml(&format!("{BASE}\n{extra}"))
    }

    #[test]
    fn minimal_config_gets_defaults() {
        let c = with_base("").unwrap();
        assert_eq!(c.clients.iface, "eth0");
        assert_eq!(c.devices.iface, "eth1");
        assert_eq!(c.port_range.start, 41900);
        assert_eq!(c.port_range.end, 41999);
        assert_eq!(c.mapping_limit(), 100);
        assert_eq!(c.reply_mode, ReplyMode::Spoof);
        assert_eq!(c.reply_ttl, 2);
        assert_eq!(c.max_replies_per_search, 256);
        assert_eq!(c.max_replies_per_device, 32);
        assert_eq!(c.notify_rate_per_sec, 10.0);
        assert_eq!(c.notify_burst, 30.0);
        assert!(c.st_allow.contains(&"roku:ecp".to_string()));
        // device_sources defaults to the whole devices subnet
        assert!(c.device_source_allowed("192.168.5.20".parse().unwrap()));
        assert!(!c.device_source_allowed("192.168.1.50".parse().unwrap()));
    }

    #[test]
    fn example_config_parses() {
        let text = include_str!("../config/ssdp-proxy.toml");
        let c = Config::from_toml(text).unwrap();
        assert_eq!(c.clients.subnet.to_string(), "192.168.1.0/24");
    }

    #[test]
    fn st_allow_is_lowercased_and_sources_restrictable() {
        let c = with_base(
            r#"
            st_allow = [" Roku:ECP "]
            device_sources = ["192.168.5.20", "192.168.5.21/32"]
            "#,
        )
        .unwrap();
        assert_eq!(c.st_allow, vec!["roku:ecp"]);
        assert!(c.device_source_allowed("192.168.5.20".parse().unwrap()));
        assert!(!c.device_source_allowed("192.168.5.40".parse().unwrap()));
    }

    #[test]
    fn rejects_bad_values() {
        let bad_extra = [
            "port_range = { start = 42000, end = 41999 }",
            "port_range = { start = 80, end = 100 }",
            "max_mappings = 0",
            "st_allow = []",
            "rate_per_sec = 0.0",
            "notify_rate_per_sec = 0.0",
            "notify_burst = 0.5",
            "max_replies_per_search = 0",
            "max_replies_per_device = 0",
            "reply_ttl = 0",
            "device_sources = [\"192.168.1.5\"]",
            "unknown_key = 1",
        ];
        for b in bad_extra {
            assert!(with_base(b).is_err(), "accepted: {b}");
        }
        let c = r#"clients = { iface = "eth0", subnet = "192.168.1.0/24" }"#;
        let bad_sides = [
            // same interface on both sides
            format!(
                r#"{c}
devices = {{ iface = "eth0", subnet = "192.168.5.0/24" }}"#
            ),
            // overlapping subnets
            format!(
                r#"{c}
devices = {{ iface = "eth1", subnet = "192.168.0.0/16" }}"#
            ),
            // bad prefix
            r#"clients = { iface = "eth0", subnet = "192.168.1.0/33" }
devices = { iface = "eth1", subnet = "192.168.5.0/24" }"#
                .to_string(),
        ];
        for b in &bad_sides {
            assert!(Config::from_toml(b).is_err(), "accepted: {b}");
        }
    }

    #[test]
    fn clients_and_devices_are_required() {
        let e = Config::from_toml("").unwrap_err().to_string();
        assert!(e.contains("clients"), "{e}");
        let e = Config::from_toml(r#"clients = { iface = "eth0", subnet = "192.168.1.0/24" }"#)
            .unwrap_err()
            .to_string();
        assert!(e.contains("devices"), "{e}");
    }

    #[test]
    fn mapping_limit_capped_by_range() {
        let c = with_base("port_range = { start = 41900, end = 41909 }").unwrap();
        assert_eq!(c.mapping_limit(), 10);
    }

    #[test]
    fn ipv4net_math() {
        let n: Ipv4Net = "192.168.5.10/24".parse().unwrap();
        assert_eq!(n.network(), Ipv4Addr::new(192, 168, 5, 0));
        assert!(n.contains(Ipv4Addr::new(192, 168, 5, 255)));
        assert!(!n.contains(Ipv4Addr::new(192, 168, 6, 0)));
        let all: Ipv4Net = "0.0.0.0/0".parse().unwrap();
        assert!(all.contains(Ipv4Addr::new(8, 8, 8, 8)));
    }
}
