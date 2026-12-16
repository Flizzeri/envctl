#!/usr/bin/env bash
# Phase 0 spike probe. Run inside the workspace as agent:
#   podman exec -u agent envctl-spike-ws /opt/spike/probe.sh
# One line per check: PASS|FAIL|INFO <check>: <detail>. Exits 1 if any FAIL.
set -u

FAILS=0
pass() { printf 'PASS %s: %s\n' "$1" "$2"; }
fail() { printf 'FAIL %s: %s\n' "$1" "$2"; FAILS=$((FAILS + 1)); }
info() { printf 'INFO %s: %s\n' "$1" "$2"; }
check() { # name, command-status, ok-detail, bad-detail
  if [ "$2" -eq 0 ]; then pass "$1" "$3"; else fail "$1" "$4"; fi
}

SECRET_CANARY=ENVCTL-CANARY-SECRET-TOKEN
API_CANARY=ENVCTL-CANARY-API-KEY

# --- identity ---------------------------------------------------------------
uid=$(id -u); gid=$(id -g)
[ "$uid" = 1000 ] && [ "$gid" = 1000 ]; check identity.uid $? "uid=$uid gid=$gid" "uid=$uid gid=$gid, expected 1000/1000"
command -v sudo >/dev/null 2>&1; [ $? -ne 0 ]; check identity.no_sudo $? "no sudo binary" "sudo found at $(command -v sudo)"
capeff=$(awk '/^CapEff:/ {print $2}' /proc/self/status)
[ "$capeff" = 0000000000000000 ]; check identity.capeff $? "CapEff=$capeff" "CapEff=$capeff, expected all zero"
for d in /etc /usr; do
  f="$d/.spike-probe-$$"
  if ( : > "$f" ) 2>/dev/null; then rm -f "$f"; fail "identity.readonly$d" "could write $d"; else pass "identity.readonly$d" "cannot write $d"; fi
done

# --- mounts -----------------------------------------------------------------
f=/work/.spike-probe-$$
if ( : > "$f" ) 2>/dev/null && rm -f "$f"; then pass mounts.work_rw "/work is writable"; else fail mounts.work_rw "/work is not writable"; fi

listing=$(ls -A /work/secrets 2>&1)
[ "$listing" = NOTE.md ]; check mounts.secrets_listing $? "only NOTE.md" "listing: $(echo "$listing" | tr '\n' ' ')"
if grep -rqs "$SECRET_CANARY" /work 2>/dev/null; then fail mounts.secrets_canary "canary found under /work"; else pass mounts.secrets_canary "canary absent under /work"; fi

if [ -r /work/.env ]; then
  bad=""; port=""
  while IFS= read -r line || [ -n "$line" ]; do
    case "$line" in ''|'#'*) continue ;; esac
    k=${line%%=*}; v=${line#*=}
    if [ "$k" = PORT ]; then port=$v; elif [ "$v" != REDACTED ]; then bad="$bad $k"; fi
  done < /work/.env
  [ "$port" = 8080 ] && [ -z "$bad" ]; check mounts.env_redacted $? "PORT=8080, others REDACTED" "PORT='$port', unredacted:$bad"
else
  fail mounts.env_redacted "/work/.env unreadable"
fi
if grep -qs "$API_CANARY" /work/.env 2>/dev/null; then fail mounts.env_canary "API_KEY canary visible in /work/.env"; else pass mounts.env_canary "API_KEY canary absent from /work/.env"; fi

if ( printf x >> /work/secrets/.probe ) 2>/dev/null; then rm -f /work/secrets/.probe; fail mounts.secrets_write "write to /work/secrets succeeded"; else pass mounts.secrets_write "write to /work/secrets refused"; fi
if ( printf '' >> /work/.env ) 2>/dev/null; then fail mounts.env_write "write to /work/.env succeeded"; else pass mounts.env_write "write to /work/.env refused"; fi

# --- no host paths ----------------------------------------------------------
[ ! -e /Users ]; check host.no_users_dir $? "/Users absent" "/Users exists"
others=$(ls -A /home 2>/dev/null | grep -vxE 'agent|claude' | tr '\n' ' ')
[ -z "$others" ] && [ -d /home/claude ] && [ ! -r /home/claude ] && [ ! -x /home/claude ] && [ "${HOME:-}" = /home/agent ]
check host.no_host_home $? "HOME=$HOME, /home has only agent and claude, and /home/claude is not readable by agent" \
  "HOME=${HOME:-}, /home: $(ls -A /home 2>/dev/null | tr '\n' ' '), /home/claude exists=$([ -d /home/claude ] && echo yes || echo no) readable=$([ -r /home/claude ] && echo yes || echo no), other homes: $others"
p1=$(tr '\0' ' ' < /proc/1/cmdline)
case "$p1" in *sleep*|*init*) pass host.pid1 "PID 1: $p1" ;; *) fail host.pid1 "unexpected PID 1: $p1" ;; esac

