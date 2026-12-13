//! ssdp-proxy: per-search SSDP proxy that lets clients on one network (VLAN)
//! discover SSDP/DIAL devices (Roku, smart TVs, ...) on another.
//! See README.md and RUST-RELAY-SPEC.md.

mod config;
mod mapping;
mod net;
mod packet;
mod ratelimit;
mod relay;
mod ssdp;

use anyhow::{bail, Result};
use clap::Parser;
use config::Config;
use std::path::PathBuf;
use std::process::ExitCode;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    version,
    about = "Per-search SSDP proxy: lets clients on one VLAN discover SSDP/DIAL devices (Roku, TVs) on another"
)]
struct Args {
    /// Path to the TOML config file.
    #[arg(short, long, default_value = "/etc/ssdp-proxy/config.toml")]
    config: PathBuf,

    /// Validate the config and interface addresses, then exit (0 = ready).
    #[arg(long)]
    check: bool,
}

fn resolve(cfg: &Config) -> Result<relay::Addrs> {
    let find = |side: &config::Side, name: &str| -> Result<_> {
        match net::iface_ipv4_in(&side.iface, &side.subnet)? {
            Some(ip) => Ok(ip),
            None => bail!(
                "{name} interface {} has no IPv4 address in {}",
                side.iface,
                side.subnet
            ),
        }
    };
    Ok(relay::Addrs {
        clients: find(&cfg.clients, "clients")?,
        devices: find(&cfg.devices, "devices")?,
    })
}

fn run(args: Args) -> Result<()> {
    let cfg = Config::load(&args.config)?;

    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(&cfg.log_level));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_ansi(false)
        .init();

    let addrs = resolve(&cfg)?;
    if net::ipv4_forwarding_enabled() == Some(true) {
        warn!("net.ipv4.ip_forward is 1; this proxy does not need forwarding");
    }
    if args.check {
        println!(
            "ok: clients {} {} ({}), devices {} {} ({})",
            cfg.clients.iface,
            addrs.clients,
            cfg.clients.subnet,
            cfg.devices.iface,
            addrs.devices,
            cfg.devices.subnet
        );
        return Ok(());
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(relay::run(cfg, addrs))?;
    info!("exited cleanly");
    Ok(())
}

fn main() -> ExitCode {
    let args = Args::parse();
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // stderr goes to the journal under systemd.
            eprintln!("ssdp-proxy: error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
