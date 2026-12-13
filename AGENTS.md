# AGENTS.md

Guidance for AI coding agents (and humans) working on this repository. For *using* the proxy, see the "For AI agents and automation" section of [README.md](README.md).

## What this is

`ssdp-proxy` is a Rust binary that lets SSDP/DIAL clients on one VLAN discover devices (Roku, smart TVs) on another, with no device → client firewall rule. It does this by re-sending each search from a dedicated per-search port and delivering replies on-link. The design and its reasoning are in [docs/DESIGN.md](docs/DESIGN.md).

## Commands

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test                       # unit tests, no network or root needed
test/e2e/run.sh                  # Docker end-to-end test (Linux, Docker Compose v2, ~2 min)
docker build --target export -o dist .   # static musl release binary → dist/ssdp-proxy
```

CI (`.github/workflows/ci.yml`) runs all of these. Tagging `v*` builds the x86_64 and aarch64 release binaries (`release.yml`).

## Layout

| File | Responsibility |
| --- | --- |
| `src/main.rs` | CLI (`--config`, `--check`), logging setup, interface address resolution, runtime start |
| `src/config.rs` | TOML config, defaults, validation, `Ipv4Net` |
| `src/ssdp.rs` | SSDP start line and header parsing; `StFilter` allow-list |
| `src/packet.rs` | IPv4/UDP header building and checksums for the raw socket |
| `src/mapping.rs` | Per-search port table: allocation, dedupe, expiry, reply caps |
| `src/ratelimit.rs` | Token bucket keyed by IPv4 address |
| `src/net.rs` | Socket construction (multicast listeners, pool sockets, raw sender) |
| `src/relay.rs` | Pure `classify_*` packet checks, plus the actor/event loop that owns all state |
| `test/e2e/` | Docker topology (`compose.yaml`), fake devices, client test script, runner |
| `tools/ssdp-search.py` | Stdlib-only search client for manual verification (also used by the e2e test) |
| `deploy/` | systemd unit, nftables snippet, docker-compose for host-network deployment |

## Invariants: do not break these

1. **Never relay a device-network M-SEARCH to the client network.** (`classify_notify` accepts only `NOTIFY`.)
2. **Ignore packets from the proxy's own addresses** (`Addrs::is_own`), and keep multicast loopback off.
3. **Only `HTTP/1.x 200` from `device_sources` counts as a reply, and only on a pool port with a live mapping.**
4. **No IP forwarding and no payload rewriting.** The proxy only re-sends SSDP datagrams unchanged.
5. **Exit non-zero if either interface lacks its configured IPv4 address.** Supervisors rely on this.
6. **All mutable state lives in the single actor in `relay.rs`.** Receive tasks only forward datagrams over the channel.
7. **Only `CAP_NET_RAW` is required.** Don't add features that need more privilege.

## Conventions

- Keep filtering and decision logic in pure functions (`classify_*`, `MappingTable`, `RateLimiter`), with time passed in as `Instant`, so it can be unit-tested without sockets.
- Every new config key needs: a field and a default in `config.rs`, validation, an entry in `config/ssdp-proxy.toml` with a comment, a row in the README configuration table, and a unit test.
- Every new drop path needs a `DropReason` variant, so it appears in the `stats` line and debug logs. Document it in `docs/DEPLOY.md#troubleshooting`.
- Behaviour visible on the network needs a check in `test/e2e/e2e.py`, and a fake-device option in `fake_device.py` if one is required.
- No real home-network data (MACs, hostnames, personal IPs) in code, tests or docs. Use the documentation examples `192.168.1.0/24` (clients) and `192.168.5.0/24` (devices), or the e2e networks `10.71.1.0/24` and `10.71.5.0/24`.

## E2E topology (test/e2e)

- Networks `clients` (10.71.1.0/24) and `devices` (10.71.5.0/24) are both `internal: true`, so they can't reach each other. This mimics a firewall that drops device → client traffic.
- The proxy is at `10.71.1.230` and `10.71.5.123`, with only `CAP_NET_RAW`. `proxy-entry.sh` finds the interface names by subnet, since Docker may attach networks in either order.
- Fake devices:
  - `roku1` .99 and `roku2` .166: `roku:ecp` + DIAL, replying from port 1900. `roku1` also emits a disallowed NOTIFY and an M-SEARCH.
  - `dial` .136: DIAL, replying from ephemeral ports.
  - `renderer` .50: MediaRenderer.
  - `flooder` .77: about 200 NOTIFY/s, and 200 copies of each `ssdp:all` reply.
- Clients: `tester` .210 and `client2` .191. Each has a default route and `rp_filter=1`.
- `run.sh` runs the startup checks, a baseline without the proxy, the full suite in `spoof` mode with a parallel second client, the tool smoke test, the full suite in `relay_addr` mode, and a graceful-stop check.
