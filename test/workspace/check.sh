#!/usr/bin/env bash
# Workspace image check: with a real container, show that the image holds what
# docs/workspace.md says (users, files, modes) and that the runner, its client, the MCP
# gate and the own-file hook work in it as specified.
# Run on the host after `just workspace-image`:  test/workspace/check.sh   (or: just workspace-check)
# One line per check: PASS|FAIL|INFO <check>: <detail>. Exits 1 if any FAIL.
#
# Builds nothing: it needs the image. Uses the default rootless podman connection only.
# Every name starts with envctl-wscheck-; teardown removes them all, however the script
# ends. There is no proxy: that is not what this checks.
set -u

PODMAN=$(command -v podman) || { echo "check.sh: podman not found in PATH" >&2; exit 1; }
IMAGE=${WSCHECK_IMAGE:-localhost/envctl-workspace:dev}
P=envctl-wscheck
NET=$P-int
WS=$P-ws
IMG_PROBE=$P-img
VOL=$P-vol
SECRET_HOST=$P-hostkey
SECRET_AUTH=$P-authkey
GATE=/usr/local/libexec/envctl-mcp-gate
OWN_FILE=/usr/local/libexec/envctl-own-file
RUN=/usr/local/bin/envctl-run
# The bind-mounted files must be somewhere the Podman machine can see: under the
# repository (target/ is ignored by git), not the system temp directory.
REPO=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
mkdir -p "$REPO/target"
WORK=$(mktemp -d "$REPO/target/wscheck.XXXXXX") || exit 1

FAILS=0
pass() { printf 'PASS %s: %s\n' "$1" "$2"; }
fail() { printf 'FAIL %s: %s\n' "$1" "$2"; FAILS=$((FAILS + 1)); }
info() { printf 'INFO %s: %s\n' "$1" "$2"; }
check() { if [ "$2" -eq 0 ]; then pass "$1" "$3"; else fail "$1" "$4"; fi; }
oneline() { tr '\r\n' '  ' | sed 's/ *$//'; }

pm() { timeout 120 "$PODMAN" "$@"; }
as_root() { pm exec -u root "$WS" "$@"; }
as_claude() { pm exec -u claude "$WS" "$@"; }
as_agent() { pm exec -u agent "$WS" "$@"; }

teardown() {
  # Quiet and idempotent: also clears leftovers from an earlier run that was killed.
  local x
  for x in $("$PODMAN" ps -a --format '{{.Names}}' 2>/dev/null | grep "^$P-" || true); do
    timeout 60 "$PODMAN" rm -f -t 0 "$x" >/dev/null 2>&1 || true
  done
  for x in $("$PODMAN" network ls --format '{{.Name}}' 2>/dev/null | grep "^$P-" || true); do
    timeout 60 "$PODMAN" network rm -f "$x" >/dev/null 2>&1 || true
  done
  for x in $("$PODMAN" volume ls --format '{{.Name}}' 2>/dev/null | grep "^$P-" || true); do
    timeout 60 "$PODMAN" volume rm -f "$x" >/dev/null 2>&1 || true
  done
  for x in $("$PODMAN" secret ls --format '{{.Name}}' 2>/dev/null | grep "^$P-" || true); do
    timeout 60 "$PODMAN" secret rm "$x" >/dev/null 2>&1 || true
  done
  rm -rf "$WORK"
}
trap teardown EXIT
trap 'echo "interrupted" >&2; exit 130' INT TERM

teardown
mkdir -p "$WORK"

# ---- the image must exist: this check builds nothing ----
if ! "$PODMAN" image exists "$IMAGE" >/dev/null 2>&1; then
  fail 0-image "the image $IMAGE does not exist; build it first with 'just workspace-image'"
  echo
  echo "$FAILS check(s) FAILED"
  exit 1
fi

# ---- setup ----
command -v ssh-keygen >/dev/null || { echo "check.sh: ssh-keygen not found in PATH" >&2; exit 1; }
ssh-keygen -q -t ed25519 -N '' -C envctl-wscheck-host -f "$WORK/host" || exit 1
ssh-keygen -q -t ed25519 -N '' -C envctl-wscheck-client -f "$WORK/client" || exit 1

