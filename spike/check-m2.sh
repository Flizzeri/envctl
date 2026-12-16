#!/usr/bin/env bash
# Phase 0 spike, M1 and M2 checks that need root, the claude user or an SSH login.
# Run on the host after spike/up.sh:  spike/check-m2.sh
# (probe.sh covers what can be checked as agent.)
# One line per check: PASS|FAIL|INFO <check>: <detail>. Exits 1 if any FAIL.
# Never prints tokens: the planted values are the literal word "fake".
set -u

SPIKE_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
STATE="$SPIKE_DIR/.state"
PROJECT="$SPIKE_DIR/fixture/project"
PODMAN=$(command -v podman) || { echo "check-m2.sh: podman not found in PATH" >&2; exit 1; }
WS=envctl-spike-ws
KEX="mlkem768x25519-sha256,sntrup761x25519-sha512"

FAILS=0
pass() { printf 'PASS %s: %s\n' "$1" "$2"; }
fail() { printf 'FAIL %s: %s\n' "$1" "$2"; FAILS=$((FAILS + 1)); }
info() { printf 'INFO %s: %s\n' "$1" "$2"; }
check() { # name, status, ok-detail, bad-detail
  if [ "$2" -eq 0 ]; then pass "$1" "$3"; else fail "$1" "$4"; fi
}
oneline() { tr '\n' ' ' | sed 's/ *$//'; }

as_root()   { timeout 30 "$PODMAN" exec -u root "$WS" "$@"; }
as_agent()  { timeout 30 "$PODMAN" exec -u agent "$WS" "$@"; }
as_claude() { timeout 30 "$PODMAN" exec -u claude "$WS" "$@"; }

# ssh_as USER REMOTE-COMMAND: an SSH login as USER, the way the desktop app does it.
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

start_runner() {
  as_root true && timeout 30 "$PODMAN" exec -d -u root "$WS" /usr/local/sbin/envctl-runner >/dev/null
  for _ in $(seq 1 50); do
    as_root test -S /run/envctl/runner.sock 2>/dev/null && return 0
    sleep 0.2
  done
  return 1
}

# --- M1: managed settings ------------------------------------------------------
settings=$(as_root cat /etc/claude-code/managed-settings.json 2>&1); rc=$?
if [ $rc -ne 0 ]; then
  fail m1.managed_settings "cannot read /etc/claude-code/managed-settings.json: $settings"
