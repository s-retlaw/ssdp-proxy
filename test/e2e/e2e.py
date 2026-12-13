#!/usr/bin/env python3
"""End-to-end checks run from a client container on the client network.

Modes:
  baseline    proxy not running: a search must get no replies.
  spoof       replies must come from the device's own IP:port.
  relay_addr  replies must come from the proxy's own client-network address.
  concurrent  short loop of searches, used by a second client in parallel.
"""
import argparse, socket, sys, threading, time
from urllib.parse import urlparse

GROUP, PORT = "239.255.255.250", 1900
ROKUS = {"10.71.5.99", "10.71.5.166"}
DIAL_EPHEMERAL = "10.71.5.136"
RENDERER = "10.71.5.50"
FLOODER = "10.71.5.77"
MAX_PER_DEVICE = 32       # proxy default max_replies_per_device
NOTIFY_RATE, NOTIFY_BURST = 10, 30
ROKU_ST = "roku:ecp"
DIAL_ST = "urn:dial-multiscreen-org:service:dial:1"
DENIED_ST = "urn:schemas-upnp-org:device:MediaRenderer:1"

A = None
failures = []


def log(*x):
    print(time.strftime("%H:%M:%S"), *x, flush=True)


def check(cond, what):
    log(("PASS " if cond else "FAIL ") + what)
    if not cond:
        failures.append(what)


def headers(data):
    lines = data.decode(errors="replace").split("\r\n")
    h = {"_start": lines[0]}
    for line in lines[1:]:
        if ":" in line:
            k, v = line.split(":", 1)
            h[k.strip().lower()] = v.strip()
    return h


IP_RECVTTL = getattr(socket, "IP_RECVTTL", 12)
IP_TTL = getattr(socket, "IP_TTL", 2)


def search_sock():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.setsockopt(socket.IPPROTO_IP, IP_RECVTTL, 1)
    s.bind((A.ip, 0))
    s.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_IF, socket.inet_aton(A.ip))
    s.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_TTL, 2)
    return s


def send_search(s, st, mx=1):
    msg = (f"M-SEARCH * HTTP/1.1\r\nHOST: {GROUP}:{PORT}\r\nMAN: \"ssdp:discover\"\r\n"
           f"MX: {mx}\r\nST: {st}\r\n\r\n")
    s.sendto(msg.encode(), (GROUP, PORT))


def collect(s, wait):
    out = []
    end = time.time() + wait
    while (left := end - time.time()) > 0:
        s.settimeout(left)
        try:
            data, anc, _, src = s.recvmsg(9000, 64)
        except socket.timeout:
            break
        h = headers(data)
        for level, typ, val in anc:
            if level == socket.IPPROTO_IP and typ == IP_TTL:
                h["_ttl"] = int.from_bytes(val[:4], "little")
        out.append((src, h))
    return out


def search(st, wait=3.0, mx=1):
    s = search_sock()
    send_search(s, st, mx)
    r = collect(s, wait)
    s.close()
    return r


def device(h):
    return urlparse(h.get("location", "")).hostname


def check_sources(replies, label):
    """Check source addresses according to mode."""
    for src, h in replies:
        dev = device(h)
        if A.mode == "spoof":
            check(src[0] == dev, f"{label}: reply source {src[0]}:{src[1]} is the device itself ({dev})")
        else:
            check(src[0] == A.relay_ip, f"{label}: reply source {src[0]} is the relay address")


# --------------------------------------------------------------------------- tests

def t_roku():
    r = search(ROKU_ST)
    devs = {device(h) for _, h in r}
    check(devs == ROKUS, f"roku:ecp found both Rokus (got {sorted(devs)})")
    check(all(h.get("st") == ROKU_ST for _, h in r), "roku:ecp replies all carry ST roku:ecp")
    check(all(h["_start"].startswith("HTTP/1.1 200") for _, h in r), "replies are HTTP 200")
    check_sources(r, "roku")
    if A.mode == "spoof":
        check(all(src[1] == 1900 for src, _ in r), "Roku replies keep source port 1900")
        ttls = {h.get("_ttl") for _, h in r}
        check(ttls == {2}, f"replies arrive with the short reply_ttl 2 (got {ttls})")


def t_dial():
    r = search(DIAL_ST)
    devs = {device(h) for _, h in r}
    check(devs == ROKUS | {DIAL_EPHEMERAL}, f"DIAL found Rokus + ephemeral-port device (got {sorted(devs)})")
    check_sources(r, "dial")
    if A.mode == "spoof":
        eph = [src for src, h in r if device(h) == DIAL_EPHEMERAL]
        check(bool(eph) and all(p != 1900 for _, p in eph),
              f"ephemeral-port device delivered with its ephemeral source port {eph}")


def t_denied():
    r = search(DENIED_ST)
    check(len(r) == 0, f"non-allowed ST gets no replies (got {len(r)})")


def t_ssdp_all():
    r = search("ssdp:all")
    devs = {device(h) for _, h in r}
    check(ROKUS <= devs, f"ssdp:all includes both Rokus (got {sorted(devs)})")