# The environment-dependent files, as docs/workspace.md says. Throwaway values.
cat >"$WORK/00-envctl.conf" <<'SSHD'
PubkeyAuthentication yes
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin no
AllowUsers claude
AuthorizedKeysFile /etc/ssh/authorized_keys/%u
StrictModes yes
UsePAM no
AllowAgentForwarding no
AllowTcpForwarding no
AllowStreamLocalForwarding no
X11Forwarding no
PermitTunnel no
GatewayPorts no
PermitUserEnvironment no
HostKey /etc/ssh/envctl-host-keys/ssh_host_ed25519_key
KexAlgorithms curve25519-sha256
SSHD
printf '{"schema": 1, "writable": ["/work"]}\n' >"$WORK/workspace.json"
chmod 644 "$WORK/00-envctl.conf" "$WORK/workspace.json"

pm network create --internal "$NET" >/dev/null || { echo "check.sh: cannot create $NET" >&2; exit 1; }
pm volume create "$VOL" >/dev/null || { echo "check.sh: cannot create $VOL" >&2; exit 1; }
pm secret create "$SECRET_HOST" "$WORK/host" >/dev/null || { echo "check.sh: cannot create $SECRET_HOST" >&2; exit 1; }
pm secret create "$SECRET_AUTH" "$WORK/client.pub" >/dev/null || { echo "check.sh: cannot create $SECRET_AUTH" >&2; exit 1; }

# As docs/engine.md runs it, without the proxy variables, the project mounts and the
# claude home volume.
pm run -d --name "$WS" --hostname envctl-wscheck --init \
  --network "$NET" \
  --userns keep-id:uid=1000,gid=1000 \
  --cap-drop all --cap-add SETUID --cap-add SETGID --cap-add SYS_CHROOT --cap-add CHOWN \
  --security-opt no-new-privileges --security-opt proc-opts=hidepid=2 \
  --mount "type=bind,src=$WORK/00-envctl.conf,dst=/etc/ssh/sshd_config.d/00-envctl.conf,ro" \
  --mount "type=bind,src=$WORK/workspace.json,dst=/etc/envctl/workspace.json,ro" \
  --mount "type=volume,src=$VOL,dst=/work" \
  --secret "$SECRET_HOST,target=/etc/ssh/envctl-host-keys/ssh_host_ed25519_key,uid=0,gid=0,mode=0400" \
  --secret "$SECRET_AUTH,target=/etc/ssh/authorized_keys/claude,uid=0,gid=0,mode=0444" \
  --label envctl.managed=1 \
  "$IMAGE" sleep infinity >/dev/null || { echo "check.sh: cannot start the workspace from $IMAGE" >&2; exit 1; }

# The runner, as docs/engine.md starts it; then wait for its socket.
as_root test -x /usr/local/sbin/envctl-runner || { echo "check.sh: the image has no /usr/local/sbin/envctl-runner" >&2; exit 1; }
pm exec -d -u root "$WS" /usr/local/sbin/envctl-runner >/dev/null || { echo "check.sh: cannot start the runner" >&2; exit 1; }
up=1
for _ in $(seq 1 20); do
  if as_root /usr/local/sbin/envctl-runner --probe >/dev/null 2>&1; then up=0; break; fi
  sleep 0.5
done
[ "$up" -eq 0 ] || { echo "check.sh: the runner's socket did not appear within 10 s" >&2; exit 1; }

# Prepare the volume as docs/workspace.md says: root hands it to agent, agent sets 2775.
as_root chown agent:agent /work || { echo "check.sh: cannot chown /work" >&2; exit 1; }
as_agent chmod 2775 /work || { echo "check.sh: cannot chmod /work" >&2; exit 1; }

