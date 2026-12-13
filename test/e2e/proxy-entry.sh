#!/bin/sh
# Test-only entrypoint. Docker may attach the two networks in either order
# (and pinning names with interface_name needs Docker >= 28.1), so find each
# interface by its subnet and render the config before starting the proxy.
#   proxy-entry.sh <config-name> [ssdp-proxy args...]
set -eu
name=$1; shift
ifname_for() { ip -o -4 addr show | awk -v p="$1" 'index($4, p) == 1 { print $2; exit }'; }
cif=$(ifname_for 10.71.1.)
dif=$(ifname_for 10.71.5.)
sed -e "s/@CLIENT_IF@/${cif:-missing}/" -e "s/@DEVICE_IF@/${dif:-missing}/" \
  "/etc/ssdp-proxy/$name.toml" > /tmp/config.toml
echo "proxy-entry: clients=$cif devices=$dif config=$name" >&2
exec /usr/local/bin/ssdp-proxy --config /tmp/config.toml "$@"
