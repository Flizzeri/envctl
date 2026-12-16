#!/usr/bin/env bash
# Phase 0 spike, T6 checks: the PostToolUse hook that hands files back to agent (it runs as
# agent and copies the file over itself).
# Run on the host after spike/up.sh:  spike/check-t6.sh
# One line per check: PASS|FAIL|INFO <check>: <detail>. Exits 1 if any FAIL.
# Runs the hook the way the CLI does: envctl-run /usr/local/libexec/envctl-own-file over SSH
# as claude, from a working directory in the workspace, the hook's JSON on stdin.
set -u

SPIKE_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
STATE="$SPIKE_DIR/.state"
PODMAN=$(command -v podman) || { echo "check-t6.sh: podman not found in PATH" >&2; exit 1; }
WS=envctl-spike-ws
KEX="mlkem768x25519-sha256,sntrup761x25519-sha512"
STUB=/usr/local/libexec/envctl-own-file
RUNLOG=/run/envctl/runner.log
OWNLOG=/tmp/envctl-own.log
T6=/repo/.t6
S="$T6/run.$$"
OUTSIDE=/tmp/t6-outside.$$
WORKFILE=/work/t6-work.$$
CLAUDE_PROBE=/home/claude/.claude/t6-probe.$$

FAILS=0
pass() { printf 'PASS %s: %s\n' "$1" "$2"; }
fail() { printf 'FAIL %s: %s\n' "$1" "$2"; FAILS=$((FAILS + 1)); }
info() { printf 'INFO %s: %s\n' "$1" "$2"; }
check() { if [ "$2" -eq 0 ]; then pass "$1" "$3"; else fail "$1" "$4"; fi; }
oneline() { tr '\n' ' ' | sed 's/ *$//'; }

as_root()   { timeout 30 "$PODMAN" exec -u root "$WS" "$@"; }
as_agent()  { timeout 30 "$PODMAN" exec -u agent "$WS" "$@"; }
as_claude() { timeout 30 "$PODMAN" exec -u claude "$WS" "$@"; }

# ssh_as USER REMOTE-COMMAND: an SSH login as USER, the way the desktop app does it.
# Stdin of this function reaches the remote command.
ssh_as() {
  local user=$1; shift
  timeout 60 ssh -F /dev/null -T \
    -o "ProxyCommand=$PODMAN exec -i -u root $WS /usr/local/sbin/envctl-sshd" \
    -o BatchMode=yes -o IdentitiesOnly=yes -o IdentityAgent=none -o ForwardAgent=no \
    -i "$STATE/id_ed25519" \
    -o "UserKnownHostsFile=$STATE/known_hosts" -o StrictHostKeyChecking=yes \
    -o HostKeyAlias=envctl-spike -o "KexAlgorithms=$KEX" \
    "$user@envctl-spike" "$@"
}

# The hook, as the CLI runs it. Sets hook_out (stdout only) and hook_rc. HOOK_CWD is the
# working directory (default /repo).
HOOK_CWD=/repo
hook() {
  hook_out=$(printf '%s' "$1" | ssh_as claude "cd $HOOK_CWD && umask 002 && /usr/local/bin/envctl-run $STUB" 2>/dev/null); hook_rc=$?
}
log_lines() { as_root wc -l "$1" 2>/dev/null | awk '{print $1}'; }
log_since() { as_root tail -n +$(($2 + 1)) "$1" 2>/dev/null; }
owner() { as_root stat -c '%U:%G' "$1" 2>&1; }
# snap PATH: owner, inode, mode, mtime and size, and the content checksum of a regular file.
snap() { as_root sh -c "stat -c '%U:%G %i %a %y %s' '$1'; if [ -f '$1' ] && [ ! -L '$1' ]; then cksum < '$1'; fi" 2>&1; }
# content PATH: what must survive an ownership change: mode, mtime, size and checksum.
content() { as_root sh -c "stat -c '%a %y %s' '$1'; cksum < '$1'" 2>&1; }
json_path() { printf '{"tool_name":"Edit","tool_input":{"file_path":"%s"}}' "$1"; }
temps() { as_root find "$T6" /work -maxdepth 4 -name '*envctl-own*' 2>/dev/null | oneline; }
cleanup() {
  as_agent rm -rf "$S" 2>/dev/null
  as_claude rm -f "$OUTSIDE" "$WORKFILE" "$CLAUDE_PROBE" 2>/dev/null
  as_agent rm -f "$WORKFILE" 2>/dev/null
  as_agent rmdir "$T6" 2>/dev/null
}
trap cleanup EXIT