def t_concurrent(rounds=1, tag="concurrent"):
    ok = True
    for _ in range(rounds):
        socks = [(search_sock(), st) for st in (ROKU_ST, DIAL_ST, ROKU_ST, DIAL_ST)]
        results = [None] * len(socks)

        def run(i, s, st):
            results[i] = collect(s, 3.0)

        threads = []
        for i, (s, st) in enumerate(socks):
            t = threading.Thread(target=run, args=(i, s, st))
            t.start()
            threads.append(t)
        for s, st in socks:
            send_search(s, st)
        for t in threads:
            t.join()
        for (s, st), r in zip(socks, results):
            s.close()
            sts = {h.get("st") for _, h in r}
            devs = {device(h) for _, h in r}
            want = ROKUS if st == ROKU_ST else ROKUS | {DIAL_EPHEMERAL}
            good = sts == {st} and devs == want
            ok &= good
            if not good:
                log(f"  {tag}: socket for {st} got sts={sts} devs={sorted(devs)}")
    check(ok, f"{tag}: {rounds} round(s) of 4 parallel searches each got only their own replies")


def t_repeat():
    s = search_sock()
    for _ in range(3):
        send_search(s, ROKU_ST)
        time.sleep(0.3)
    r = collect(s, 2.5)
    s.close()
    devs = {device(h) for _, h in r}
    check(devs == ROKUS and len(r) >= 4,
          f"repeated searches from one port keep getting replies ({len(r)} replies)")


def t_notify_and_isolation():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind((GROUP, PORT))
    s.setsockopt(socket.IPPROTO_IP, socket.IP_ADD_MEMBERSHIP,
                 socket.inet_aton(GROUP) + socket.inet_aton(A.ip))
    got = collect(s, 6.0)
    s.close()
    from_devices = [(src, h) for src, h in got if src[0].startswith("10.71.5.")]
    roku_notify = [src for src, h in from_devices
                   if h["_start"].startswith("NOTIFY") and h.get("nt") == ROKU_ST and src[0] in ROKUS]
    check(bool(roku_notify) and all(p == 1900 for _, p in roku_notify),
          f"Roku NOTIFY relayed to the client network with source preserved ({len(roku_notify)} seen)")
    check(not [1 for _, h in from_devices if h.get("nt") == DENIED_ST],
          "NOTIFY with non-allowed NT is not relayed")
    check(not [1 for _, h in from_devices if h["_start"].startswith("M-SEARCH")],
          "device-network M-SEARCH is never relayed to the client network")
    check(not [1 for src, _ in got if src[0] == A.relay_ip],
          "nothing on client-network multicast is sourced from the proxy itself")
    # The flooder sends ~200 NOTIFY/s; its bucket has long been drained, so
    # about NOTIFY_RATE/s should get through (~60 in 6 s).
    flood = sum(1 for src, _ in from_devices if src[0] == FLOODER)
    check(NOTIFY_RATE * 6 * 0.6 <= flood <= NOTIFY_RATE * 6 + NOTIFY_BURST,
          f"NOTIFY flood capped per device: {flood} relayed in 6 s from ~1200 sent")


def t_reply_flood():
    r = search("ssdp:all")
    by_dev = {}
    for _, h in r:
        by_dev[device(h)] = by_dev.get(device(h), 0) + 1
    check(by_dev.get(FLOODER, 0) == MAX_PER_DEVICE,
          f"reply flood capped per device: {by_dev.get(FLOODER, 0)} of 200 delivered")
    check(ROKUS <= set(by_dev), f"Rokus still answer next to the flooder {by_dev}")


def t_rate_limit():
    time.sleep(3)  # let this client's bucket refill to the full burst
    socks = [search_sock() for _ in range(60)]
    for s in socks:
        send_search(s, ROKU_ST)
    answered = 0
    deadline = time.time() + 3.0
    pending = set(range(len(socks)))
    while pending and time.time() < deadline:
        for i in list(pending):
            socks[i].settimeout(0.02)
            try:
                socks[i].recvfrom(9000)
                answered += 1
                pending.discard(i)
            except socket.timeout:
                pass
    for s in socks:
        s.close()
    check(38 <= answered <= 46, f"rate limit: {answered}/60 burst searches answered (expect ~40)")


def main():
    global A
    ap = argparse.ArgumentParser()
    ap.add_argument("--ip", required=True)
    ap.add_argument("--relay-ip", default="10.71.1.230")
    ap.add_argument("--mode", choices=["baseline", "spoof", "relay_addr", "concurrent"], required=True)
    A = ap.parse_args()
    log(f"e2e mode={A.mode} client={A.ip}")

    if A.mode == "baseline":
        r = search(ROKU_ST)
        check(len(r) == 0, f"baseline without proxy: no replies cross the VLANs (got {len(r)})")
    elif A.mode == "concurrent":
        A.mode = "spoof"
        t_concurrent(rounds=5, tag="second client")
    else:
        t_roku()
        t_dial()
        t_denied()
        t_ssdp_all()
        t_reply_flood()
        t_concurrent(rounds=3)
        t_repeat()
        t_notify_and_isolation()
        t_rate_limit()

    log(f"{'FAILED: ' + str(len(failures)) if failures else 'ALL PASSED'}")
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
