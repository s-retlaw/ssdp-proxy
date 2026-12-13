#!/usr/bin/env bash
# Docker build + end-to-end verification of ssdp-proxy.
#   ./run.sh          build, test both reply modes, tear down
#   KEEP=1 ./run.sh   leave the topology running afterwards
set -uo pipefail
cd "$(dirname "$0")"
dc() { docker compose "$@"; }
fail=0
step() { printf '\n===== %s =====\n' "$*"; }
expect() { # expect <wanted-exit> <label> <cmd...>
  local want=$1 label=$2; shift 2
  "$@"; local rc=$?
  if [[ $rc == "$want" ]]; then echo "PASS $label (exit $rc)"; else echo "FAIL $label (exit $rc, wanted $want)"; fail=1; fi
}
wait_running() {
  for _ in $(seq 1 50); do
    dc logs proxy 2>/dev/null | grep -q 'ssdp-proxy running' && return 0
    sleep 0.2
  done
  echo "proxy did not start"; dc logs proxy; return 1
}
cleanup() { [[ -n "${KEEP:-}" ]] || dc --profile proxy --profile test down -v --remove-orphans >/dev/null 2>&1; }
trap cleanup EXIT

step "build (unit tests run inside the image build)"
dc --profile proxy build proxy || exit 1
docker build -q --target export -o ../../dist ../.. >/dev/null && file ../../dist/ssdp-proxy

step "start fake devices"
dc --profile proxy --profile test down -v --remove-orphans >/dev/null 2>&1
dc up -d roku1 roku2 dial renderer flooder || exit 1
sleep 1

step "startup checks"
expect 0 "--check passes with correct subnets" dc run --rm --no-deps proxy --check --config /etc/ssdp-proxy/spoof.toml
expect 1 "--check fails when eth0 is not in the clients subnet" dc run --rm --no-deps proxy --check --config /etc/ssdp-proxy/wrong-subnet.toml

step "baseline: no proxy"
expect 0 "baseline" dc run --rm tester --mode baseline

step "spoof mode (default)"
PROXY_MODE=spoof dc up -d proxy && wait_running || exit 1
c2log=$(mktemp)
dc run --rm client2 --mode concurrent > "$c2log" 2>&1 &
c2=$!
expect 0 "spoof suite" dc run --rm tester --mode spoof
wait $c2; rc=$?
cat "$c2log"; rm -f "$c2log"
[[ $rc == 0 ]] && echo "PASS second client in parallel" || { echo "FAIL second client in parallel"; fail=1; }
sleep 6   # let mappings expire and a stats line print
echo "--- proxy log (spoof) ---"; dc logs --no-log-prefix proxy | tail -12
stats=$(dc logs --no-log-prefix proxy | grep ' stats ' | tail -1)
for r in NotifyRateLimited ReplyCapReached; do
  [[ $stats == *"$r="* ]] && echo "PASS flood guard counted $r" || { echo "FAIL no $r in stats"; fail=1; }
done

step "tools/ssdp-search.py against the running proxy"
expect 0 "ssdp-search.py finds devices" dc run --rm --entrypoint sh tester -c \
  'ip route add default dev eth0 && python3 /ssdp-search.py roku:ecp --src 10.71.1.210 | tee /dev/stderr | grep -q "10.71.5.99:1900"'

step "relay_addr mode (fallback)"
PROXY_MODE=relay_addr dc up -d --force-recreate proxy && wait_running || exit 1
expect 0 "relay_addr suite" dc run --rm tester --mode relay_addr
echo "--- proxy log (relay_addr) ---"; dc logs --no-log-prefix proxy | tail -8

step "graceful stop"
dc stop -t 5 proxy >/dev/null
rc=$(docker inspect -f '{{.State.ExitCode}}' "$(dc ps -aq proxy)")
[[ $rc == 0 ]] && echo "PASS proxy exited 0 on SIGTERM" || { echo "FAIL proxy exit code $rc on SIGTERM"; fail=1; }

step "result"
if [[ $fail == 0 ]]; then echo "E2E: ALL PASSED"; else echo "E2E: FAILURES"; fi
exit $fail