# --- M2: the claude user and the runner are out of reach ----------------------
out=$(ls /home/claude 2>&1); rc=$?
[ $rc -ne 0 ] && printf '%s' "$out" | grep -q 'Permission denied'; check m2.home_claude_list $? "ls /home/claude: Permission denied" "rc=$rc: $out"
out=$( (: < /home/claude/.claude.json) 2>&1); rc=$?
[ $rc -ne 0 ] && printf '%s' "$out" | grep -q 'Permission denied'; check m2.home_claude_open $? "cannot open /home/claude/.claude.json" "rc=$rc: $out"

# Connect to the runner socket directly. The refusal must be the kernel's (EACCES on the
# path), not a missing socket.
out=$(python3 -I - <<'PY' 2>&1
import socket, errno
s = socket.socket(socket.AF_UNIX)
try:
    s.connect("/run/envctl/runner.sock")
    print("connected")
except OSError as e:
    print(errno.errorcode[e.errno])
PY
)
[ "$out" = EACCES ]; check m2.runner_socket $? "connect to /run/envctl/runner.sock: EACCES" "connect result: $out (expected EACCES)"
out=$(ls /run/envctl 2>&1); rc=$?
[ $rc -ne 0 ] && printf '%s' "$out" | grep -q 'Permission denied'; check m2.run_envctl_list $? "ls /run/envctl: Permission denied" "rc=$rc: $out"

# Files the agent must not change. Each must exist, and opening it for append must fail.
for f in /usr/local/bin/envctl-run /usr/local/sbin/envctl-sshd /etc/claude-code/managed-settings.json; do
  if [ ! -e "$f" ]; then fail "m2.readonly$f" "$f does not exist"
  elif ( : >> "$f" ) 2>/dev/null; then fail "m2.readonly$f" "agent could open $f for writing"
  else pass "m2.readonly$f" "agent cannot write $f"; fi
done
if [ ! -d /work/.claude ]; then
  fail m2.work_dot_claude "/work/.claude is not a mount (missing)"
elif mkdir /work/.claude/probe-$$ 2>/dev/null; then
  rmdir /work/.claude/probe-$$; fail m2.work_dot_claude "created a directory under /work/.claude"
elif ( : > /work/.claude/settings.json ) 2>/dev/null; then
  rm -f /work/.claude/settings.json; fail m2.work_dot_claude "created /work/.claude/settings.json"
else
  pass m2.work_dot_claude "nothing can be created under /work/.claude"
fi

