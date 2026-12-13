#!/usr/bin/env python3
"""Fake SSDP device on the device network.

Answers multicast M-SEARCH for its STs (or ssdp:all) by unicast to the
searcher, and periodically sends NOTIFY ssdp:alive. Optional extras:
--reply-ephemeral: reply from a random source port (some real DIAL devices do this)
--notify-nt: NT to announce instead of the STs (lets a flooder use an allowed NT)
--reply-copies N: send every reply N times (reply flood)
--noisy: also emit a disallowed-NT NOTIFY and a device-network M-SEARCH, which
         the proxy must NOT relay to the client network.
"""
import argparse, random, socket, struct, threading, time

GROUP, PORT = "239.255.255.250", 1900


def log(*a):
    print(time.strftime("%H:%M:%S"), *a, flush=True)


def headers(data):
    out = {}
    for line in data.decode(errors="replace").split("\r\n")[1:]:
        if ":" in line:
            k, v = line.split(":", 1)
            out[k.strip().lower()] = v.strip()
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--ip", required=True)
    ap.add_argument("--name", required=True)
    ap.add_argument("--st", action="append", required=True)
    ap.add_argument("--reply-ephemeral", action="store_true")
    ap.add_argument("--noisy", action="store_true")
    ap.add_argument("--notify-every", type=float, default=2.0)
    ap.add_argument("--notify-nt", action="append")
    ap.add_argument("--reply-copies", type=int, default=1)
    a = ap.parse_args()

    listen = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    listen.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listen.bind((GROUP, PORT))
    listen.setsockopt(socket.IPPROTO_IP, socket.IP_ADD_MEMBERSHIP,
                      socket.inet_aton(GROUP) + socket.inet_aton(a.ip))

    # Source-port-1900 socket for replies and NOTIFY.
    send = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    send.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    send.bind((a.ip, PORT))
    send.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_IF, socket.inet_aton(a.ip))
    send.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_TTL, 2)

    loc = f"http://{a.ip}:8060/{a.name}.xml"

    def notifier():
        while True:
            for st in a.notify_nt or a.st:
                msg = (f"NOTIFY * HTTP/1.1\r\nHOST: {GROUP}:{PORT}\r\nCACHE-CONTROL: max-age=3600\r\n"
                       f"NT: {st}\r\nNTS: ssdp:alive\r\nLOCATION: {loc}\r\nUSN: uuid:{a.name}::{st}\r\n\r\n")
                send.sendto(msg.encode(), (GROUP, PORT))
            if a.noisy:
                bad = (f"NOTIFY * HTTP/1.1\r\nHOST: {GROUP}:{PORT}\r\n"
                       f"NT: urn:schemas-upnp-org:device:MediaRenderer:1\r\nNTS: ssdp:alive\r\n"
                       f"LOCATION: {loc}\r\nUSN: uuid:{a.name}-renderer\r\n\r\n")
                send.sendto(bad.encode(), (GROUP, PORT))
                search = (f"M-SEARCH * HTTP/1.1\r\nHOST: {GROUP}:{PORT}\r\nMAN: \"ssdp:discover\"\r\n"
                          f"MX: 1\r\nST: roku:ecp\r\n\r\n")
                send.sendto(search.encode(), (GROUP, PORT))
            time.sleep(a.notify_every)

    threading.Thread(target=notifier, daemon=True).start()
    log(f"{a.name} up on {a.ip}, ST={a.st}, ephemeral={a.reply_ephemeral}")

    while True:
        data, src = listen.recvfrom(9000)
        if not data.startswith(b"M-SEARCH") or src[0] == a.ip:
            continue
        h = headers(data)
        st = h.get("st", "")
        if st.lower() == "ssdp:all":
            targets = a.st
        elif st.lower() in (s.lower() for s in a.st):
            targets = [st]
        else:
            continue
        try:
            mx = max(0, min(int(h.get("mx", "1")), 5))
        except ValueError:
            mx = 1
        log(f"M-SEARCH st={st} from {src[0]}:{src[1]}")

        def reply(dst=src, targets=targets, mx=mx):
            time.sleep(random.uniform(0, min(mx, 1) * 0.5))
            if a.reply_ephemeral:
                s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
                s.bind((a.ip, 0))
            else:
                s = send
            for t in targets:
                msg = (f"HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=3600\r\nST: {t}\r\n"
                       f"USN: uuid:{a.name}::{t}\r\nEXT:\r\nSERVER: fake/1.0 UPnP/1.0\r\n"
                       f"LOCATION: {loc}\r\n\r\n")
                for _ in range(a.reply_copies):
                    s.sendto(msg.encode(), dst)
            if s is not send:
                s.close()

        threading.Thread(target=reply, daemon=True).start()


if __name__ == "__main__":
    main()