# ---- 1: users, groups, homes ----
bad=""
expect() { # WHAT ACTUAL EXPECTED
  [ "$2" = "$3" ] || bad="$bad; $1 is '$2', expected '$3'"
}
expect "agent ids" "$(as_root id agent 2>&1 | oneline)" "uid=1000(agent) gid=1000(agent) groups=1000(agent)"
expect "claude ids" "$(as_root id claude 2>&1 | oneline)" "uid=1001(claude) gid=1000(agent) groups=1000(agent),1002(envctl-run)"
expect "envctl-hook ids" "$(as_root id envctl-hook 2>&1 | oneline)" "uid=1003(envctl-hook) gid=1003(envctl-hook) groups=1003(envctl-hook)"
expect "group envctl-run" "$(as_root getent group envctl-run 2>&1 | oneline)" "envctl-run:x:1002:claude"
expect "agent home" "$(as_root getent passwd agent | cut -d: -f6)" "/home/agent"
expect "claude home" "$(as_root getent passwd claude | cut -d: -f6)" "/home/claude"
expect "/home/agent" "$(as_root stat -c '%U:%G %a' /home/agent 2>&1)" "agent:agent 700"
expect "/home/claude" "$(as_root stat -c '%U:%G %a' /home/claude 2>&1)" "claude:agent 700"
expect "envctl-hook home dir" "$(as_root sh -c 'h=$(getent passwd envctl-hook | cut -d: -f6); if [ -e "$h" ]; then echo "$h exists"; else echo none; fi')" "none"
expect "password fields" "$(as_root sh -c 'for u in agent claude envctl-hook; do getent shadow $u | cut -d: -f2; done' | oneline)" "* * *"
expect "user ubuntu" "$(as_root sh -c 'getent passwd ubuntu || echo none')" "none"
expect "sudo" "$(as_root sh -c 'command -v sudo || echo none')" "none"
expect "claude's .bashrc line 1" "$(as_claude head -n 1 /home/claude/.bashrc)" ". /etc/profile.d/envctl-umask.sh"
expect "claude's .bashrc owner" "$(as_claude stat -c '%U:%G' /home/claude/.bashrc)" "claude:agent"
check 1-users "$([ -z "$bad" ]; echo $?)" "agent 1000, claude 1001 (groups agent, envctl-run), envctl-hook 1003, group envctl-run 1002, homes and modes, passwords '*', no ubuntu user, no sudo" "${bad#; }"