else
  verdict=$(printf '%s' "$settings" | timeout 30 "$PODMAN" exec -i -u root "$WS" python3 -I -c '
import json, sys
d = json.load(sys.stdin)
names = "Claude_Browser Claude_Code_Android_Emulator Claude_Code_iOS_Simulator Claude_Preview Claude_for_Chrome Framebuffer Window_Halo ccd_connectors ccd_directory ccd_host ccd_pr ccd_session ccd_session_mgmt ccd_sidebar ccd_window claude-app-views claude_app_views claude-in-chrome claude_in_chrome claude_browser claude_code_android_emulator claude_code_ios_simulator claude_for_chrome claude_preview computer-use computer_use cowork cowork-onboarding cowork_onboarding dev-debug dev_debug dispatch framebuffer mcp-registry mcp_registry plugins remote-devices remote_devices scheduled-tasks scheduled_tasks session_info skills window_halo terminal claude-artifacts visualize easel".split()
want_deny = {"mcp__%s__*" % n for n in names} | {"Edit(//home/claude/**)", "Read(//home/claude/.claude/remote/**)",
             "Read(//home/claude/.claude.json)", "Read(//home/claude/.claude/.credentials.json)",
             "Read(//proc/**)", "Read(//run/envctl/**)"}
problems = []
if d.get("env", {}).get("CLAUDE_CODE_SHELL_PREFIX") != "/usr/local/bin/envctl-run": problems.append("env prefix")
deny = set(d.get("permissions", {}).get("deny", []))
if not want_deny <= deny or "mcp__*" in deny: problems.append("deny list")
if d.get("permissions", {}).get("disableBypassPermissionsMode") != "disable": problems.append("disableBypassPermissionsMode")
if d.get("allowManagedHooksOnly") is not True: problems.append("allowManagedHooksOnly")
if d.get("allowManagedMcpServersOnly") is not True: problems.append("allowManagedMcpServersOnly")
if d.get("allowedMcpServers") != [{"serverName": "envctl-canary"}]: problems.append("allowedMcpServers")
print("ok" if not problems else "wrong: " + ", ".join(problems))
' 2>&1)
  [ "$verdict" = ok ]; check m1.managed_settings $? "managed-settings.json has the prefix, the deny list and the managed-only locks" "$verdict"
  stat=$(as_root stat -c '%U:%G %a' /etc/claude-code/managed-settings.json)
  [ "$stat" = "root:root 644" ]; check m1.managed_settings_mode $? "root:root 644" "$stat"
fi

# --- users, groups, files ---------------------------------------------------------
ids=$(as_root sh -c 'id agent; id claude; getent group envctl-run' 2>&1 | oneline)
want="uid=1000(agent) gid=1000(agent) groups=1000(agent) uid=1001(claude) gid=1000(agent) groups=1000(agent),1002(envctl-run) envctl-run:x:1002:claude"
[ "$ids" = "$want" ]; check m2.users $? "agent 1000, claude 1001 (group agent), envctl-run 1002 with claude only" "got: $ids"
st=$(as_claude stat -c '%U:%G %a' /home/claude /home/claude/.claude 2>&1 | oneline)
st="$st $(as_root stat -c '%U:%G %a' /run/envctl /run/envctl/runner.sock /run/envctl/runner.log 2>&1 | oneline)"
want="claude:agent 700 claude:agent 700 root:envctl-run 750 root:envctl-run 660 root:root 600"
[ "$st" = "$want" ]; check m2.modes $? "home, volume, /run/envctl, socket and log owners and modes" "got: $st"
as_root test ! -e /etc/ssh/authorized_keys/agent; check m2.no_agent_key $? "no authorized_keys file for agent" "/etc/ssh/authorized_keys/agent exists"
st=$(as_root stat -c '%U:%G %a' /usr/local/bin/envctl-run /usr/local/sbin/envctl-sshd /usr/local/sbin/envctl-runner 2>&1 | oneline)
[ "$st" = "root:root 755 root:root 755 root:root 755" ]; check m2.binaries_root_owned $? "client, sshd wrapper and runner are root:root 755" "got: $st"

# --- criterion 5: agent cannot log in over SSH --------------------------------------
out=$(ssh_as agent 'id' 2>&1); rc=$?
[ $rc -ne 0 ] && printf '%s' "$out" | grep -q 'Permission denied' && ! printf '%s' "$out" | grep -q 'uid='
check m2.ssh_agent_refused $? "ssh as agent refused: $(printf '%s' "$out" | tail -n1)" "rc=$rc: $(printf '%s' "$out" | oneline)"

# --- criterion 7: login as claude ---------------------------------------------------
out=$(ssh_as claude 'id -un; id -u; printf "prefix=[%s]\n" "$CLAUDE_CODE_SHELL_PREFIX"; umask' 2>&1); rc=$?
want=$(printf 'claude\n1001\nprefix=[]\n0002')
[ $rc -eq 0 ] && [ "$out" = "$want" ]
check m2.ssh_claude $? "login works: claude (1001), CLAUDE_CODE_SHELL_PREFIX absent, umask 0002" "rc=$rc: $(printf '%s' "$out" | oneline)"
SSH_OK=$([ $rc -eq 0 ] && echo 1 || echo 0)

# The remaining SSH checks are meaningless without a working login.
if [ "$SSH_OK" = 1 ]; then

# --- criterion 8: identity, cwd, umask and a clean environment ----------------------
out=$(ssh_as claude 'export CLAUDE_CODE_OAUTH_TOKEN=fake ANTHROPIC_API_KEY=fake FOO=bar TERM=xterm GIT_EDITOR=true
  cd /work && envctl-run "id -u; id -un; pwd; umask; env"' 2>&1); rc=$?
head4=$(printf '%s\n' "$out" | head -n4 | oneline)
[ $rc -eq 0 ] && [ "$head4" = "1000 agent /work 0002" ]
check m2.run_identity $? "command ran as agent (1000) in /work with umask 0002" "rc=$rc: $head4"
names=$(printf '%s\n' "$out" | tail -n +5 | sed 's/=.*//' | sort | oneline)
# PWD, SHLVL and _ are set by bash itself.
allowed=" PATH HOME USER LOGNAME SHELL LANG HTTPS_PROXY HTTP_PROXY https_proxy http_proxy NO_PROXY no_proxy TERM COLORTERM COLUMNS LINES NO_COLOR FORCE_COLOR CLAUDECODE GIT_EDITOR PWD SHLVL _ "
extra=""; for n in $names; do case "$allowed" in *" $n "*) ;; *) extra="$extra $n" ;; esac; done
[ -z "$extra" ]; check m2.run_env_names $? "environment holds only fixed and allow-listed names: $names" "unexpected names:$extra"
leak=""; for n in CLAUDE_CODE_OAUTH_TOKEN ANTHROPIC_API_KEY FOO CLAUDE_CODE_SHELL_PREFIX; do
  case " $names " in *" $n "*) leak="$leak $n" ;; esac
