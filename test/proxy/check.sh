#!/usr/bin/env bash
# Proxy network check: with real containers, show that the egress proxy is the only
# way out of an internal network, and that it enforces its policy and address check.
# Run on the host after `just proxy-image`:  test/proxy/check.sh   (or: just proxy-check)
# One line per check: PASS|FAIL|INFO <check>: <detail>. Exits 1 if any FAIL.
#
# Uses the default rootless podman connection only. Every name starts with
# envctl-proxycheck-; teardown removes them all, however the script ends.
#
# PROXYCHECK_LEAK=1 attaches the client to the normal network too. That is a negative
# control: check 5 (no way out without the proxy) must then FAIL.
set -u

PODMAN=$(command -v podman) || { echo "check.sh: podman not found in PATH" >&2; exit 1; }
IMAGE=${PROXYCHECK_IMAGE:-localhost/envctl-egress-proxy:dev}
CLIENT_IMAGE=${PROXYCHECK_CLIENT_IMAGE:-docker.io/curlimages/curl:latest}
LEAK=${PROXYCHECK_LEAK:-0}
P=envctl-proxycheck
NET_INT=$P-internal
NET_EXT=$P-external
PROXY=$P-proxy
CLIENT=$P-client
MAX_IMAGE_BYTES=$((20 * 1024 * 1024))
# The policy file is bind-mounted, so it must be somewhere the Podman machine can see:
# under the repository (target/ is ignored by git), not the system temp directory.
REPO=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
mkdir -p "$REPO/target"
WORK=$(mktemp -d "$REPO/target/proxycheck.XXXXXX") || exit 1

FAILS=0
pass() { printf 'PASS %s: %s\n' "$1" "$2"; }
fail() { printf 'FAIL %s: %s\n' "$1" "$2"; FAILS=$((FAILS + 1)); }
info() { printf 'INFO %s: %s\n' "$1" "$2"; }
check() { if [ "$2" -eq 0 ]; then pass "$1" "$3"; else fail "$1" "$4"; fi; }
oneline() { tr '\r\n' '  ' | sed 's/ *$//'; }

pm() { timeout 120 "$PODMAN" "$@"; }

teardown() {
  # Quiet and idempotent: also clears leftovers from an earlier run that was killed.
  local c
  for c in $("$PODMAN" ps -a --format '{{.Names}}' 2>/dev/null | grep "^$P-" || true); do
    timeout 60 "$PODMAN" rm -f -t 0 "$c" >/dev/null 2>&1 || true
  done
  local n
  for n in $("$PODMAN" network ls --format '{{.Name}}' 2>/dev/null | grep "^$P-" || true); do
    timeout 60 "$PODMAN" network rm -f "$n" >/dev/null 2>&1 || true
  done
  rm -rf "$WORK"
}
trap teardown EXIT
trap 'echo "interrupted" >&2; exit 130' INT TERM

teardown
mkdir -p "$WORK"

# ---- setup ----
cat >"$WORK/policy.toml" <<'POLICY'
allow = ["example.com", "http://example.com", "host.containers.internal"]
POLICY
chmod 644 "$WORK/policy.toml"

pm network create --internal "$NET_INT" >/dev/null || { echo "check.sh: cannot create $NET_INT" >&2; exit 1; }
pm network create "$NET_EXT" >/dev/null || { echo "check.sh: cannot create $NET_EXT" >&2; exit 1; }

pm run -d --name "$PROXY" --network "$NET_INT" --network "$NET_EXT" \
  --read-only --cap-drop all --security-opt no-new-privileges \
  -v "$WORK/policy.toml:/policy.toml:ro" \
  "$IMAGE" --listen 0.0.0.0:3128 --policy /policy.toml --head-timeout 5 --idle-timeout 30 --dial-timeout 5 \
  >/dev/null || { echo "check.sh: cannot start the proxy from $IMAGE" >&2; exit 1; }

client_nets=(--network "$NET_INT")
if [ "$LEAK" = 1 ]; then
  client_nets+=(--network "$NET_EXT")
  info setup "NEGATIVE CONTROL: the client is also attached to the normal network"