# ---- 2: files, folders, no baked-in host keys ----
bad=""
for spec in \
  "/usr/local/sbin/envctl-runner|root:root 755|regular file" \
  "/usr/local/bin/envctl-run|root:root 755|regular file" \
  "/usr/local/libexec/envctl-mcp-gate|root:root 755|regular file" \
  "/usr/local/libexec/envctl-own-file|root:root 755|regular file" \
  "/usr/local/sbin/envctl-sshd|root:root 755|regular file" \
  "/etc/claude-code/managed-settings.json|root:root 644|regular file" \
  "/etc/claude-code/managed-mcp.json|root:root 644|regular file" \
  "/etc/profile.d/envctl-umask.sh|root:root 644|regular file" \
  "/etc/ssh/authorized_keys|root:root 755|directory" \
  "/etc/ssh/envctl-host-keys|root:root 755|directory" \
  "/etc/envctl|root:root 755|directory" \
  "/etc/claude-code|root:root 755|directory" \
  "/run/sshd|root:root 755|directory"; do
  path=${spec%%|*}; rest=${spec#*|}; want=${rest%%|*}; kind=${rest#*|}
  got=$(as_root stat -c '%U:%G %a|%F' "$path" 2>&1)
  [ "$got" = "$want|$kind" ] || bad="$bad; $path is '$got', expected '$want|$kind'"
done
expect_content() { # PATH EXPECTED
  got=$(as_root cat "$1" 2>&1)
  [ "$got" = "$2" ] || bad="$bad; $1 holds '$(printf '%s' "$got" | oneline)'"
}
got=$(as_root grep -v '^#' /etc/profile.d/envctl-umask.sh 2>&1 | oneline)
[ "$got" = "umask 002" ] || bad="$bad; /etc/profile.d/envctl-umask.sh sets '$got'"
expect_content /etc/claude-code/managed-mcp.json '{"mcpServers": {}}'
got=$(as_root head -n 2 /usr/local/sbin/envctl-sshd | oneline)
[ "$got" = '#!/bin/sh exec /usr/sbin/sshd -i "$@"' ] || bad="$bad; envctl-sshd starts '$got'"
# Every file is a binary or a script nobody else may write: no other writable bits.
loose=$(as_root find /usr/local/sbin /usr/local/bin /usr/local/libexec /etc/claude-code /etc/profile.d/envctl-umask.sh /etc/ssh/authorized_keys /etc/ssh/envctl-host-keys /etc/envctl -perm /022 -not -type l 2>&1 | oneline)
[ -z "$loose" ] || bad="$bad; group- or world-writable: $loose"
# No host key in the image itself: a throwaway container with no secrets.
pm run --rm --name "$IMG_PROBE" --entrypoint /bin/sh "$IMAGE" -c \
  'ls /etc/ssh/ssh_host_* /etc/ssh/envctl-host-keys/* /etc/ssh/authorized_keys/* 2>/dev/null; true' >"$WORK/baked" 2>&1
[ ! -s "$WORK/baked" ] || bad="$bad; the image holds key files: $(oneline <"$WORK/baked")"
check 2-files "$([ -z "$bad" ]; echo $?)" "every spec file and folder has its owner and mode, and no SSH key is baked in" "${bad#; }"

# ---- 3: the runner's folder and socket ----
got=$(as_root stat -c '%U:%G %a' /run/envctl /run/envctl/runner.sock 2>&1 | oneline)
[ "$got" = "root:envctl-run 750 root:envctl-run 660" ]; check 3-socket-modes $? "/run/envctl is root:envctl-run 750, runner.sock is root:envctl-run 660" "got '$got'"

# ---- 4: a command runs as agent, in the folder, with no extra groups ----
out=$(pm exec -u claude -w /tmp "$WS" "$RUN" 'id -u; id -G; pwd' 2>&1 | oneline)
[ "$out" = "1000 1000 /tmp" ]; check 4-runs-as-agent $? "uid 1000, groups exactly 1000, in /tmp" "expected '1000 1000 /tmp', got '$out'"

# ---- 5: no CLAUDE_CODE_* variable reaches the command ----
out=$(pm exec -u claude -e CLAUDE_CODE_OAUTH_TOKEN=secret -e CLAUDE_CODE_SHELL_PREFIX=x -e CLAUDECODE=1 -e SOME_OTHER=1 "$WS" "$RUN" 'env' 2>&1)
leak=$(printf '%s\n' "$out" | grep -E '^(CLAUDE_CODE_|SOME_OTHER)' | oneline)
if ! printf '%s\n' "$out" | grep -qx 'CLAUDECODE=1'; then
  fail 5-no-claude-code-env "control failed: CLAUDECODE=1, which is allowed, did not arrive, so the environment is not what was sent: $(printf '%s' "$out" | oneline)"
else
  check 5-no-claude-code-env "$([ -z "$leak" ]; echo $?)" "CLAUDE_CODE_* and other variables set for claude did not reach the command (CLAUDECODE, which is allowed, did)" "the command saw: $leak"
fi

# ---- 6: agent cannot open the socket ----
out=$(as_agent "$RUN" 'id -u' 2>&1); rc=$?
case "$out" in
  *"envctl-run: refused: cannot reach the runner"*) [ "$rc" -eq 126 ]; check 6-agent-refused $? "agent is refused (exit $rc): $out" "exit $rc, not 126: $out" ;;
  *) fail 6-agent-refused "expected the refusal line, got exit $rc: $(printf '%s' "$out" | oneline)" ;;
esac

# ---- 7: agent cannot see claude's processes ----
pm exec -d -u claude "$WS" sleep 31415 >/dev/null
sleep 1
seen_claude=$(as_claude ps -eo uid,args 2>&1 | grep -c 'sleep 31415')
seen_agent=$(as_agent ps -eo uid,args 2>&1 | grep -c 'sleep 31415')
if [ "$seen_claude" -lt 1 ]; then
  fail 7-hidepid "control failed: claude cannot see its own sleep"