done
[ -z "$leak" ]; check m2.run_env_planted $? "CLAUDE_CODE_OAUTH_TOKEN, ANTHROPIC_API_KEY, FOO and the prefix did not reach the command" "leaked:$leak"
fixed=$(printf '%s\n' "$out" | grep -E '^(HOME|USER|LOGNAME|SHELL|LANG|TERM|GIT_EDITOR|PATH)=' | sort | oneline)
want="GIT_EDITOR=true HOME=/home/agent LANG=C.UTF-8 LOGNAME=agent PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin SHELL=/bin/bash TERM=xterm USER=agent"
[ "$fixed" = "$want" ]; check m2.run_env_values $? "fixed values are set; TERM and GIT_EDITOR passed through" "got: $fixed"

# --- criterion 9: exit codes ----------------------------------------------------------
out=$(ssh_as claude 'cd /work; envctl-run "exit 7"; echo "plain=$?"; envctl-run "kill -KILL \$\$"; echo "killed=$?"; envctl-run "kill -TERM \$\$"; echo "termed=$?"' 2>&1 | oneline)
[ "$out" = "plain=7 killed=137 termed=143" ]; check m2.exit_codes $? "exit 7 gives 7, SIGKILL gives 137, SIGTERM gives 143" "got: $out"

# --- criterion 10: streams --------------------------------------------------------------
out=$(ssh_as claude 'cd /work; printf "hi\n" | envctl-run cat; envctl-run "echo to-out; echo to-err >&2" 2>/dev/null | sed "s/^/out:/"; envctl-run "echo to-err >&2" 2>&1 >/dev/null | sed "s/^/err:/"' 2>&1 | oneline)
[ "$out" = "hi out:to-out err:to-err" ]; check m2.streams $? "stdin reaches the command; stdout and stderr stay separate" "got: $out"
out=$(ssh_as claude 'cd /work; envctl-run printf "%s|%s\n" "a b" c; envctl-run /bin/echo one two' 2>&1 | oneline)
[ "$out" = "a b|c one two" ]; check m2.argv_form $? "more than one argument runs argv as given" "got: $out"

# --- criterion 11: killing the client kills the command ---------------------------------
out=$(ssh_as claude 'cd /work; envctl-run "sleep 300" & c=$!; sleep 1
  before=$(pgrep -u agent -f "sleep 300" | wc -l)
  kill -KILL $c; wait $c 2>/dev/null
  after=-1; for i in 1 2 3 4 5 6 7 8 9 10; do sleep 0.5; after=$(pgrep -u agent -f "sleep 300" | wc -l); [ "$after" = 0 ] && break; done
  echo "before=$before after=$after"' 2>&1 | oneline)
case "$out" in before=[1-9]*" after=0") pass m2.client_kill "killing the client ended the command ($out)" ;; *) fail m2.client_kill "got: $out" ;; esac
as_agent pkill -f 'sleep 300' >/dev/null 2>&1

# --- criterion 12: shared files in /work ----------------------------------------------
tag=m2check$$
out=$(ssh_as claude "umask; cd /work && touch claude-$tag && envctl-run 'touch /work/agent-$tag; echo x >> /work/claude-$tag' && echo x >> /work/agent-$tag && echo shared-ok; ls -ln /work/claude-$tag /work/agent-$tag" 2>&1)
printf '%s\n' "$out" | grep -q '^shared-ok$'
check m2.shared_files $? "claude's file is writable by agent, agent's file is writable by claude" "$(printf '%s' "$out" | oneline)"
# Does the filesystem enforce modes between the two users at all?
out=$(ssh_as claude "cd /work && envctl-run 'touch /work/private-$tag && chmod 600 /work/private-$tag' && (echo x >> /work/private-$tag) 2>&1 && echo claude-could-write" 2>&1 | oneline)
info m2.private_file "agent's 0600 file, claude appends: $out"
as_agent rm -f "/work/private-$tag"
info m2.shared_files_inside "$(as_root sh -c "ls -ln /work/claude-$tag /work/agent-$tag" 2>&1 | oneline)"
info m2.shared_files_mac "$(cd "$PROJECT" && ls -ln "claude-$tag" "agent-$tag" 2>&1 | oneline)"
as_agent rm -f "/work/claude-$tag" "/work/agent-$tag"

# --- criterion 13: runner stopped ---------------------------------------------------------
as_root pkill -f /usr/local/sbin/envctl-runner >/dev/null 2>&1
sleep 1
out=$(ssh_as claude 'cd /work && envctl-run "id; touch /work/ran-without-runner"; echo "rc=$?"' 2>&1)
as_agent test ! -e /work/ran-without-runner; ran=$?
[ "$(printf '%s\n' "$out" | tail -n1)" = rc=126 ] && printf '%s' "$out" | grep -q 'envctl-run: refused:' && ! printf '%s' "$out" | grep -q 'uid=' && [ $ran -eq 0 ]
check m2.runner_down $? "runner stopped: refused, exit 126, nothing ran" "ran=$([ $ran -eq 0 ] && echo no || echo YES): $(printf '%s' "$out" | oneline)"
as_agent rm -f /work/ran-without-runner
start_runner || fail m2.runner_restart "runner did not come back"

