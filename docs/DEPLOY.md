# Deploying ssdp-proxy

This guide covers picking a host, wiring it into both networks, installing the binary and the systemd service, firewall rules, verification, and rollback.

Throughout, the **client network** is where phones and laptops are (for example a main or trusted VLAN, `192.168.1.0/24`). The **device network** is where Rokus and TVs are (for example an IoT or media VLAN, `192.168.5.0/24`). Substitute your own values.

## 1. Choose a host

The proxy needs **one IPv4 address on each network** and the ability to send on both. Any of these works:

| Host | How it attaches to both VLANs |
| --- | --- |
| **Proxmox LXC container** (light, recommended) | Two `net` devices on a VLAN-aware bridge, one per VLAN tag. An unprivileged Debian container is fine. |
| **VM** (Proxmox, ESXi, Hyper-V, libvirt) | Two virtual NICs, one per VLAN or port group. |
| **Small Linux box / Raspberry Pi** | A trunk port with VLAN subinterfaces (`eth0.5`), or two NICs. Use the `aarch64` build on a Pi. |
| **Docker host** | Host networking, with the host already on both VLANs. See [Docker](#docker). |
| **Router that runs Linux** (OpenWrt, VyOS, ...) | It already has both interfaces. Use the static binary directly. |

Requirements:
- **Linux and IPv4.** Any distribution: the binary is static, with no glibc or OpenSSL dependency.
- **`CAP_NET_RAW`.** The provided systemd unit grants only this capability to an unprivileged user. Unprivileged LXC containers have it inside their namespace.
- **IP forwarding is not needed, and should stay off** (`net.ipv4.ip_forward = 0`). The proxy only relays SSDP in user space and warns if forwarding is on.
- **No default gateway on the device-side interface.** Keep the host's default route on the client side, or on a management network, so the host itself doesn't route between the networks.

### Example: Proxmox LXC

```sh
# VLAN-aware bridge vmbr0; VLAN 1 = clients, VLAN 5 = devices
pct create 150 local:vztmpl/debian-13-standard_*.tar.zst \
  --hostname ssdp-proxy --unprivileged 1 --cores 1 --memory 256 --swap 0 \
  --net0 name=eth0,bridge=vmbr0,tag=1,ip=dhcp \
  --net1 name=eth1,bridge=vmbr0,tag=5,ip=dhcp \
  --onboot 1
pct start 150
```

If the device-side DHCP server hands out a gateway, remove it (or use a static address with no gateway on `eth1`), so the container's default route stays on `eth0`.

On some managed switches and gateways, **VLAN 1/"Default" is untagged-only**: it isn't delivered tagged on a trunk port. If the container's client-side interface never gets a DHCP lease, make the client VLAN the port's native (untagged) network, or move the client network to a VLAN ID other than 1.

### Example: VLAN subinterfaces on a trunk port

```sh
# /etc/network/interfaces (ifupdown), host on VLAN 1 untagged + VLAN 5 tagged
auto eth0
iface eth0 inet dhcp

auto eth0.5
iface eth0.5 inet static
    address 192.168.5.10/24
```

Then set `devices = { iface = "eth0.5", subnet = "192.168.5.0/24" }`.

## 2. Install

```sh
# Binary: from Releases (x86_64 or aarch64), or build: see README
sudo install -m 0755 ssdp-proxy /usr/local/bin/ssdp-proxy

# Config: only clients/devices are required
sudo install -D -m 0644 config/ssdp-proxy.toml /etc/ssdp-proxy/config.toml
sudoedit /etc/ssdp-proxy/config.toml

# Pre-flight: both interfaces must have an address in their subnet
/usr/local/bin/ssdp-proxy --check --config /etc/ssdp-proxy/config.toml
# ok: clients eth0 192.168.1.10 (192.168.1.0/24), devices eth1 192.168.5.10 (192.168.5.0/24)

# Service
sudo useradd --system --no-create-home --shell /usr/sbin/nologin ssdp-proxy
sudo install -m 0644 deploy/ssdp-proxy.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now ssdp-proxy
journalctl -u ssdp-proxy -n 20 --no-pager    # expect: "ssdp-proxy running ..."
```

The unit restarts the proxy every 10 s if it exits. The proxy exits with status 1 when an interface has no address yet, so it simply waits for DHCP at boot.

## 3. Firewalls

### On the proxy host (if it filters input)

See [deploy/nftables-snippet.nft](../deploy/nftables-snippet.nft). You need:

1. UDP to `239.255.255.250:1900` from **both** subnets, on their interfaces.
2. **UDP to ports `41900–41999` on the device-side address, from the device subnet, from any source port.** Without this, every search ends in `replies=0`. Stateful "established" rules do not cover these replies, because the search went to a multicast address.
3. IGMP, so switches with IGMP snooping keep forwarding the SSDP group to the host.

Outbound traffic must be allowed. That is the default.

### On your router or gateway

- **Client → device:** allow the protocol the app uses after discovery, for example Roku ECP on TCP 8060, or the host:port in a DIAL device's `LOCATION` URL. Most "allow LAN to IoT" setups already do this.
- **Device → client:** nothing. Discovery never crosses the router.
- No multicast routing, IGMP proxy, or "multicast DNS" settings are needed for SSDP.

## 4. Verify

From a machine on the client network:

```sh
python3 tools/ssdp-search.py roku:ecp
python3 tools/ssdp-search.py urn:dial-multiscreen-org:service:dial:1
```

Each device should be listed with its own IP. The proxy's journal shows one `mapping closed ... replies=N responders=...` line per search.

To watch the packets on the proxy host:

```sh
tcpdump -ni any 'udp and (port 1900 or portrange 41900-41999)'
```

During a search you should see:
- `<client>.<port> > 239.255.255.250.1900` on the client interface,
- `<device-side IP>.419xx > 239.255.255.250.1900` on the device interface,
- `<device>.1900 > <device-side IP>.419xx`, the reply,
- `<device>.1900 > <client>.<port>` on the client interface, the delivery.

Then try the real apps: the Roku mobile app should list your Rokus, and YouTube should offer them as cast targets.

## 5. Tuning

- **Restrict which devices are visible:** `device_sources = ["192.168.5.20", "192.168.5.21"]`.
- **Hide everything except Roku/DIAL:** remove `ssdp:all` and `upnp:rootdevice` from `st_allow`.
- **A client ignores replies:** some clients reject a reply whose source differs from the address they expect. Set `reply_mode = "relay_addr"` and the replies come from the proxy's client-side IP. The `LOCATION` URL still points at the device.
- **Late replies dropped** (`NoMapping` in the stats): raise `expiry_grace_secs`.
- **Busy network:** raise `port_range`/`max_mappings` together, and widen the firewall port range to match.

## Troubleshooting

Set `log_level = "debug"` and restart. Every dropped packet is then logged with a reason:

| Drop reason | Meaning |
| --- | --- |
| `ForeignSource` | The source isn't in `clients.subnet` (for searches) or `device_sources` (for replies and NOTIFYs). |
| `OwnAddress` | A packet from the proxy itself (loop prevention, expected occasionally). |
| `StDenied` | The search or announcement type isn't in `st_allow`. |
| `WrongKind` | For example a device-network M-SEARCH, which is never relayed by design, or a non-200 reply. |
| `RateLimited` | The client exceeded `rate_per_sec`/`burst`. |
| `NotifyRateLimited` | A device exceeded `notify_rate_per_sec`/`notify_burst`. |
| `ReplyCapReached` | The search hit `max_replies_per_device` or `max_replies_per_search`. |
| `NoMapping` | The reply arrived after the search's mapping expired. |
| `TableFull` | All `max_mappings` were in use. |
| `SendFailed` | The kernel refused a send. Check `CAP_NET_RAW` and the output firewall. |

| Problem | Fix |
| --- | --- |
| `has no IPv4 address in <subnet>` at start | The interface name or subnet is wrong, or DHCP hasn't finished. Check `ip -4 addr`. |
| `raw socket on ... (needs CAP_NET_RAW)` | Run with the provided unit (`AmbientCapabilities=CAP_NET_RAW`) or as root. With Docker: `--cap-add NET_RAW`. |
| `Failed to set up mount namespacing` (systemd) | You uncommented the optional sandboxing lines inside an unprivileged LXC. Comment them out again, or enable nesting. |
| Searches never reach the proxy | Check IGMP snooping on the switch, and whether the client is really on `clients.subnet` (guest Wi-Fi isolation?). Also check the proxy host's input firewall. |
| `replies=0` | See the "Firewalls" section above. Also confirm the device answers a search made on its own network. |

## Docker

```sh
cp config/ssdp-proxy.toml deploy/config.toml && $EDITOR deploy/config.toml
cd deploy && docker compose up -d && docker compose logs -f
```

[deploy/docker-compose.yml](../deploy/docker-compose.yml) uses `network_mode: host`, `cap_drop: [ALL]`, `cap_add: [NET_RAW]` and a read-only root filesystem. Host networking is required: bridge networking would hide the VLAN interfaces from the proxy.

## Rollback

```sh
sudo systemctl disable --now ssdp-proxy
sudo rm /etc/systemd/system/ssdp-proxy.service /usr/local/bin/ssdp-proxy
sudo rm -r /etc/ssdp-proxy
sudo systemctl daemon-reload
```

Then remove the firewall lines you added.
