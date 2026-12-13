# ssdp-proxy

**Discover Rokus, smart TVs and other SSDP/DIAL devices across VLANs, without opening your firewall from the device VLAN back into your main LAN.**

`ssdp-proxy` is a small static Linux binary (about 1.5 MB, written in Rust). It runs on any host with a leg on both networks: a VM, an LXC container, a Raspberry Pi, or a router. It proxies SSDP discovery between the two, so the Roku app, YouTube's "cast to TV" (DIAL), and other UPnP/SSDP clients on your phone find devices that live on a separate IoT or media VLAN.

[![CI](https://github.com/s-retlaw/ssdp-proxy/actions/workflows/ci.yml/badge.svg)](https://github.com/s-retlaw/ssdp-proxy/actions/workflows/ci.yml)

---

## Is this for you?

You probably want this if:

- You moved your **Roku / smart TV / streaming devices to their own VLAN** (IoT, media, guest) and now:
  - the **Roku mobile app says "no devices found"**,
  - **YouTube / Netflix don't offer your Roku or TV as a cast target** (these use DIAL, which is SSDP-based),
  - but everything works again if the phone joins the devices' network.
- You already tried a **multicast relay / IGMP proxy / "UPnP repeater"** and the search does reach the devices' VLAN, but **still nothing shows up**.
- Your router/firewall (UniFi, pfSense, OPNsense, OpenWrt, MikroTik, ...) **blocks the device VLAN from initiating traffic into your main LAN**, and you want to keep it that way.

You do **not** need this for **Chromecast / Google Cast, AirPlay, HomeKit, Sonos, or Spotify Connect**. Those discover devices with **mDNS (Bonjour)**, not SSDP, so use an mDNS reflector for them (Avahi `enable-reflector=yes`, or your router's "mDNS" toggle). The two can run side by side.

## Why plain multicast relays don't work

SSDP discovery is a two-step exchange:

1. The phone multicasts an **M-SEARCH** to `239.255.255.250:1900`.
2. Each device answers with a **unicast** `HTTP/1.1 200 OK` straight to the phone's IP and port.

Multicast doesn't cross VLANs, so a relay is needed for step 1. A typical relay re-sends the search on the device VLAN *with the phone's address as the source*. The device then sends its step-2 reply to the phone's IP, **through the router**. To the router's firewall that reply is a new, unsolicited flow from the device VLAN to the LAN, because the search went to a multicast address and never created a connection-tracking entry. If you block device → LAN traffic, the reply is dropped and the phone sees nothing.

The usual workaround is a firewall hole for UDP from the devices (source port 1900) to every client port on your LAN. Some relays avoid that by sending replies to "the most recent searcher". That misdelivers as soon as two clients search at once, and a single phone uses dozens of source ports a minute.

## How ssdp-proxy solves it

It acts as the searcher itself, so every packet stays inside one subnet and the router never sees discovery traffic:

```
 client network (e.g. VLAN 1)                         device network (e.g. VLAN 5)
 ───────────────────────────                          ────────────────────────────
 phone 192.168.1.50:50123
   │ M-SEARCH → 239.255.255.250:1900
   ▼
 [ssdp-proxy eth0 192.168.1.10]    allow-list + rate limit
                                   new mapping: port 41907 → 192.168.1.50:50123
                                   [ssdp-proxy eth1 192.168.5.10:41907]
                                     │ M-SEARCH → 239.255.255.250:1900
                                     ▼
                                   Roku 192.168.5.20:1900
                                     │ 200 OK (unicast, same subnet)
                                     ▼
                                   [ssdp-proxy eth1 :41907] → look up mapping
 [ssdp-proxy eth0]  ◀────────────────┘
   │ 200 OK, source 192.168.5.20:1900 (preserved), dest 192.168.1.50:50123
   ▼
 phone: "Found Roku at http://192.168.5.20:8060/"
   │ then connects to the Roku directly (TCP 8060), client → device, through the router
```

- **Each search gets its own port** (from `41900–41999`) on the device side, mapped to the exact client IP:port and search type. Any number of clients can search at once, and each gets only its own answers.
- **Replies keep the device's own IP and port as the source** (via a raw socket), so the client sees exactly what it would on a flat network. The `LOCATION:` URL in the reply already points at the device, and the client then talks to it directly. A plain-UDP fallback (`reply_mode = "relay_addr"`) is available.
- **Device announcements** (`NOTIFY ssdp:alive/byebye`) are relayed onto the client network, with the source preserved.
- **Nothing flows the other way.** Searches from the device network are never relayed to your LAN. The proxy is not a router: IP forwarding stays off, and no other traffic is passed.

The only firewall rule you need on the router is the one you probably already have: **client network → device network**, so the phone can reach the device after discovering it (for example TCP 8060 for Roku ECP, or the port in the device's DIAL `LOCATION` URL).

## Features

- Allow-list of search and announcement types (`roku:ecp` and DIAL by default).
- Per-client search rate limit (default 20/s, burst 40).
- Flood protection against misbehaving devices: a per-device NOTIFY rate limit, plus a cap on replies per device and per search.
- Short TTL (2) on delivered replies, so device-sourced packets can never be routed beyond the LAN.
- Loop prevention: packets from the proxy's own addresses are ignored.
- Exits with status 1 if either interface lacks its expected IPv4 address, so systemd keeps retrying until DHCP is done.
- One thread, about 2 MB of RAM (1.6 MiB measured during the flood test), a static musl binary with no runtime dependencies. The only privilege needed is `CAP_NET_RAW`.
- Linux only, IPv4 only. Builds for `x86_64` and `aarch64`.

## Quick start

**1. A host on both networks.** This can be a VM or container with one NIC per VLAN, or VLAN subinterfaces (`eth0.5`) on a single trunk port. It needs an IPv4 address on each network, and IP forwarding off. See [docs/DEPLOY.md](docs/DEPLOY.md) for Proxmox LXC, VM, bare-metal and Docker setups.

**2. Get the binary.** Either download it from [Releases](https://github.com/s-retlaw/ssdp-proxy/releases):

```sh
curl -LO https://github.com/s-retlaw/ssdp-proxy/releases/latest/download/ssdp-proxy-x86_64-linux-musl   # or -aarch64-linux-musl
sudo install -m 0755 ssdp-proxy-x86_64-linux-musl /usr/local/bin/ssdp-proxy
```

or build it yourself:

```sh
cargo build --release --target x86_64-unknown-linux-musl   # needs: rustup target add x86_64-unknown-linux-musl
# or, with only Docker installed:
docker build --target export -o dist .                     # → dist/ssdp-proxy
```

**3. Configure.** Only the two interfaces and subnets are required:

```sh
sudo install -D -m 0644 config/ssdp-proxy.toml /etc/ssdp-proxy/config.toml
sudo $EDITOR /etc/ssdp-proxy/config.toml
```

```toml
clients = { iface = "eth0", subnet = "192.168.1.0/24" }   # where phones/laptops are
devices = { iface = "eth1", subnet = "192.168.5.0/24" }   # where Rokus/TVs are
```

**4. Open the proxy host's own firewall**, if it has one, so device replies can reach the per-search ports. See [deploy/nftables-snippet.nft](deploy/nftables-snippet.nft):

```
iifname "eth1" ip saddr 192.168.5.0/24 ip daddr 192.168.5.10 udp dport 41900-41999 accept
```

**5. Check, then run it as a service:**

```sh
sudo /usr/local/bin/ssdp-proxy --check     # → ok: clients eth0 192.168.1.10 (...), devices eth1 192.168.5.10 (...)
sudo useradd --system --no-create-home --shell /usr/sbin/nologin ssdp-proxy
sudo install -m 0644 deploy/ssdp-proxy.service /etc/systemd/system/
sudo systemctl daemon-reload && sudo systemctl enable --now ssdp-proxy
journalctl -u ssdp-proxy -f
```

**6. Verify from a client machine** on the client network:

```sh
python3 tools/ssdp-search.py roku:ecp
# 192.168.5.20:1900    roku:ecp    http://192.168.5.20:8060/
# 192.168.5.21:1900   roku:ecp    http://192.168.5.21:8060/
```

The proxy logs one line per search:

```
INFO mapping closed client=192.168.1.50:50123 st=roku:ecp port=41907 searches=1 replies=2 capped=0 responders=192.168.5.99x1,192.168.5.166x1 ms=3002
```

## Configuration

`/etc/ssdp-proxy/config.toml`. Only `clients` and `devices` are required. [config/ssdp-proxy.toml](config/ssdp-proxy.toml) documents every key.

| Key | Default | Meaning |
| --- | --- | --- |
| `clients` | *required* | `{ iface, subnet }` of the network where searching clients are |
| `devices` | *required* | `{ iface, subnet }` of the network where the devices are |
| `device_sources` | whole `devices.subnet` | Restrict which device IPs or prefixes may answer or announce |
| `st_allow` | `roku:ecp`, DIAL, `ssdp:all`, `upnp:rootdevice` | Search/announcement types that are relayed |
| `port_range` | `41900–41999` | Per-search ports on the device side (firewall must allow them) |
| `max_mappings` | `100` | Concurrent searches in flight |
| `mx_cap_secs` / `expiry_grace_secs` / `default_mx_secs` | `5` / `2` / `3` | Mapping lifetime = min(MX, cap) + grace |
| `rate_per_sec` / `burst` | `20` / `40` | Search rate limit per client IP |
| `notify_rate_per_sec` / `notify_burst` | `10` / `30` | NOTIFY rate limit per device IP |
| `max_replies_per_search` / `max_replies_per_device` | `256` / `32` | Reply flood caps |
| `reply_ttl` | `2` | IP TTL on delivered replies |
| `reply_mode` | `spoof` | `spoof` (device IP as source) or `relay_addr` (proxy's IP as source) |
| `relay_notify` | `true` | Relay device announcements to the client network |
| `log_level` | `info` | `debug` logs every dropped packet with a reason |
| `stats_interval_secs` | `900` | Periodic counters line, 0 disables it |

**Common search types:**

| Search type (`ST`) | Used for |
| --- | --- |
| `roku:ecp` | Roku mobile app, Roku remotes, Home Assistant Roku integration |
| `urn:dial-multiscreen-org:service:dial:1` | DIAL: YouTube/Netflix casting to Rokus and smart TVs (Samsung, LG, Sony, Fire TV) |
| `upnp:rootdevice`, `ssdp:all` | Generic UPnP discovery |
| `urn:schemas-upnp-org:device:MediaRenderer:1` | DLNA renderers (not allowed by default) |

## Troubleshooting

| Symptom | Check |
| --- | --- |
| Service keeps restarting with `has no IPv4 address in ...` | The interface name or subnet in the config doesn't match `ip -4 addr`, or DHCP isn't done yet. The service retries every 10 s. |
| `journalctl` shows no `mapping closed` lines | Searches aren't reaching the proxy. Check the proxy host's firewall (UDP 1900 from the client subnet), IGMP snooping on the switch, and that the client really is on `clients.subnet`. Run with `log_level = "debug"` to see drop reasons. |
| `mapping closed ... replies=0` | The search went out but nothing answered. Run `tcpdump -ni <devices iface> udp portrange 41900-41999`. If replies show up there, the proxy host's firewall is blocking them (step 4). If not, the device isn't answering. |
| The app finds the device but can't control or play | That's the follow-up connection, client → device. Allow it on your router, for example TCP 8060 for Roku. |
| One client app ignores replies | Try `reply_mode = "relay_addr"`. |
| `stats` shows a growing `NotifyRateLimited` / `ReplyCapReached` count | A device on the device network is flooding. `debug` logs show which one. |

There's more in [docs/DEPLOY.md](docs/DEPLOY.md#troubleshooting).

## How it compares

| Approach | Problem |
| --- | --- |
| Firewall rule: devices UDP/1900 → all LAN ports | Opens a broad device → LAN hole. That's what this project avoids. |
| `multicast-relay`, `udp-broadcast-relay-redux`, `igmpproxy`, `smcroute` | They forward the search but not the unicast reply, so you still need the firewall hole above, or the relay sends replies to the most recent searcher only. |
| Avahi reflector / mDNS repeater | Different protocol (mDNS). Right for Chromecast/AirPlay, does nothing for SSDP/DIAL. |
| Put the phone on the device VLAN | Defeats the point of the VLAN. |
| **ssdp-proxy** | Per-search mapping, replies delivered on-link, no device → LAN rule. SSDP only, IPv4 only. |

## Testing

```sh
cargo test          # unit tests: parsing, checksums, mapping table, rate limits, config, packet filters
test/e2e/run.sh     # Docker end-to-end test (Linux + Docker Compose)
```

The end-to-end test creates two **internal Docker networks that cannot reach each other**, standing in for the VLANs. On the device network it runs fake devices: two Rokus, a DIAL device that answers from random ports, a DLNA renderer, and a misbehaving device that floods. On the client network it runs two clients with strict reverse-path filtering. The proxy sits between them with only `CAP_NET_RAW`. The test covers:

- the baseline (no proxy, no replies)
- correct discovery with the device's source preserved
- allow-list filtering
- two clients searching in parallel
- NOTIFY relaying, and device-network M-SEARCH never leaking to clients
- rate and flood limits
- reply TTL
- startup checks and a clean exit on SIGTERM

It runs in both reply modes. CI runs all of it on every push.

## For AI agents and automation

Compact facts for tools that install or troubleshoot this. Contributors should see [AGENTS.md](AGENTS.md).

- **Purpose:** make SSDP/DIAL discovery work from a client VLAN to a device VLAN with no device → client firewall rule. Use it for "Roku app can't find Roku on another VLAN" and "YouTube can't cast to Roku/TV across VLANs". Not for mDNS/Chromecast/AirPlay.
- **Requirements:** a Linux host with an IPv4 address on both networks (two NICs or VLAN subinterfaces), `CAP_NET_RAW`, and IP forwarding not required.
- **Install:** a static binary to `/usr/local/bin/ssdp-proxy`, config at `/etc/ssdp-proxy/config.toml` (set `clients` and `devices`), the unit `deploy/ssdp-proxy.service`.
- **Firewall on the proxy host:** accept UDP dport 1900 to `239.255.255.250` from both subnets, IGMP, and UDP dport `41900-41999` from the device subnet to the proxy's device-side IP.
- **Firewall on the router:** allow client → device for the control protocol (Roku TCP 8060, or the DIAL `LOCATION` port). Do not add device → client rules.
- **Health checks:**
  - `ssdp-proxy --check --config /etc/ssdp-proxy/config.toml` exits 0 when both interfaces have their addresses.
  - `systemctl is-active ssdp-proxy`.
  - `python3 tools/ssdp-search.py roku:ecp`, run from a client-network host, lists the devices.
- **Logs:** `journalctl -u ssdp-proxy`. Look for `mapping closed` (one line per search, with reply counts) and `stats` (counters plus drop reasons: `StDenied`, `RateLimited`, `NotifyRateLimited`, `ReplyCapReached`, `NoMapping`, `ForeignSource`, `OwnAddress`, `SendFailed`, `TableFull`, `NotSsdp`, `WrongKind`).

## License

MIT. See [LICENSE](LICENSE).