fi
pm run -d --name "$CLIENT" "${client_nets[@]}" --entrypoint sleep "$CLIENT_IMAGE" 3600 \
  >/dev/null || { echo "check.sh: cannot start the client from $CLIENT_IMAGE" >&2; exit 1; }

PROXY_IP=$(pm inspect -f "{{(index .NetworkSettings.Networks \"$NET_INT\").IPAddress}}" "$PROXY")
[ -n "$PROXY_IP" ] || { echo "check.sh: the proxy has no address on $NET_INT" >&2; exit 1; }
PROXY_URL=http://$PROXY_IP:3128
info setup "proxy at $PROXY_URL; client on $(printf '%s ' "${client_nets[@]}" | sed 's/--network //g')"

# Wait until the proxy accepts connections.
up=1
for _ in $(seq 1 30); do
  if timeout 10 "$PODMAN" exec "$CLIENT" curl -s --max-time 3 -o /dev/null -x "$PROXY_URL" http://example.com/ 2>/dev/null; then up=0; break; fi
  # Any answer at all, even a refusal, means it is listening.
  code=$(timeout 10 "$PODMAN" exec "$CLIENT" curl -s --max-time 3 -o /dev/null -w '%{http_code}' -x "$PROXY_URL" http://127.0.0.1/ 2>/dev/null || true)
  [ "$code" = 403 ] && { up=0; break; }
  sleep 1
done
[ "$up" -eq 0 ] || { echo "check.sh: the proxy never answered" >&2; "$PODMAN" logs "$PROXY" >&2; exit 1; }

# in_client CMD...: run in the client with a hard timeout so nothing hangs.
in_client() { timeout 60 "$PODMAN" exec "$CLIENT" "$@"; }

# raw_connect HOST:PORT: send a CONNECT request to the proxy by hand and print the whole
# response (curl cannot show the body of a refused CONNECT). The telnet scheme sends
# stdin as it is and prints what comes back.
raw_connect() {
  printf 'CONNECT %s HTTP/1.1\r\nHost: %s\r\n\r\n' "$1" "$1" |
    timeout 30 "$PODMAN" exec -i "$CLIENT" curl -sS --max-time 15 "telnet://$PROXY_IP:3128" -T - 2>&1
}

# ---- 1-2: what the allow-list permits ----
code=$(in_client curl -sS --max-time 30 -o /dev/null -w '%{http_code}' -x "$PROXY_URL" https://example.com/ 2>&1)
check 1-https-allowed "$([ "$code" = 200 ]; echo $?)" "https://example.com/ through the proxy: $code" "https://example.com/ through the proxy gave '$code', expected 200"

code=$(in_client curl -sS --max-time 30 -o /dev/null -w '%{http_code}' -x "$PROXY_URL" http://example.com/ 2>&1)
check 2-http-allowed "$([ "$code" = 200 ]; echo $?)" "http://example.com/ through the proxy: $code" "http://example.com/ through the proxy gave '$code', expected 200"

# ---- 3: a host that is not on the list ----
out=$(raw_connect github.com:443)
case "$out" in
  *"HTTP/1.1 403"*"not on the allow-list"*) pass 3-not-allowed-refused "CONNECT github.com:443: $(printf '%s' "$out" | tail -n 1)" ;;
  *) fail 3-not-allowed-refused "expected a 403 saying 'not on the allow-list', got: $(printf '%s' "$out" | oneline)" ;;
esac

# ---- 4: an allowed name that resolves to a private address ----
out=$(raw_connect host.containers.internal:443)
case "$out" in
  *"HTTP/1.1 403"*" is in "*"which the proxy never reaches"*) pass 4-private-address-refused "$(printf '%s' "$out" | tail -n 1)" ;;
  *) fail 4-private-address-refused "expected a 403 naming the address range, got: $(printf '%s' "$out" | oneline)" ;;
esac

# ---- 5: no way out without the proxy ----
leaks=""
for url in https://example.com/ https://1.1.1.1/; do
  if in_client curl -sS --max-time 8 -o /dev/null "$url" >/dev/null 2>&1; then leaks="$leaks $url"; fi