else
  [ "$seen_agent" -eq 0 ]; check 7-hidepid $? "claude sees its process, agent does not (hidepid=2)" "agent sees claude's sleep in ps"
fi

# ---- 8: the gate through the runner, as envctl-hook ----
blocked_out=$(printf '{"tool_name":"mcp__x__y"}' | pm exec -i -u claude "$WS" "$RUN" "$GATE" 2>&1); blocked_rc=$?
allowed_out=$(printf '{"tool_name":"mcp__ccd_turn__wrap_up"}' | pm exec -i -u claude "$WS" "$RUN" "$GATE" 2>&1); allowed_rc=$?
# Catch the gate's uid while it waits for input (it reads for up to 5 s). This is a second
# proof, besides the runner's as=envctl-hook log lines. Root has no CAP_SYS_PTRACE so hidepid
# hides the process from it; the gate's own uid, 1003, can see it. Only a process of uid 1003
# is visible to uid 1003, so seeing the gate there with uid 1003 is the proof.
( sleep 3 | pm exec -i -u claude "$WS" "$RUN" "$GATE" >/dev/null 2>&1 ) &
holder=$!
hook_uid=""
for _ in $(seq 1 6); do
  sleep 0.5
  hook_uid=$(pm exec -u envctl-hook "$WS" ps -eo uid=,args= 2>/dev/null | awk -v g="$GATE" '$2 == g {print $1}' | oneline)
  [ -n "$hook_uid" ] && break
done
wait "$holder" 2>/dev/null
log=$(as_root cat /run/envctl/runner.log 2>&1)
log_gate=$(printf '%s\n' "$log" | grep -F "argv=[\"$GATE\"]" | grep -c 'peer uid 1001 as=envctl-hook ')
log_gate_other=$(printf '%s\n' "$log" | grep -F "argv=[\"$GATE\"]" | grep -vc 'peer uid 1001 as=envctl-hook ')
if [ "$blocked_rc" -eq 2 ] && [ "$allowed_rc" -eq 0 ] && [ "$hook_uid" = 1003 ] && [ "$log_gate" -ge 2 ] && [ "$log_gate_other" -eq 0 ]; then
  pass 8-gate "mcp__x__y exits 2 ('$blocked_out'), mcp__ccd_turn__wrap_up exits 0; the runner logged $log_gate gate requests from peer uid 1001 as=envctl-hook, and the gate process itself ran as uid $hook_uid"
else
  fail 8-gate "blocked exit $blocked_rc (want 2: '$blocked_out'), allowed exit $allowed_rc (want 0: '$allowed_out'), gate uid '$hook_uid' (want 1003), gate lines logged as=envctl-hook: $log_gate (want 2 or more), gate lines logged otherwise: $log_gate_other (want 0)"
fi
info 8-gate-log "$(printf '%s\n' "$log" | grep -F "$GATE" | head -n 3 | oneline)"

# ---- 9: own-file through the runner ----
as_claude sh -c 'umask 002; echo hello >/work/handback.txt' || true
before=$(as_root stat -c '%U:%G %a' /work/handback.txt 2>&1)
hook_in='{"tool_name":"Write","tool_input":{"file_path":"/work/handback.txt"}}'
out=$(printf '%s' "$hook_in" | pm exec -i -u claude -w /work "$WS" "$RUN" "$OWN_FILE" 2>&1); rc=$?
after=$(as_root stat -c '%U:%G %a' /work/handback.txt 2>&1)
content=$(as_root cat /work/handback.txt 2>&1)
if [ "$before" != "claude:agent 664" ]; then
  fail 9-own-file "control failed: before the hook the file is '$before', expected 'claude:agent 664'"
else
  [ "$rc" -eq 0 ] && [ -z "$out" ] && [ "$after" = "agent:agent 664" ] && [ "$content" = hello ]
  check 9-own-file $? "claude's file in /work went from $before to $after, content kept, hook exit 0 and silent" "after the hook: owner/mode '$after' (want agent:agent 664), content '$content', exit $rc, output '$out'"
fi

