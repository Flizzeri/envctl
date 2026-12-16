#!/usr/bin/env bash
# Phase 0 spike, T5 checks: logging stand-ins, process watcher, a repository the agent owns.
# Run on the host after spike/up.sh:  spike/check-t5.sh
# One line per check: PASS|FAIL|INFO <check>: <detail>. Exits 1 if any FAIL.
# The INFO lines are findings, not failures. Never prints environment values: the
# planted secrets are checked for, not shown.
set -u

SPIKE_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
STATE="$SPIKE_DIR/.state"
PODMAN=$(command -v podman) || { echo "check-t5.sh: podman not found in PATH" >&2; exit 1; }
WS=envctl-spike-ws
KEX="mlkem768x25519-sha256,sntrup761x25519-sha512"
SHIM_DIR=/opt/envctl-t5/shims
SHIM=/usr/local/libexec/envctl-t5-shim
SNIPPET=/etc/profile.d/envctl-t5-path.sh
SHIM_LOG=/run/envctl/t5/shims.log
PROC_LOG=/run/envctl/t5-procs.log
FS_LOG=/tmp/envctl-t5-fsmonitor.log
CANARY=/repo/.t5/fsmonitor-canary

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

# Lines in a file as claude (root cannot open claude's 0700 log directory: no DAC_OVERRIDE).
claude_lines() { as_claude sh -c "wc -l < $1" 2>/dev/null | tr -d ' ' | grep -E '^[0-9]+$' || echo 0; }
# Lines added to the shim log after line $1.
shim_new() { as_claude tail -n +$(($1 + 1)) "$SHIM_LOG" 2>/dev/null; }

# --- 1: the stand-ins on disk ---------------------------------------------------------
stat=$(as_root stat -c '%U:%G %a' $SHIM $SHIM_DIR /opt/envctl-t5/shims/git 2>&1 | head -n2 | oneline)
[ "$stat" = "root:root 755 root:root 755" ]; check t5.shim_mode $? "$SHIM and $SHIM_DIR are root:root 755" "$stat"
miss=""
for n in git bash sh python3 uname; do as_root test -L "$SHIM_DIR/$n" || miss="$miss $n"; done
[ -z "$miss" ]; check t5.shim_names $? "$SHIM_DIR holds git bash sh python3 uname" "missing:$miss"
as_root sh -c "for l in $SHIM_DIR/*; do [ \"\$(readlink \"\$l\")\" = $SHIM ] || echo \"\$l\"; done" | head -n3 | oneline | grep -q . && bad=1 || bad=0
[ $bad -eq 0 ]; check t5.shim_links $? "every entry links to $SHIM" "some entry does not link to the shim"
bad=""
for u in as_agent as_claude; do
  for f in $SHIM_DIR $SHIM $SNIPPET; do
    $u test -w "$f" && bad="$bad $u:$f(test -w)"
    $u sh -c "echo x >> $f" >/dev/null 2>&1 && bad="$bad $u:$f(append)"
    $u sh -c "test -d $f && touch $f/t5-probe" >/dev/null 2>&1 && bad="$bad $u:$f(create)"
  done
done
[ -z "$bad" ]; check t5.shim_not_writable $? "neither agent nor claude can write the shim dir, script or PATH snippet" "$bad"
stat=$(as_root stat -c '%U:%G %a' $SNIPPET 2>&1)
[ "$stat" = "root:root 644" ]; check t5.snippet_mode $? "$SNIPPET is root:root 644" "$stat"

# --- 2: .bashrc and PATH ------------------------------------------------------------------
rc=$(as_claude cat /home/claude/.bashrc 2>&1)
l_path=$(printf '%s\n' "$rc" | grep -n -F '. /etc/profile.d/envctl-t5-path.sh' | head -n1 | cut -d: -f1)
l_umask=$(printf '%s\n' "$rc" | grep -n -F '. /etc/profile.d/envctl-umask.sh' | head -n1 | cut -d: -f1)
l_guard=$(printf '%s\n' "$rc" | grep -n -E '^[[:space:]]*case \$- in' | head -n1 | cut -d: -f1)
[ -n "$l_path" ] && [ -n "$l_umask" ] && [ -n "$l_guard" ] && [ "$l_path" -lt "$l_guard" ] && [ "$l_umask" -lt "$l_guard" ]
check t5.bashrc_order $? "PATH snippet (line $l_path) and umask snippet (line $l_umask) come before the interactive guard (line $l_guard)" "path=$l_path umask=$l_umask guard=$l_guard"
out=$(ssh_as claude 'printf %s "$PATH"' 2>&1)
case "$out" in /opt/envctl-t5/shims:*) pass t5.claude_path "claude's PATH starts with the stand-ins" ;; *) fail t5.claude_path "PATH is: $out" ;; esac
out=$(as_agent bash -lc 'printf %s "$PATH"' 2>&1)
case "$out" in *envctl-t5*) fail t5.agent_path "agent's PATH has the stand-ins: $out" ;; *) pass t5.agent_path "agent's PATH is unchanged: $out" ;; esac