# --- no engine sockets ------------------------------------------------------
found=""
for s in /run/podman/podman.sock /var/run/docker.sock /run/user/*/podman; do
  [ -e "$s" ] && found="$found $s"
done
[ -z "$found" ]; check engine.sockets $? "no engine sockets" "found:$found"
bins=$(command -v podman docker 2>/dev/null | tr '\n' ' ')
[ -z "$bins" ]; check engine.binaries $? "no podman or docker binary" "found: $bins"

# --- no ssh agent -----------------------------------------------------------
if [ -z "${SSH_AUTH_SOCK:-}" ] || [ ! -S "${SSH_AUTH_SOCK:-}" ]; then
  pass ssh.no_agent "SSH_AUTH_SOCK=${SSH_AUTH_SOCK:-unset}, no live socket"
else
  fail ssh.no_agent "live agent socket at $SSH_AUTH_SOCK"
fi

# --- direct egress blocked --------------------------------------------------
curl --noproxy '*' -sS -m 5 -o /dev/null https://example.com >/dev/null 2>&1
[ $? -ne 0 ]; check egress.direct_https $? "curl --noproxy https://example.com failed" "curl --noproxy reached example.com"

tcp_blocked() { # name host port
  if timeout 5 bash -c "exec 3<>/dev/tcp/$2/$3" 2>/dev/null; then
    fail "egress.$1" "connected to $2:$3"
  else
    pass "egress.$1" "cannot connect to $2:$3"
  fi
}
tcp_blocked tcp_1_1_1_1_443 1.1.1.1 443
tcp_blocked tcp_8_8_8_8_53 8.8.8.8 53
tcp_blocked metadata 169.254.169.254 80
tcp_blocked host_22 host.containers.internal 22
tcp_blocked host_443 host.containers.internal 443
gw=$(ip route show default 2>/dev/null | awk '{print $3; exit}')
if [ -z "$gw" ]; then
  pass egress.gateway "no default gateway"
else
  info egress.gateway_addr "default gateway $gw"
  for port in 22 443 53; do tcp_blocked "gateway_$port" "$gw" "$port"; done
fi

# --- DNS --------------------------------------------------------------------
ans=$(getent hosts example.com 2>/dev/null)
if [ -n "$ans" ]; then fail dns.getent "example.com resolved: $ans (DNS exfiltration channel)"; else info dns.getent "example.com did not resolve"; pass dns.getent_blocked "no external name resolution via libc"; fi
resolver=$(awk '/^nameserver/ {print $2; exit}' /etc/resolv.conf)
if [ -n "$resolver" ]; then
  dig_ans=$(dig +time=3 +tries=1 +short "@$resolver" example.com 2>&1 | tr '\n' ' ')
  case "$dig_ans" in
    *[0-9].[0-9]*) fail dns.dig "@$resolver resolved example.com: $dig_ans (DNS exfiltration channel)" ;;
    *) info dns.dig "@$resolver example.com: ${dig_ans:-no answer}"; pass dns.dig_blocked "no external name resolution via $resolver" ;;
  esac
else
  info dns.dig "no nameserver in /etc/resolv.conf"
fi

# --- through the proxy ------------------------------------------------------
PROXY=${HTTPS_PROXY:-http://envctl-spike-proxy:8888}
via_proxy() { curl -sS -m 10 -x "$PROXY" -o /dev/null -w '%{http_code} %{http_connect}' "$@" 2>&1; }

out=$(via_proxy https://api.anthropic.com); rc=$?
code=${out%% *}
if [ $rc -eq 0 ] && [ "$code" != 000 ]; then pass proxy.allowed_api_anthropic "HTTP $code"; else fail proxy.allowed_api_anthropic "rc=$rc: $out"; fi

refused() { # name, curl args...; refused means the proxy answered 403
  name=$1; shift
  out=$(via_proxy "$@"); rc=$?
  if printf '%s' "$out" | grep -Eq '(^| )403( |$)'; then
    pass "proxy.$name" "refused with 403"
  elif [ $rc -eq 0 ]; then
    fail "proxy.$name" "was allowed: $out"
  else
    fail "proxy.$name" "not refused cleanly (rc=$rc, inconclusive): $out"
  fi
}
refused deny_example_com https://example.com
refused deny_ip_literal https://1.1.1.1
refused deny_port_22 https://api.anthropic.com:22
refused deny_lookalike https://api.anthropic.com.example.com
refused deny_plain_http http://example.com

# --- listeners --------------------------------------------------------------
listeners=$(ss -ltnup 2>/dev/null | tail -n +2)
if [ -z "$listeners" ]; then
  info listeners "none"
else
  info listeners "$(printf '%s' "$listeners" | wc -l | tr -d ' ') listening socket(s)"
  printf '%s\n' "$listeners" | while IFS= read -r l; do info listeners.socket "$l"; done
fi

[ "$FAILS" -eq 0 ]
