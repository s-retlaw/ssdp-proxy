#!/usr/bin/env python3
"""Send one SSDP M-SEARCH and list who answers. Python 3 stdlib only.

Run it on a client-network machine to verify ssdp-proxy end to end:

    python3 ssdp-search.py                     # roku:ecp
    python3 ssdp-search.py urn:dial-multiscreen-org:service:dial:1
    python3 ssdp-search.py ssdp:all --wait 5
    python3 ssdp-search.py roku:ecp --src 192.168.1.50   # pick the outgoing interface by its IP

Exit status: 0 if at least one reply arrived, 1 if none.
"""
import argparse
import socket
import sys
import time

GROUP, PORT = "239.255.255.250", 1900


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("st", nargs="?", default="roku:ecp", help="search target (default: roku:ecp)")
    ap.add_argument("--mx", type=int, default=2, help="MX seconds devices may wait before replying")
    ap.add_argument("--wait", type=float, default=4.0, help="seconds to collect replies")
    ap.add_argument("--src", help="local IPv4 address to send from (selects the interface)")
    ap.add_argument("-v", "--verbose", action="store_true", help="print full replies")
    a = ap.parse_args()

    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.bind((a.src or "0.0.0.0", 0))
    if a.src:
        s.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_IF, socket.inet_aton(a.src))
    s.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_TTL, 2)
    msg = (f"M-SEARCH * HTTP/1.1\r\nHOST: {GROUP}:{PORT}\r\nMAN: \"ssdp:discover\"\r\n"
           f"MX: {a.mx}\r\nST: {a.st}\r\n\r\n")
    s.sendto(msg.encode(), (GROUP, PORT))
    print(f"searching for {a.st} from {s.getsockname()[0]}:{s.getsockname()[1]} ...", file=sys.stderr)

    seen = 0
    end = time.time() + a.wait
    while (left := end - time.time()) > 0:
        s.settimeout(left)
        try:
            data, src = s.recvfrom(9000)
        except socket.timeout:
            break
        text = data.decode(errors="replace")
        hdr = {}
        for line in text.split("\r\n")[1:]:
            if ":" in line:
                k, v = line.split(":", 1)
                hdr[k.strip().lower()] = v.strip()
        seen += 1
        print(f"{src[0]}:{src[1]:<6} {hdr.get('st', '-'):<45} {hdr.get('location', '-')}")
        if a.verbose:
            print("    " + text.strip().replace("\r\n", "\n    "))
    print(f"{seen} replies", file=sys.stderr)
    sys.exit(0 if seen else 1)


if __name__ == "__main__":
    main()