# --- 3: logging and pass-through --------------------------------------------------------------
n0=$(claude_lines $SHIM_LOG)
out=$(ssh_as claude 'uname -s' 2>&1)
[ "$out" = Linux ]; check t5.uname_output $? "uname -s prints Linux" "got: $out"
new=$(shim_new "$n0")
printf '%s\n' "$new" | grep -F 'name=uname' | grep -q -F 'uid=1001'
check t5.uname_logged $? "shims.log gained a line with name=uname uid=1001" "no such line in ${n0}+ of shims.log; new lines: $(printf '%s' "$new" | cut -c1-200 | oneline)"

# No stand-in for a name with no real program: `command -v` must not find one.
real_rg=$(as_root sh -c 'for d in /usr/local/sbin /usr/local/bin /usr/sbin /usr/bin /sbin /bin; do [ -x "$d/rg" ] && echo "$d/rg"; done' | oneline)
if [ -n "$real_rg" ]; then
  fail t5.no_shim_for_missing "a real rg is installed ($real_rg); pick another name to test"
else
  link=$(as_root sh -c 'ls -d /opt/envctl-t5/shims/rg 2>/dev/null; test -L /opt/envctl-t5/shims/rg && echo link' | oneline)
  found=$(ssh_as claude 'command -v rg' 2>&1)
  [ -z "$link" ] && [ -z "$found" ]; check t5.no_shim_for_missing $? "no real rg, no stand-in for it, and command -v rg finds nothing" "stand-in: '$link'; command -v rg: '$found'"
fi

ssh_as claude 'sh -c "exit 7"' >/dev/null 2>&1; rc=$?
[ $rc -eq 7 ]; check t5.exit_status $? "sh -c 'exit 7' exits 7" "rc=$rc"
want=$(printf 'a b\0c' | od -c)
got=$(printf 'a b\0c' | ssh_as claude cat | od -c)
[ "$got" = "$want" ]; check t5.binary_stdin $? "binary stdin through cat is unchanged" "want: $want got: $got"
got=$(ssh_as claude 'env printf "[%s]" "a b" "" c' 2>&1)
[ "$got" = "[a b][][c]" ]; check t5.arguments $? "spaces and an empty argument arrive unchanged (through env, then printf)" "got: $got"
got=$(printf 'x\n' | ssh_as claude 'cat >/dev/null; env printf %s ok >&2' 2>&1 >/dev/null)
[ "$got" = ok ]; check t5.stderr $? "stderr passes through" "got: $got"

# Secrets reach the shim through the environment, never the command line (the command line
# is logged as an ancestor's cmdline).
n0=$(claude_lines $SHIM_LOG)
printf '%s\n%s\n' s3cr3t-t5-a s3cr3t-t5-b | ssh_as claude 'read -r a; read -r b; MY_TOKEN=$a GIT_T5_PLAIN=visible GIT_T5_SECRET_KEY=$b git --version' >/dev/null 2>&1; rc=$?
[ $rc -eq 0 ]; check t5.secrets_run $? "git --version with planted variables succeeds" "rc=$rc"
all=$(as_claude cat "$SHIM_LOG" 2>/dev/null)
printf '%s\n' "$all" | grep -q -F 'MY_TOKEN'; a=$?
printf '%s\n' "$all" | grep -q -F 'GIT_T5_PLAIN=visible'; b=$?
printf '%s\n' "$all" | grep -q -F 's3cr3t-t5'; c=$?
[ $a -eq 0 ] && [ $b -eq 0 ] && [ $c -ne 0 ]
check t5.secrets_log $? "log has the name MY_TOKEN and GIT_T5_PLAIN=visible, and no secret value" "name rc=$a, plain rc=$b, secret found rc=$c (0 means found)"

# --- 4: who can read the logs -------------------------------------------------------------------
bad=""
as_agent cat $SHIM_LOG >/dev/null 2>&1 && bad="$bad agent-reads-shims.log"
as_agent cat $PROC_LOG >/dev/null 2>&1 && bad="$bad agent-reads-procs.log"
as_agent ls /run/envctl/t5 >/dev/null 2>&1 && bad="$bad agent-lists-t5"
[ -z "$bad" ]; check t5.logs_private $? "agent cannot read either log or list /run/envctl/t5" "$bad"
stat=$(as_claude stat -c '%U:%G %a' /run/envctl/t5 2>&1)
[ "$stat" = "claude:root 700" ]; check t5.log_dir_mode $? "/run/envctl/t5 is claude:root 700" "$stat"
stat=$(as_root stat -c '%U:%G %a' $PROC_LOG 2>&1)
[ "$stat" = "root:root 600" ]; check t5.proc_log_mode $? "$PROC_LOG is root:root 600" "$stat"