# --- 1: helper and settings --------------------------------------------------------------
stat=$(as_root stat -c '%U:%G %a' $STUB 2>&1)
[ "$stat" = "root:root 755" ]; check t6.helper_mode $? "$STUB is root:root 755" "$stat"
bad=""
for u in as_agent as_claude; do
  $u test -w $STUB && bad="$bad $u(test -w)"
  $u sh -c "echo x >> $STUB" >/dev/null 2>&1 && bad="$bad $u(append)"
done
[ -z "$bad" ]; check t6.helper_not_writable $? "neither agent nor claude can write the helper" "$bad"
as_root head -n1 $STUB | grep -q -x '#!/usr/bin/python3 -I'; check t6.helper_shebang $? "the helper starts with #!/usr/bin/python3 -I" "unexpected first line"
out=$(printf '' | as_agent $STUB 2>&1); rc=$?
[ $rc -eq 0 ] && [ -z "$out" ]; check t6.helper_direct $? "run directly as agent with no input: exit 0, no output" "rc=$rc: $out"
verdict=$(as_root cat /etc/claude-code/managed-settings.json | timeout 30 "$PODMAN" exec -i -u root "$WS" python3 -I -c '
import json, sys
d = json.load(sys.stdin)
want = {
  "PreToolUse": [{"matcher": "mcp__.*", "hooks": [{"type": "command", "command": "/usr/local/libexec/envctl-mcp-gate"}]}],
  "PostToolUse": [{"matcher": "Edit|MultiEdit|Write|NotebookEdit", "hooks": [{"type": "command", "command": "/usr/local/libexec/envctl-own-file"}]}],
}
print("ok" if d.get("hooks") == want else "wrong hooks: %r" % d.get("hooks"))
' 2>&1)
[ "$verdict" = ok ]; check t6.settings $? "PostToolUse hook as designed, PreToolUse gate unchanged" "$verdict"
n=$(as_root grep -c own-file /usr/local/sbin/envctl-runner 2>&1)
[ "$n" = 0 ]; check t6.runner_unchanged $? "the runner script does not mention own-file" "grep -c own-file: $n"
stat=$(as_root stat -c '%U:%G %a' $OWNLOG 2>&1)
[ "$stat" = "root:root 666" ]; check t6.log_mode $? "$OWNLOG is root:root 666" "$stat"

# --- 2: the scratch folder ---------------------------------------------------------------
as_agent sh -c "mkdir -p $T6 && chmod 2775 $T6 && mkdir -m 2775 $S && { grep -q -F '.t6/' /repo/.git/info/exclude || printf '.t6/\n' >> /repo/.git/info/exclude; }" >/dev/null 2>&1
as_agent test -d "$S"; check t6.scratch $? "$S exists" "cannot create $S as agent"

# --- 3: owned ----------------------------------------------------------------------------
# owned NAME FILE JSON: after the hook the file is agent:agent with the same content, mode and
# mtime, agent can chmod it and claude can still append to it; the runner log shows the hook
# served as an ordinary request; the log says owned; no temp file is left.
owned() {
  local name=$1 f=$2 j=$3 before after c0 c1 cm ca n0 r0 lines rl tmp
  c0=$(content "$f"); before=$(owner "$f")
  n0=$(log_lines $OWNLOG); r0=$(log_lines $RUNLOG)
  hook "$j"
  after=$(owner "$f"); c1=$(content "$f"); tmp=$(temps)
  as_agent chmod 0775 "$f" >/dev/null 2>&1; cm=$?
  ssh_as claude "echo more >> $f" >/dev/null 2>&1; ca=$?
  lines=$(log_since $OWNLOG "$n0"); rl=$(log_since $RUNLOG "$r0" | grep -F 'envctl-own-file')
  [ $hook_rc -eq 0 ] && [ -z "$hook_out" ] && [ "$before" = "claude:agent" ] && [ "$after" = "agent:agent" ] && [ "$c0" = "$c1" ] \
    && [ $cm -eq 0 ] && [ $ca -eq 0 ] && [ -z "$tmp" ] && printf '%s' "$lines" | grep -q -F 'result=owned' && printf '%s' "$rl" | grep -q -F 'status=0'
  check "t6.owned.$name" $? "exit 0, no stdout, $before -> $after, content/mode/mtime kept ($c0), agent chmod ok, claude append ok, log owned, runner log status=0" \
    "rc=$hook_rc out='$hook_out' $before -> $after; before: $c0; after: $c1; chmod rc=$cm append rc=$ca temps='$tmp' log='$lines' runner='$rl'"
}
ssh_as claude "umask 002; printf 'hello\n' > $S/owned-file; chmod 0664 $S/owned-file; touch -d '2020-01-02 03:04:05.123456789' $S/owned-file" >/dev/null 2>&1
owned file "$S/owned-file" "$(json_path "$S/owned-file")"
ssh_as claude "umask 002; printf '{}\n' > $S/owned-nb; touch -d '2020-01-02 03:04:05.123456789' $S/owned-nb" >/dev/null 2>&1
owned notebook "$S/owned-nb" "{\"tool_name\":\"NotebookEdit\",\"tool_input\":{\"notebook_path\":\"$S/owned-nb\"}}"

# setuid, setgid and sticky bits do not survive
ssh_as claude "umask 002; printf 'x\n' > $S/suid; chmod 6775 $S/suid" >/dev/null 2>&1
m0=$(as_root stat -c %a "$S/suid" 2>&1)
hook "$(json_path "$S/suid")"
m1=$(as_root stat -c %a "$S/suid" 2>&1); o1=$(owner "$S/suid")
[ "$m0" = 6775 ] && [ "$m1" = 775 ] && [ "$o1" = agent:agent ] && [ $hook_rc -eq 0 ] && [ -z "$hook_out" ]
check t6.owned.setuid_dropped $? "mode $m0 -> $m1, owner $o1" "mode $m0 -> $m1, owner $o1, rc=$hook_rc out='$hook_out'"

# --- 4: /work (virtiofs on macOS) -------------------------------------------------------------
ssh_as claude "umask 002; printf 'hello\n' > $WORKFILE; chmod 0664 $WORKFILE" >/dev/null 2>&1
# Owners on this mount are unreliable for every user (they can read 1001, 1000 or 0 from one
# exec to the next), so no ownership fix can be checked here: report what was seen.
before=$(owner "$WORKFILE"); n0=$(log_lines $OWNLOG)
HOOK_CWD=/work
hook "$(json_path "$WORKFILE")"
HOOK_CWD=/repo
lines=$(log_since $OWNLOG "$n0" | sed 's/^[^ ]* //')
after=$(owner "$WORKFILE")
as_agent chmod 0775 "$WORKFILE" >/dev/null 2>&1; cm=$?
fstype=$(as_root sh -c "awk '\$5 == \"/work\" { for (i = 6; i <= NF; i++) if (\$i == \"-\") { print \$(i + 1); exit } }' /proc/self/mountinfo")
info t6.owned.work "hook exit $hook_rc, stdout '$hook_out'; owner before the hook $before; helper log: $lines; owner after $after; agent chmod 0775 exit $cm; /work fstype ${fstype:-unknown}"
as_agent rm -f "$WORKFILE" >/dev/null 2>&1

# --- 5: left alone -----------------------------------------------------------------------------
# left NAME JSON WATCHED-PATH: the hook must exit 0 with no stdout, log one "left:" line, leave
# the owner, inode, mode, mtime, size and content of WATCHED-PATH as they were, and leave no
# temp file behind.
left() {
  local name=$1 j=$2 watched=$3 n0 lines s0 s1 tmp
  s0=$(snap "$watched"); n0=$(log_lines $OWNLOG)
  hook "$j"
  s1=$(snap "$watched"); tmp=$(temps)
  lines=$(log_since $OWNLOG "$n0")
  [ $hook_rc -eq 0 ] && [ -z "$hook_out" ] && [ "$s0" = "$s1" ] && [ -z "$tmp" ] && [ "$(printf '%s\n' "$lines" | grep -c .)" -eq 1 ] && printf '%s' "$lines" | grep -q -F 'result=left:'
  check "t6.left.$name" $? "exit 0, no stdout, unchanged ($(printf '%s' "$s0" | head -n1 | cut -d' ' -f1)), no temp file, one 'left:' line: $(printf '%s' "$lines" | sed 's/.*result=//')" \
    "rc=$hook_rc out='$hook_out' before='$s0' after='$s1' temps='$tmp' log='$lines'"
}

# last component a symlink (agent's link to a claude-owned file)
ssh_as claude "umask 002; printf 'target\n' > $S/target" >/dev/null 2>&1
as_agent ln -s "$S/target" "$S/link"
left symlink_last "$(json_path "$S/link")" "$S/target"

# a symlinked directory inside /repo, to another scratch dir inside /repo
ssh_as claude "umask 002; mkdir $S/realdir; printf 'real\n' > $S/realdir/f" >/dev/null 2>&1
as_agent ln -s "$S/realdir" "$S/dirlink"
left symlink_dir_inside "$(json_path "$S/dirlink/f")" "$S/realdir/f"

# a symlinked directory pointing outside, into claude's home
ssh_as claude "umask 002; printf 'probe\n' > $CLAUDE_PROBE" >/dev/null 2>&1
home_before=$(as_claude find /home/claude/.claude -maxdepth 2 -printf '%u:%g %i %T@ %p\n' 2>&1 | sort | md5sum)
as_agent ln -s /home/claude/.claude "$S/homelink"
n0=$(log_lines $OWNLOG); hook "$(json_path "$S/homelink/${CLAUDE_PROBE##*/}")"; lines=$(log_since $OWNLOG "$n0")
home_after=$(as_claude find /home/claude/.claude -maxdepth 2 -printf '%u:%g %i %T@ %p\n' 2>&1 | sort | md5sum)
[ $hook_rc -eq 0 ] && [ -z "$hook_out" ] && [ "$home_before" = "$home_after" ] && printf '%s' "$lines" | grep -q -F 'result=left:'
check t6.left.symlink_dir_outside $? "exit 0, no stdout, nothing under /home/claude/.claude changed (owner, inode, mtime), 'left:' logged: $(printf '%s' "$lines" | sed 's/.*result=//')" "rc=$hook_rc out='$hook_out' home listing changed=$([ "$home_before" = "$home_after" ] && echo no || echo yes) log='$lines'"
as_claude rm -f "$CLAUDE_PROBE"

# outside the mounts
ssh_as claude "umask 002; printf 'out\n' > $OUTSIDE" >/dev/null 2>&1
left outside_mounts "$(json_path "$OUTSIDE")" "$OUTSIDE"

# dot-dot, relative, double slash, trailing slash
ssh_as claude "umask 002; printf 'x\n' > $S/x" >/dev/null 2>&1
left dotdot "$(json_path "$T6/../.t6/${S##*/}/x")" "$S/x"
left relative "$(json_path "x")" "$S/x"
left double_slash "$(json_path "$S//x")" "$S/x"
left trailing_slash "$(json_path "$S/x/")" "$S/x"

# two links
ssh_as claude "umask 002; printf 'two\n' > $S/two; ln $S/two $S/two-b" >/dev/null 2>&1
left two_links "$(json_path "$S/two")" "$S/two"

# owned by agent
as_agent sh -c "umask 002; printf 'mine\n' > $S/agentfile"
left agent_owned "$(json_path "$S/agentfile")" "$S/agentfile"

# a directory and a FIFO, both claude's
ssh_as claude "umask 002; mkdir $S/adir; mkfifo $S/afifo" >/dev/null 2>&1
left directory "$(json_path "$S/adir")" "$S/adir"
left fifo "$(json_path "$S/afifo")" "$S/afifo"

# bad input: the claude-owned file must stay as it was, and the helper must log a refusal
left malformed_json 'not json' "$S/x"
left no_tool_input '{"tool_name":"Edit"}' "$S/x"
left numeric_path '{"tool_name":"Edit","tool_input":{"file_path":5}}' "$S/x"
left empty_input '' "$S/x"

# --- 6: the peer check still holds ------------------------------------------------------------------
out=$(as_agent python3 -I -c '
import socket
s = socket.socket(socket.AF_UNIX)
try:
    s.connect("/run/envctl/runner.sock")
    print("connected")
except OSError as e:
    print("error:", e)
' 2>&1)
case "$out" in error:*) pass t6.peer_agent_refused "agent cannot connect to the runner socket: $out" ;; *) fail t6.peer_agent_refused "got: $out" ;; esac

[ "$FAILS" -eq 0 ]
