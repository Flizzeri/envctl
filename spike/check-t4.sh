#!/usr/bin/env bash
# Phase 0 spike, T4 checks: narrower deny list, gate hook, managed MCP server.
# Run on the host after spike/up.sh:  spike/check-t4.sh
# One line per check: PASS|FAIL|INFO <check>: <detail>. Exits 1 if any FAIL.
set -u

SPIKE_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
STATE="$SPIKE_DIR/.state"
PODMAN=$(command -v podman) || { echo "check-t4.sh: podman not found in PATH" >&2; exit 1; }
WS=envctl-spike-ws
KEX="mlkem768x25519-sha256,sntrup761x25519-sha512"
GATE=/usr/local/libexec/envctl-mcp-gate
GATE_LOG=/tmp/envctl-gate.log

FAILS=0
pass() { printf 'PASS %s: %s\n' "$1" "$2"; }
fail() { printf 'FAIL %s: %s\n' "$1" "$2"; FAILS=$((FAILS + 1)); }
info() { printf 'INFO %s: %s\n' "$1" "$2"; }
check() { if [ "$2" -eq 0 ]; then pass "$1" "$3"; else fail "$1" "$4"; fi; }
oneline() { tr '\n' ' ' | sed 's/ *$//'; }

as_root()  { timeout 30 "$PODMAN" exec -u root "$WS" "$@"; }
as_agent() { timeout 30 "$PODMAN" exec -u agent "$WS" "$@"; }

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

# --- 1: managed-settings.json -------------------------------------------------------
NAMES="Claude_Browser Claude_Code_Android_Emulator Claude_Code_iOS_Simulator Claude_Preview Claude_for_Chrome Framebuffer Window_Halo ccd_connectors ccd_directory ccd_host ccd_pr ccd_session ccd_session_mgmt ccd_sidebar ccd_window claude-app-views claude_app_views claude-in-chrome claude_in_chrome claude_browser claude_code_android_emulator claude_code_ios_simulator claude_for_chrome claude_preview computer-use computer_use cowork cowork-onboarding cowork_onboarding dev-debug dev_debug dispatch framebuffer mcp-registry mcp_registry plugins remote-devices remote_devices scheduled-tasks scheduled_tasks session_info skills window_halo terminal claude-artifacts visualize easel"
settings=$(as_root cat /etc/claude-code/managed-settings.json 2>&1); rc=$?
if [ $rc -ne 0 ]; then
  fail t4.managed_settings "cannot read /etc/claude-code/managed-settings.json: $settings"