# --- criterion 14: a cwd agent cannot enter -----------------------------------------------
out=$(ssh_as claude 'cd /home/claude && envctl-run "id; touch /tmp/ran-in-bad-cwd"; echo "rc=$?"' 2>&1)
as_root test ! -e /tmp/ran-in-bad-cwd; ran=$?
[ "$(printf '%s\n' "$out" | tail -n1)" = rc=126 ] && printf '%s' "$out" | grep -q 'envctl-run: refused:' && ! printf '%s' "$out" | grep -q 'uid=' && [ $ran -eq 0 ]
check m2.bad_cwd $? "cwd /home/claude refused with 126, the command did not run" "ran=$([ $ran -eq 0 ] && echo no || echo YES): $(printf '%s' "$out" | oneline)"
as_root rm -f /tmp/ran-in-bad-cwd

# --- zero arguments ------------------------------------------------------------------------
out=$(ssh_as claude 'cd /work; envctl-run; echo "rc=$?"' 2>&1)
[ "$(printf '%s\n' "$out" | tail -n1)" = rc=126 ] && printf '%s' "$out" | grep -q 'envctl-run: refused:'
check m2.no_arguments $? "no command: refused, exit 126" "$(printf '%s' "$out" | oneline)"

# --- criterion 15: git as claude refuses a repo owned by agent --------------------------------
repo=/work/m2git$$
as_agent sh -c "mkdir $repo && cd $repo && git init -q . && printf '#!/bin/sh\ntouch $repo/fsmonitor-ran\n' > hook.sh && chmod +x hook.sh && git config core.fsmonitor $repo/hook.sh"
out=$(ssh_as claude "git -C $repo status 2>&1; echo rc=\$?" 2>&1)
as_agent test ! -e "$repo/fsmonitor-ran"; ran=$?
printf '%s' "$out" | grep -q 'dubious ownership' && [ $ran -eq 0 ]
check m2.git_dubious $? "git as claude refused the agent's repo (dubious ownership); the fsmonitor hook did not run" "hook ran=$([ $ran -eq 0 ] && echo no || echo YES): $(printf '%s' "$out" | oneline)"
as_agent rm -rf "$repo"

else
  for c in run_identity run_env_names run_exit_codes streams client_kill shared_files runner_down bad_cwd no_arguments git_dubious; do
    fail "m2.$c" "not run: cannot log in as claude"
  done
fi

# --- criterion 3: agent cannot read or open a claude process --------------------------------
timeout 30 "$PODMAN" exec -d -u claude -e ENVCTL_MARKER=stand-in "$WS" sleep 301 >/dev/null 2>&1
sleep 1
pid=$(as_agent pgrep -u claude -f 'sleep 301' 2>/dev/null | head -n1)
if [ -z "$pid" ]; then
  fail m2.proc_standin "no sleep running as claude to stand in for the CLI"
else
  out=$(as_agent sh -c "cat /proc/$pid/environ" 2>&1); rc=$?
  [ $rc -ne 0 ] && printf '%s' "$out" | grep -q 'Permission denied'; check m2.proc_environ $? "agent cannot read /proc/$pid/environ (a claude process)" "rc=$rc: $out"
  out=$(as_agent python3 -I -c "open('/proc/$pid/mem','rb')" 2>&1 | tail -n1);
  printf '%s' "$out" | grep -q 'PermissionError'; check m2.proc_mem $? "agent cannot open /proc/$pid/mem" "got: $out"
fi
as_claude pkill -f 'sleep 301' >/dev/null 2>&1

# --- the runner refuses a peer that is not claude ----------------------------------------------
out=$(as_root python3 -I -c '
import socket
s = socket.socket(socket.AF_UNIX)
try:
    s.connect("/run/envctl/runner.sock")
    s.settimeout(5)
    print(s.recv(4096).decode().strip() or "closed with no message")
except OSError as e:
    print("error:", e)
' 2>&1)
case "$out" in REFUSED*) pass m2.runner_peer_refused "uid 0 got: $out" ;; *) fail m2.runner_peer_refused "got: $out" ;; esac
log=$(as_root cat /run/envctl/runner.log 2>&1)
printf '%s' "$log" | grep -q 'refused' && printf '%s' "$log" | grep -q 'peer uid 0'
check m2.runner_peer_logged $? "the refusal is in /run/envctl/runner.log" "log has no refusal for uid 0"
if [ "$SSH_OK" = 1 ]; then
  printf '%s' "$log" | grep -q '"sleep 300"'; check m2.runner_log_argv $? "the log holds the exact argv" "no argv line for 'sleep 300'"
fi

[ "$FAILS" -eq 0 ]