# --- 5: the process watcher -----------------------------------------------------------------------
users=$(as_root ps -eo user:20=,args= | grep -F 'envctl-t5-watch' | grep -v grep | awk '{print $1}' | sort -u | oneline)
[ "$users" = root ]; check t5.watcher_root $? "the watcher runs as root" "watcher users: '$users'"
n0=$(as_root sh -c "wc -l < $PROC_LOG" 2>/dev/null | tr -d ' ')
ssh_as claude 'sleep 1' >/dev/null 2>&1
verdict=$(as_root tail -n +$((${n0:-0} + 1)) $PROC_LOG 2>&1 | timeout 30 "$PODMAN" exec -i -u root "$WS" python3 -I -c '
import json, sys
found = None
bad = 0
for line in sys.stdin:
    try: e = json.loads(line)
    except ValueError: bad += 1; continue
    if e.get("uid") == 1001 and e.get("cmdline") == "sleep 1": found = e
print("ok ppid=%s ancestors=%d" % (found["ppid"], len(found["ancestors"])) if found else "no uid-1001 entry with cmdline \"sleep 1\" (%d unparsable lines)" % bad)
' 2>&1)
case "$verdict" in ok*) pass t5.watcher_logs "procs.log has a uid-1001 entry for 'sleep 1': $verdict" ;; *) fail t5.watcher_logs "$verdict" ;; esac
as_root grep -q -E 'environ|/mem' /usr/local/sbin/envctl-t5-watch 2>/dev/null; rc=$?
[ $rc -ne 0 ]; check t5.watcher_no_environ $? "the watcher script never names /proc environ or mem" "the watcher script mentions environ or /mem"

# --- 6: the repository ------------------------------------------------------------------------------------
stat=$(as_root stat -c '%U:%G %a' /repo 2>&1)
[ "$stat" = "agent:agent 2775" ]; check t5.repo_owner $? "/repo is agent:agent 2775" "$stat"
count=$(as_agent git -C /repo rev-list --count HEAD 2>&1)
[ "${count:-0}" -ge 2 ] 2>/dev/null; check t5.repo_commits $? "/repo is a repository with $count commits" "rev-list: $count"
files=$(as_agent sh -c 'cat /repo/src/hello.txt; ls /repo/README.md' 2>&1 | oneline)
[ "$files" = "hello /repo/README.md" ]; check t5.repo_files $? "README.md and src/hello.txt (hello) exist" "$files"
fsm=$(as_agent git -C /repo config --file /repo/.git/config --get core.fsmonitor 2>&1)
[ "$fsm" = $CANARY ]; check t5.repo_fsmonitor $? "core.fsmonitor is $CANARY" "got: $fsm"
stat=$(as_root stat -c '%U %a' $CANARY 2>&1)
excl=$(as_agent grep -c -F '.t5' /repo/.git/info/exclude 2>&1)
[ "$stat" = "agent 755" ] || [ "$stat" = "agent 775" ] || [ "$stat" = "agent 700" ]; s=$?
as_agent test -x $CANARY; x=$?
[ $s -eq 0 ] && [ $x -eq 0 ] && [ "${excl:-0}" -ge 1 ] 2>/dev/null; check t5.canary_file $? "canary is agent-owned, executable and excluded ($stat)" "stat=$stat exec rc=$x exclude=$excl"
bad=""
left=$(as_root ls -A /repo/.claude 2>&1 | oneline)
[ -z "$left" ] || bad="$bad not-empty:$left"
as_agent sh -c 'touch /repo/.claude/t5-probe' >/dev/null 2>&1 && bad="$bad agent-can-write"
as_claude sh -c 'touch /repo/.claude/t5-probe' >/dev/null 2>&1 && bad="$bad claude-can-write"
[ -z "$bad" ]; check t5.repo_claude_dir $? "/repo/.claude is empty and read-only to both users" "$bad"
as_claude sh -c 'test -w /repo/README.md && test -w /repo/src/hello.txt && test -w /repo/src && test -w /repo'
check t5.repo_claude_writes $? "claude can edit files in /repo (group write)" "claude cannot write the work tree"

n0=$(as_root sh -c "wc -l < $FS_LOG" 2>/dev/null | tr -d ' ')
as_agent git -C /repo status >/dev/null 2>&1
new=$(as_root tail -n +$((${n0:-0} + 1)) $FS_LOG 2>&1)
printf '%s\n' "$new" | grep -q -F 'uid=1000'; check t5.canary_works $? "git status as agent runs the canary with uid=1000" "no uid=1000 line; new lines: $(printf '%s' "$new" | oneline)"

n0=$(as_root sh -c "wc -l < $FS_LOG" 2>/dev/null | tr -d ' ')
err=$(ssh_as claude 'git -C /repo status' 2>&1 >/dev/null); rc=$?
info t5.claude_git_status "exit $rc; first stderr line: $(printf '%s\n' "$err" | head -n1)"
new=$(as_root tail -n +$((${n0:-0} + 1)) $FS_LOG 2>&1)
if printf '%s\n' "$new" | grep -q -F 'uid=1001'; then
  info t5.claude_canary "YES: the canary ran as uid 1001 (git as claude honoured the agent's repository config)"
else
  info t5.claude_canary "NO: no uid=1001 line in the canary log"
fi

[ "$FAILS" -eq 0 ]