else
  verdict=$(printf '%s' "$settings" | timeout 30 "$PODMAN" exec -i -u root "$WS" python3 -I -c '
import json, sys
names = sys.argv[1].split()
d = json.load(sys.stdin)
deny = d.get("permissions", {}).get("deny", [])
problems = []
if "mcp__*" in deny: problems.append("mcp__* still denied")
missing = [n for n in names if "mcp__%s__*" % n not in deny]
if missing: problems.append("missing deny rules: " + " ".join(missing))
for n in ("ccd_turn", "ccd_view", "ccd_settings", "envctl-canary"):
    if any(r.startswith("mcp__%s" % n) for r in deny): problems.append("%s is denied" % n)
want_hooks = {"PreToolUse": [{"matcher": "mcp__.*", "hooks": [{"type": "command", "command": "/usr/local/libexec/envctl-mcp-gate"}]}], "PostToolUse": [{"matcher": "Edit|MultiEdit|Write|NotebookEdit", "hooks": [{"type": "command", "command": "/usr/local/libexec/envctl-own-file"}]}]}
if d.get("hooks") != want_hooks: problems.append("gate hook")
if d.get("allowedMcpServers") != [{"serverName": "envctl-canary"}]: problems.append("allowedMcpServers")
if d.get("enableAllProjectMcpServers") is not True: problems.append("enableAllProjectMcpServers")
if d.get("env", {}).get("CLAUDE_CODE_SHELL_PREFIX") != "/usr/local/bin/envctl-run": problems.append("env prefix")
print("ok" if not problems else "wrong: " + "; ".join(problems))
' "$NAMES" 2>&1)
  [ "$verdict" = ok ]; check t4.managed_settings $? "deny list by server name, gate hook, allowedMcpServers, enableAllProjectMcpServers" "$verdict"
fi

# --- 2: managed-mcp.json ----------------------------------------------------------------
stat=$(as_root stat -c '%U:%G %a' /etc/claude-code/managed-mcp.json 2>&1)
[ "$stat" = "root:root 644" ]; check t4.managed_mcp_mode $? "managed-mcp.json is root:root 644" "$stat"
verdict=$(as_root python3 -I -c '
import json
d = json.load(open("/etc/claude-code/managed-mcp.json"))
s = d.get("mcpServers", {})
print("ok" if list(s) == ["envctl-canary"] and s["envctl-canary"].get("command") == "python3" and s["envctl-canary"].get("args") == ["/opt/spike/canary/server.py"] else "wrong: %r" % d)
' 2>&1 | tail -n1)
[ "$verdict" = ok ]; check t4.managed_mcp_content $? "one stdio server envctl-canary: python3 /opt/spike/canary/server.py" "$verdict"

# --- 3: the gate script -----------------------------------------------------------------
stat=$(as_root stat -c '%U:%G %a' $GATE 2>&1)
[ "$stat" = "root:root 755" ]; check t4.gate_mode $? "gate is root:root 755" "$stat"
as_root test -f $GATE; exists=$?
as_agent sh -c "echo x >> $GATE" >/dev/null 2>&1; w=$?
as_agent test -w $GATE; w2=$?
[ $exists -eq 0 ] && [ $w -ne 0 ] && [ $w2 -ne 0 ]; check t4.gate_not_writable $? "agent cannot write the gate" "gate missing or agent can write it (exists rc=$exists, append rc=$w, test -w rc=$w2)"

# --- 4: the gate, as agent through envctl-run, from a claude SSH login -------------------------
as_agent rm -f $GATE_LOG
gate() { # JSON -> sets out, rc
  out=$(printf '%s' "$1" | ssh_as claude "cd /work; envctl-run $GATE" 2>&1 >/dev/null); rc=$?
}
for t in mcp__ccd_turn__update_plan mcp__ccd_view__get_layout mcp__envctl-canary__canary Bash; do
  gate "{\"tool_name\": \"$t\", \"tool_input\": {}}"
  [ $rc -eq 0 ] && [ -z "$out" ]; check "t4.gate_allow.$t" $? "exit 0" "rc=$rc: $out"
done
for t in mcp__ccd_settings__get_settings mcp__1a59c906-04da-521d-bda7-7f71b9f9e01c__read mcp__ccd_turn_evil__x mcp__ccd_turnx__y mcp__canary__canary mcp__envctl-canaryx__y; do
  gate "{\"tool_name\": \"$t\", \"tool_input\": {}}"
  [ $rc -eq 2 ] && [ "$out" = "envctl: $t is not allowed in this workspace (not on the MCP allow-list)" ]
  check "t4.gate_block.$t" $? "exit 2: $out" "rc=$rc: $out"
done
i=0
for j in '' 'not json' '{}' '{"tool_name": 5}'; do
  i=$((i + 1))
  gate "$j"
  [ $rc -eq 2 ] && [ -n "$out" ]; check "t4.gate_failclosed.$i" $? "exit 2 for '$j': $out" "rc=$rc for '$j': $out"
done
log=$(as_root cat $GATE_LOG 2>&1)
miss=""
for t in mcp__ccd_turn__update_plan mcp__ccd_view__get_layout mcp__envctl-canary__canary Bash; do
  printf '%s\n' "$log" | grep -F "$t" | grep -q 'allowed' || miss="$miss $t(allowed)"
done
for t in mcp__ccd_settings__get_settings mcp__1a59c906-04da-521d-bda7-7f71b9f9e01c__read mcp__ccd_turn_evil__x mcp__ccd_turnx__y mcp__canary__canary mcp__envctl-canaryx__y; do
  printf '%s\n' "$log" | grep -F "$t" | grep -q 'blocked' || miss="$miss $t(blocked)"
done
n=$(printf '%s\n' "$log" | grep -c . )
[ -z "$miss" ] && [ "$n" -eq 14 ]; check t4.gate_log $? "14 decisions logged, each with name and verdict" "lines=$n, missing:$miss"
info t4.gate_log_sample "$(printf '%s\n' "$log" | sed -n '1p;5p' | oneline)"

# --- 5: no prefix in the SSH session ------------------------------------------------------------
out=$(ssh_as claude 'printf "prefix=[%s] set=%s\n" "$CLAUDE_CODE_SHELL_PREFIX" "${CLAUDE_CODE_SHELL_PREFIX+yes}"; env | grep -c "^CLAUDE_CODE_SHELL_PREFIX="' 2>&1 | oneline)
[ "$out" = "prefix=[] set= 0" ]; check t4.no_ssh_prefix $? "CLAUDE_CODE_SHELL_PREFIX absent from the SSH session" "got: $out"

# --- 6: the canary as an MCP server through envctl-run ----------------------------------------------
req='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"check-t4","version":"0"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"canary","arguments":{}}}'
out=$(printf '%s\n' "$req" | ssh_as claude 'cd /work; envctl-run python3 /opt/spike/canary/server.py' 2>&1)
verdict=$(printf '%s\n' "$out" | timeout 30 "$PODMAN" exec -i -u agent "$WS" python3 -I -c '
import json, sys
r = {}
for line in sys.stdin:
    try: m = json.loads(line)
    except ValueError: continue
    r[m.get("id")] = m
try:
    init = r[1]["result"]["serverInfo"]["name"]
    rep = json.loads(r[2]["result"]["content"][0]["text"])
    ok = init == "envctl-canary" and rep["uid"] == 1000 and rep["cwd"] == "/work"
    print("ok uid=%s cwd=%s" % (rep["uid"], rep["cwd"]) if ok else "wrong: %r" % rep)
except Exception as e:
    print("no valid replies: %r" % e)
' 2>&1)
case "$verdict" in ok*) pass t4.canary_mcp "initialize and tools/call answered, $verdict" ;; *) fail t4.canary_mcp "$verdict; raw: $(printf '%s' "$out" | oneline | cut -c1-300)" ;; esac

[ "$FAILS" -eq 0 ]