done
check 5-no-direct-route "$([ -z "$leaks" ]; echo $?)" "the client cannot reach https://example.com/ or https://1.1.1.1/ without the proxy" "the client reached$leaks without the proxy"

# ---- 6: the normal network is out of reach ----
# The proxy listens on both networks. The client may use its internal address (that is the
# design) but must have no route to its address on the normal network. Any HTTP answer from
# it, even a refusal, is a connection, so curl exiting 0 means a leak.
PROXY_EXT_IP=$(pm inspect -f "{{(index .NetworkSettings.Networks \"$NET_EXT\").IPAddress}}" "$PROXY")
[ -n "$PROXY_EXT_IP" ] || { echo "check.sh: the proxy has no address on $NET_EXT" >&2; exit 1; }
if in_client curl -sS --max-time 4 -o /dev/null "http://$PROXY_EXT_IP:3128/" >/dev/null 2>&1; then
  fail 6-no-route-to-normal-network "the client connected to the proxy on the normal network, $PROXY_EXT_IP:3128"
else
  pass 6-no-route-to-normal-network "the client cannot connect to $PROXY_EXT_IP:3128 (the proxy on the normal network), only to $PROXY_IP:3128"
fi
# Not a check: nothing listens on the host at these ports, so failing to connect proves
# little. Reported only so a surprise shows up.
hostreach=""
for port in 22 80 443 8080; do
  if in_client curl -sS --max-time 4 -o /dev/null "http://host.containers.internal:$port/" >/dev/null 2>&1; then hostreach="$hostreach $port"; fi
done
info host-direct "host.containers.internal ports 22 80 443 8080 from the client: ${hostreach:+reached:$hostreach}${hostreach:-no connection} (nothing is expected to listen there, so this is not a check)"

# ---- 7: the proxy logged each of 1-4 ----
logs=""
for _ in $(seq 1 10); do
  logs=$(pm logs "$PROXY" 2>&1)
  if printf '%s\n' "$logs" | grep '"outcome":"tunnelled"' | grep -q '"target":"example.com:443"' &&
     printf '%s\n' "$logs" | grep '"outcome":"forwarded"' | grep -q '"target":"example.com:80"'; then break; fi
  sleep 1
done
line_with() { # PATTERN... : a connection line matching every pattern
  local l="$logs" p
  l=$(printf '%s\n' "$l" | grep '"event":"connection"')
  for p in "$@"; do l=$(printf '%s\n' "$l" | grep -- "$p"); done
  [ -n "$l" ]
}
missing=""
line_with '"outcome":"tunnelled"' '"target":"example.com:443"' || missing="$missing 1(tunnelled)"
line_with '"outcome":"forwarded"' '"target":"example.com:80"' || missing="$missing 2(forwarded)"
line_with '"outcome":"refused"' '"status":403' '"target":"github.com:443"' || missing="$missing 3(refused)"
line_with '"outcome":"refused"' '"status":403' '"target":"host.containers.internal:443"' || missing="$missing 4(refused)"
check 7-logs "$([ -z "$missing" ]; echo $?)" "a connection line with the right outcome for each of checks 1-4" "no matching connection line for:$missing"
printf '%s\n' "$logs" | grep '"event"' | sed 's/^/INFO log: /'

# ---- 8: no shell in the image ----
if timeout 60 "$PODMAN" run --rm --entrypoint /bin/sh "$IMAGE" -c true >/dev/null 2>&1; then
  fail 8-no-shell "the image has /bin/sh"
else
  pass 8-no-shell "the image has no /bin/sh"
fi

# ---- 9: the image is small ----
size=$(pm image inspect -f '{{.Size}}' "$IMAGE")
info 9-size "$size bytes ($((size / 1024)) KiB)"
check 9-image-size "$([ "$size" -le "$MAX_IMAGE_BYTES" ]; echo $?)" "$((size / 1024)) KiB, at most $((MAX_IMAGE_BYTES / 1024 / 1024)) MiB" "$((size / 1024)) KiB is over $((MAX_IMAGE_BYTES / 1024 / 1024)) MiB"

echo
if [ "$FAILS" -eq 0 ]; then echo "all checks passed"; else echo "$FAILS check(s) FAILED"; fi
[ "$FAILS" -eq 0 ]
