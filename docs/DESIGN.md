# Design

## Goal

Let SSDP clients on one IPv4 network (the *clients*) discover SSDP/DIAL devices on another (the *devices*). This must work without IP forwarding and without any firewall rule that lets the device network initiate traffic toward the client network.

## The constraint

SSDP search is "multicast question, unicast answer". A relay that re-sends a client's M-SEARCH on the device network can either:

- **keep the client as the source.** The device's unicast answer then has to cross the router from devices to clients. Stateful firewalls see it as unsolicited and drop it, since the search went to a multicast address and created no conntrack entry. So this needs a device → client firewall hole.
- **use its own address as the source.** The relay then has to work out which client each answer belongs to. Relays that keep only "the most recent searcher" misdeliver as soon as there's concurrency. A single phone uses dozens of source ports a minute, and several apps search at once.

## Approach: one port per search

```
client C:pc  ── M-SEARCH (ST) ──▶  239.255.255.250:1900 on the client network
proxy        ── same payload  ──▶  239.255.255.250:1900 on the device network, from D:p
device       ── 200 OK        ──▶  D:p                              (same subnet)
proxy        ── 200 OK        ──▶  C:pc, source = device ip:port     (same subnet)
```

- `p` comes from a fixed pool (`port_range`, default 41900–41999). All pool sockets are pre-bound at startup, so a search can never fail to bind.
- The mapping table maps `p` to `(client ip:port, ST, created, expires, counters)`. Its lifetime is `min(MX, mx_cap_secs) + expiry_grace_secs`.
- **Dedupe:** a repeated search with the same client ip:port and ST, while its mapping is alive, reuses the mapping and extends its expiry. Clients repeat searches 2–3 times by design.
- **Port reuse is cyclic.** Allocation continues from the last port handed out, so a freed port is reused as late as possible, and late replies to an old search are unlikely to land on a new one.
- Every packet the proxy sends or receives stays within one subnet. The router never sees discovery traffic.

## Reply delivery

- **`spoof` (default):** a raw IPv4 socket (`IPPROTO_RAW`, implying `IP_HDRINCL`) sends a hand-built IPv4/UDP packet. The source is the device's IP:port, the destination is the client's IP:port, and the UDP checksum is computed. The client sees exactly what a flat network would deliver.
  - The packet still goes through the kernel's IP output path, so ARP or neighbour resolution, routing and the output firewall all apply normally. A missing ARP entry can't silently drop a reply.
  - TTL defaults to 2 (`reply_ttl`), so a device-sourced packet can't travel beyond the client network.
  - It worked with strict `rp_filter` clients in testing: the client's route back to the device subnet goes through its default gateway, on the same interface the reply arrived on.
- **`relay_addr`:** a plain UDP socket sends from the proxy's client-side address. This needs no special privilege for replies, but clients see the proxy as the responder. The `LOCATION` URL still points at the device.

## NOTIFY relay

Device `NOTIFY` messages (`ssdp:alive`, `ssdp:byebye`, `ssdp:update`) whose `NT` is in `st_allow` are re-multicast on the client network, with the device's source preserved and TTL `multicast_ttl`. They arrive on the shared port-1900 listener, never on the per-search ports, so an announcement can't be mistaken for a search reply.

## Safety rules

1. M-SEARCH from the device network is **never** relayed to clients.
2. Packets from the proxy's own addresses are ignored (loop prevention). Multicast loopback is off on every socket.
3. Search sources must be inside `clients.subnet`. Reply and NOTIFY sources must be inside `device_sources` (default: `devices.subnet`). Multicast, broadcast, unspecified and port-0 sources are dropped.
4. Only `HTTP/1.x 200` counts as a reply. Only `M-SEARCH`/`NOTIFY` with an allowed `ST`/`NT` are relayed.
5. **Rate limits** (token buckets): searches per client IP (20/s, burst 40), and NOTIFY per device IP (10/s, burst 30).
6. **Flood caps per search:** `max_replies_per_device` (32) and `max_replies_per_search` (256). The per-device cap stops one broken device from crowding out the real ones.
7. Concurrent mappings are capped at `min(max_mappings, port_range size)`. New searches are dropped when the table is full.
8. No IP forwarding is used or needed. The proxy only parses and re-sends SSDP datagrams.
9. Each listener is pinned to its interface with `SO_BINDTODEVICE`, and `IP_MULTICAST_ALL` is turned off. A packet's arrival interface is therefore known without `IP_PKTINFO`, and multicast joined on one side is never received on the other.

## Not done, deliberately

- **NOTIFY de-duplication.** Devices send each announcement 2–3 times by design. The per-device rate limit already bounds floods, and de-duplication risks swallowing a real `byebye`.
- **Rewriting payloads.** Nothing inside the SSDP message is changed. `LOCATION` keeps pointing at the device, and the client connects to it directly through the router (client → device, normally allowed).
- **IPv6 and mDNS.** They're out of scope. Use an mDNS reflector for Bonjour-based discovery.

## Runtime

- Tokio's `current_thread` runtime. One actor owns all mutable state, and receive tasks (two listeners and one per pool socket) feed it through a bounded channel. A sweep runs every 500 ms to expire mappings and prune idle rate-limit buckets.
- Uses musl's default allocator. Allocation volume is tiny: a few small `Vec`s per datagram.
- Startup verifies that each configured interface has an IPv4 address inside its configured subnet and exits with status 1 if not. Supervisors (systemd `Restart=on-failure`) then handle "DHCP not ready yet".

## Device behaviour seen in the field

- Rokus answer `roku:ecp` and DIAL searches from **UDP source port 1900**. Their `LOCATION` is `http://<roku>:8060/...`.
- Some DIAL devices answer from **ephemeral source ports**. Neither the proxy nor its firewall rules may assume source port 1900.
- Some Rokus don't answer a *unicast* M-SEARCH at all, only multicast. That's why the proxy re-multicasts rather than unicasting to known devices.