# ---- 10: sshd's configuration is valid ----
out=$(as_root /usr/local/sbin/envctl-sshd -t 2>&1); rc=$?
shown=$(as_root /usr/sbin/sshd -T 2>&1 | grep -E '^(allowusers|permitrootlogin|passwordauthentication|hostkey|kexalgorithms) ' | oneline)
if [ "$rc" -eq 0 ] && printf '%s' "$shown" | grep -q 'allowusers claude' && printf '%s' "$shown" | grep -q 'passwordauthentication no'; then
  pass 10-sshd-config "envctl-sshd -t passes with the drop-in, which sshd reads: $shown"
else
  fail 10-sshd-config "envctl-sshd -t exit $rc: $(printf '%s' "$out" | oneline); effective: $shown"
fi

# ---- 11: with the runner stopped, the client refuses ----
as_root pkill -x envctl-runner >/dev/null 2>&1
for _ in $(seq 1 10); do as_root pgrep -x envctl-runner >/dev/null 2>&1 || break; sleep 0.3; done
out=$(as_claude "$RUN" 'id -u' 2>&1); rc=$?
case "$out" in
  "envctl-run: refused: cannot reach the runner ("*")") [ "$rc" -eq 126 ]; check 11-runner-stopped $? "exit 126, '$out'" "exit $rc, not 126: $out" ;;
  *) fail 11-runner-stopped "expected the refusal line and exit 126, got exit $rc: $(printf '%s' "$out" | oneline)" ;;
esac

# ---- 12: the probe tells a live runner from a socket file left behind ----
# After check 11 no runner runs. Start one again, as the engine does.
bad=""
pm exec -d -u root "$WS" /usr/local/sbin/envctl-runner >/dev/null 2>&1
up=1
for _ in $(seq 1 20); do
  if as_root /usr/local/sbin/envctl-runner --probe >/dev/null 2>&1; then up=0; break; fi
  sleep 0.5
done
if [ "$up" -ne 0 ]; then
  bad="$bad; the runner did not answer the probe within 10 s of starting it"
else
  # A runner is listening: the probe says 0.
  as_root /usr/local/sbin/envctl-runner --probe >/dev/null 2>&1; rc=$?
  [ "$rc" -eq 0 ] || bad="$bad; --probe with a runner listening exited $rc, expected 0"
  # A second runner is refused, and the first keeps serving.
  out=$(as_root /usr/local/sbin/envctl-runner 2>&1); rc=$?
  case "$out" in *"a runner is already listening"*) ;; *) bad="$bad; the second runner said '$(printf '%s' "$out" | oneline)', expected 'a runner is already listening'" ;; esac
  [ "$rc" -ne 0 ] || bad="$bad; the second runner exited 0, expected a refusal"
  out=$(as_claude "$RUN" 'id -u' 2>&1); rc=$?
  { [ "$rc" -eq 0 ] && [ "$out" = 1000 ]; } || bad="$bad; after the second runner, envctl-run exited $rc with '$(printf '%s' "$out" | oneline)', expected 0 and 1000"
fi
# A stopped and started container keeps the socket file but not the runner.
pm stop -t 0 "$WS" >/dev/null 2>&1
pm start "$WS" >/dev/null 2>&1 || bad="$bad; cannot start the workspace again"
if as_root test -S /run/envctl/runner.sock >/dev/null 2>&1; then
  as_root /usr/local/sbin/envctl-runner --probe >/dev/null 2>&1; rc=$?
  [ "$rc" -eq 1 ] || bad="$bad; --probe over a stale socket file exited $rc, expected 1"
else
  bad="$bad; control failed: the socket file did not survive the restart"
fi
check 12-runner-probe "$([ -z "$bad" ]; echo $?)" "--probe: 0 with a runner, a second runner refused and the first still serving, 1 over a stale socket file after a restart" "${bad#; }"

# ---- the image's size, for the record ----
size=$(pm image inspect -f '{{.Size}}' "$IMAGE")
info image-size "$size bytes ($((size / 1024 / 1024)) MiB)"

echo
if [ "$FAILS" -eq 0 ]; then echo "all checks passed"; else echo "$FAILS check(s) FAILED"; fi
[ "$FAILS" -eq 0 ]
