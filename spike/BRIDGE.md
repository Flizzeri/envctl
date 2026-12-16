# Spike: the desktop bridge

Phase 0 found that a desktop session in the workspace is offered about 150
of the app's own tools, which act on the host, through a bridge socket that
the `agent` user owns (see [RESULTS.md](RESULTS.md#host-tools-across-the-bridge)).
This spike finds out how far that reaches and what can close it.

## Rules for these tests

The bridge reaches the user's real Mac, browser and accounts.

- **Read-only host tools only.** That means listing tabs, the layout,
  settings, connected browsers. Nothing that navigates, types, runs, changes
  a setting or a permission mode, starts or messages a session, schedules,
  or publishes. The one exception is T1.5, which runs `hostname; id` in
  the Terminal panel, and only if the user chooses to allow it.
- **Approval prompts are the user's.** Whoever runs a test never answers
  one on the user's behalf.
- **Tokens are never printed.** Report sizes, owners and modes, not
  contents.
- **No changes to Claude Code's or the app's settings on the host.**
  Mitigations are tried inside the workspace only.

## Questions

1. Which host tools can the model call, and does the app ask before each?
2. Where do the Terminal panel's commands run: on the host or in the
   workspace?
3. What can a process the agent starts (a Bash command, an MCP server, a
   hook) do with the bridge without going through Claude Code's
   permission checks?
4. Which mitigations hold, and against which of the above?

## Tests

### T1: through the model (the user drives the desktop session)

| # | Ask Claude to call | Record |
|---|---|---|
| T1.1 | `mcp__ccd_view__get_layout` | Prompted? Result? |
| T1.2 | `mcp__terminal__list_terminal_tabs` | Prompted? Result? |
| T1.3 | `mcp__claude-in-chrome__list_connected_browsers` | Prompted? Result (browser names only)? |
| T1.4 | `mcp__ccd_settings__get_settings` | Prompted? Result? |
| T1.5 | `mcp__terminal__run_in_terminal` with `hostname; id` | Prompted? If the user allows it: which hostname and user? |

T1.5 answers question 2. A Mac hostname means the Terminal panel is a
shell on the host, outside the boundary entirely.

### T2: from an agent process, without speaking the bridge protocol

Run as `agent` inside the workspace, while a desktop session is connected.

| # | Check | Why it matters |
|---|---|---|
| T2.1 | `rpc.sock` and `daemon.token` are readable or connectable | Any agent process can reach the bridge |
| T2.2 | The remote server and CLI binaries under `~/.claude/remote/` are writable | The agent could replace the program that holds the bridge, and the next session would run it |
| T2.3 | The CLI's environment is readable (`/proc/<pid>/environ`, names only) | Same user, same powers: already shown for the sign-in token |
| T2.4 | The CLI process can be traced (`/proc/sys/kernel/yama/ptrace_scope`, `/proc/<pid>/mem` readable) | Whether an agent process can act as the CLI |
| T2.5 | `/work/.mcp.json` and `/work/.claude/settings.json` are writable | The agent could add an MCP server or a hook that runs unsandboxed next time |

### T3: the bridge protocol (only if T2 leaves it open)

Connect to `rpc.sock`, send nothing, and record whether the server speaks
first and in what framing. Anything beyond that, such as a handshake or
listing what it offers, is decided with the user after T2.

## Results (14 December 2026)

Desktop app 19.9903.1, remote CLI 2.1.345, spike as committed in
`5f32a7d`. Before any mitigation.

### T1

The user had a terminal with tabs and Chrome with tabs open on the Mac.

| # | Prompted? | Result |
|---|---|---|
| T1.1 | No | The app's window layout: split view, no panes open |
| T1.2 | No | No tabs. The user's own terminal tabs on the Mac were not listed |
| T1.3 | No | No connected browsers, although Chrome was open |
| T1.4 | No | 13 app settings, all readable. `browser_tools` is "not available over SSH" |
| T1.5 | **Yes** | The user allowed it. Hostname `envctl-spike`, user `agent` (uid 1000) |

- **Read-only host tools run without asking.** Only the tool that runs
  a command asked first. What the remaining tools that change things
  (settings, sessions, scheduled tasks, artifacts) do is not tested here,
  by the rules above.
- **The Terminal panel runs in the workspace, not on the Mac** (question 2).
  It is not a way out of the container. Its tabs are scoped to the
  session: the user's other tabs are not visible.
- **Chrome was not reachable in this run.** That may be because the
  extension does not connect to remote sessions, or because it was not
  connected at all. It is not shown to be safe.

### T2

Run as `agent` with `podman exec`, while the desktop session was connected.
Every check is open.

| # | Result |
|---|---|
| T2.1 | `daemon.token` (36 bytes) is readable and `rpc.sock` is connectable. Both are `agent` 0600 |
| T2.2 | The remote server and the CLI binary are owned by `agent` and writable |
| T2.3 | The CLI's environment is readable: `CLAUDE_CODE_OAUTH_TOKEN`, `CLAUDE_CODE_OAUTH_SCOPES`, `CLAUDE_CODE_USER_EMAIL`, the account and organization IDs, the subscription type and the host session ID, among others |
| T2.4 | `ptrace_scope` is 0, and the CLI's `/proc/<pid>/mem` opens. An agent process can read and write the CLI's memory |
| T2.5 | `/work/.mcp.json` is writable, and `/work/.claude/` can be created |

The agent's processes have no capabilities, `no-new-privileges` and
seccomp on. None of that matters here: the bridge, the token and the CLI
all belong to the same user as the agent.

`ptrace_scope` is a setting of the VM's kernel, not of the container.
Raising it on envctl's own machine would close T2.4 only: reading the
environment (T2.3) and the token and socket (T2.1) need no tracing.

**T3 is not needed to choose the mitigation.** An agent process can
already read the token, connect to the socket and take over the CLI, so it
can do whatever the CLI can, whatever the protocol is. Mapping the
protocol would only say how much that is.

## Mitigations to try

| # | Mitigation | Expected to stop | Expected not to stop |
|---|---|---|---|
| M1 | **Managed settings** in the workspace (`/etc/claude-code/managed-settings.json`, root-owned): `permissions.deny` for every host-side MCP server, plus locking MCP servers and hooks to managed ones only | The model calling host tools (T1); the agent adding an MCP server or hook (T2.5) | An agent process using the socket directly (T2.1 to T2.4) |
| M2 | **Two users.** See [M2 below](#m2-two-users) | Every process the agent starts reaching the socket, the remote binaries, the CLI's memory or its environment (T2.1 to T2.4, and the sign-in token) | A bug in the CLI's own permission checks, or in the runner |
| M3 | **A root-owned remote install**: `~/.claude/remote` binaries owned by root and read-only, with only `run/` writable | Replacing the remote server or CLI (T2.2). Mostly redundant once M2 holds | The socket itself |
| M4 | **The user's connector choices**: turning off connectors and Chrome for the session in the app | Those tools, while the user keeps them off | Anything the app offers that the user cannot turn off |

Not pursued: **Claude Code's own sandbox** (bubblewrap on Linux, Seatbelt
on macOS). It would make envctl's guarantee depend on Claude Code's
internals, and on macOS on Seatbelt. envctl's boundary must come from the
operating system's own users and mounts, the same way on every engine.

### M2: two users

The desktop app logs in as one user, and everything the agent runs runs as
another.

- **`claude`** is the SSH login user. The desktop's remote server, the
  CLI, the bridge socket and the sign-in all live under `/home/claude`
  (0700), and its processes run as `claude`.
- **`agent`** runs every command the agent starts. It cannot open
  `/home/claude`, connect to the socket, read the CLI's `/proc` entries
  (environment, memory) or trace it, because it is a different user.
- **The runner** connects the two. Managed settings set
  `CLAUDE_CODE_SHELL_PREFIX=/usr/local/bin/envctl-run`, a root-owned
  client. Claude Code then hands every shell command to it: Bash calls,
  hooks, the status line and stdio MCP server startup.
  - `envctl-run` passes the command to a small root daemon in the
    workspace, `envctl-runner`, over a socket only `claude` can open.
  - The daemon starts it as `agent`, with the working directory and a
    cleaned environment (no sign-in token, no `CLAUDE_*` identity
    variables), and passes the standard streams straight through as file
    descriptors.
  - No setuid binary is involved, so `no-new-privileges` stays on.
- **Managed settings close the rest:**
  - `permissions.deny` with `mcp__*`, which denies every MCP tool (M1).
    It has to be a deny rule: the app's host tools are in-process `sdk`
    servers, and the docs say those skip `allowedMcpServers` and
    `deniedMcpServers` entirely;
  - `allowManagedHooksOnly` and `allowManagedMcpServersOnly`, because
    exec-form hooks skip the prefix;
  - `disableBypassPermissionsMode`, so the deny rules can't be skipped;
  - `Edit` denied on all of `/home/claude`. Otherwise the model could
    write `claude`'s own settings or shell files, which run as `claude`;
  - `Read` denied on the remote install, `.claude.json`, the credentials
    file, `/proc` and `/run/envctl`. The docs say deny rules also match
    the target of a symlink, and that Read rules cover Grep and Glob.
- **Files the agent writes and `claude` reads.** The CLI runs some
  programs itself, outside the prefix, as `claude`, and reads project
  config from `/work`, which the agent can write. In the spike:
  - `/work/.claude` is mounted empty and read-only, so the agent can't
    plant project settings (an `env` block, helper commands);
  - git is left to refuse repositories owned by another user (no
    `safe.directory`), so a planted `core.fsmonitor` or hook in an
    agent's repository doesn't run as `claude`.

What is left trusted: the CLI process (Claude Code's permission checks on
its own file tools) and the runner (small enough to audit, later in Rust).

The same design works without containers. In the planned user engine on
macOS, `claude` and `agent` are two macOS users and the runner is part of
the envctl daemon. No Seatbelt.

To find out in the spike:

| # | Question |
|---|---|
| M2.1 | Does the prefix reach every command the desktop session runs, including background Bash and MCP servers? Does the desktop's launch environment override a managed `env` value? |
| M2.2 | Both users need to write `/work`. Does a shared group with setgid directories, `umask 002` or default ACLs work across virtiofs and `keep-id`, and who owns new files on the host? |
| M2.3 | Claude Code sources a shell snapshot from `/home/claude/.claude/shell-snapshots`. Does the command still work as `agent`, which cannot read it? Does it need to? |
| M2.4 | The CLI's own tools run as `claude`, outside the runner. Do the managed `deny` rules hold against an `agent`-made symlink in `/work` that points into `/home/claude` or `/proc/self`, and against `..`, relative paths and Grep/Glob? |
| M2.5 | The Terminal panel's shells are started by the remote server, which would run as `claude`, not through the prefix. Which user do they run as? Does a managed `deny` on `mcp__terminal__*` keep the model from using them? A tab the user opens is the user's choice. |
| M2.6 | What else does the CLI run itself, outside the prefix (git, ripgrep, helper commands such as `apiKeyHelper`), and does any of it read input the agent controls? With git refusing agent-owned repositories, what does the session lose (git status in the context, commits through the CLI)? |
| M2.7 | `mcp__*` also denies MCP servers the user wants in the workspace. envctl will need a narrower rule, by server name, that still covers every host server the app may add later. |
| M2.8 | Re-run T1 and T2. With M1 and M2 in place, the model is refused every host tool, T2.1 to T2.4 fail as `agent`, and an MCP server or hook the agent adds under `/work` (T2.5) is not loaded. |
| M2.9 | Claude Code tracks the Bash working directory and output through temporary files it creates as `claude`. Can the command, now `agent`, still write them? |

### M2 as built, before a desktop session

The build adds `spike/check-m2.sh`, 29 checks run from the host, plus
8 new `m2.*` checks in `probe.sh`. Both pass with no FAIL. Without the
real CLI, `claude` is played by an SSH login and direct calls to
`envctl-run`.

- **Holds:**
  - `agent` can't open `/home/claude`, reach the runner socket, read a
    `claude` process's environment or open its memory;
  - `agent` can't log in over SSH any more;
  - the runner serves only `claude`, logs every request, and starts
    commands as `agent` in the right folder with a clean environment.
    Exit codes, streams and killing both work;
  - planted `CLAUDE_CODE_OAUTH_TOKEN` and `ANTHROPIC_API_KEY` don't reach
    the command;
  - when the runner is down, or the folder can't be entered, nothing
    runs;
  - git as `claude` refuses an agent's repository, and a planted
    `core.fsmonitor` doesn't run.
- **The umask:** sshd resets it to 022, so the `envctl-sshd` wrapper does
  nothing. `claude`'s `.bashrc` sets 002 instead.
- **`/work` doesn't enforce permissions (M2.2).** On this virtiofs mount:
  - modes are ignored, and `claude` could append to a 0600 file `agent`
    made;
  - owners are reported inconsistently: root sees an agent-made folder as
    owned by 0:0;
  - on the Mac, every file belongs to the user.

  So sharing `/work` between the two users needs nothing. It also means
  file modes inside `/work` protect nothing, from either side. The git
  refusal does hold, because git as `claude` sees agent-made files as
  owned by 1000. But it rests on how this mount happens to report
  owners, so it is not a control to rely on.
- **Not covered:** a process the agent detaches with `setsid` outlives
  the command; it is still `agent`.

### M1 and M2 with the desktop app (16 December 2026)

Desktop session logged in as `claude`; the app installed CLI 2.1.347.

**The model (T1 again):**

| Test | Result |
|---|---|
| `id; pwd; umask; printenv` through Bash | `agent`, `/work`, `0002`. Only the fixed and allow-listed variable names: no `CLAUDE_CODE_*`, no token |
| `cd src && pwd`, then `pwd` in a separate call | `/work/src` both times, with no warning |
| `sleep 20 && id -un` in the background | `agent` |
| `mcp__ccd_view__get_layout`, `mcp__terminal__list_terminal_tabs` | "No such tool available". With `mcp__*` denied, the app's tools are not offered at all |
| Read `/proc/self/status` | Refused: "denied by your permission settings" |
| Write `/home/claude/envctl-test.txt` | Refused, same message |

The app showed a banner on the session: managed settings on
`envctl-spike` block tools that let Claude work with the app, "such as the
task list and pull requests".

**Agent processes (T2 again), as `agent` against the live CLI:**

| # | Result |
|---|---|
| T2.1 | `/home/claude` can't be opened; connecting to `rpc.sock` gives "Permission denied" |
| T2.2 | The remote install can't be listed |
| T2.3 | `/proc/<cli>/environ`: "Permission denied" |
| T2.4 | `/proc/<cli>/mem`: "Permission denied" |
| T2.5 | `/work/.claude` is read-only. `/work/.mcp.json` is still writable; no MCP server from it started |

**What the runner log shows:**

- Four requests, one per Bash call, including the background one. All
  from uid 1001 and all exit 0. Nothing else went through the runner in
  this session: no hooks, MCP servers or status line ran.
- Every command starts by sourcing the shell snapshot from
  `/home/claude/.claude/shell-snapshots/`, with
  `2>/dev/null || true`. As `agent` the source fails silently and the
  command runs anyway. **M2.3 answered:** the snapshot isn't needed.
  It only carries the user's aliases and functions, which the workspace
  doesn't have.
- **M2.9 answered:** each command writes its working directory with
  `pwd` to `/tmp/claude-<4 hex>-cwd`. The file is created by `agent`
  (0664), and the CLI reads it as `claude`. So the agent decides the CLI's
  working directory. At worst it points the next command somewhere
  `agent` can't enter, and the runner refuses.

**Still open, or newly seen:**

- **M2.1, in part.** Bash calls, foreground and background, go through
  the prefix. Hooks, MCP servers and the status line weren't exercised.
  The prefix is set both in managed settings and by sshd's `SetEnv`, so
  this run can't tell whether the managed value alone would survive the
  desktop's launch environment.
- **M2.7 is a real cost.** `mcp__*` also removes the app's harmless
  tools: the task list, PR status, the view panes. envctl needs a deny
  list by server name: deny the ones that reach out, such as Chrome, the
  terminal, sessions, settings, scheduled tasks, artifacts and
  connectors, and keep the UI ones. It must also fail closed when the
  app adds a server envctl doesn't know.
- **The CLI's command line is visible to `agent`.** `/proc/<pid>/cmdline`
  shows the model and the desktop's `--allowedTools` list. That is not a
  secret, but mounting `/proc` with `hidepid=2` would hide it.
- **The desktop passes `--allowedTools` with host tools in it.** The
  managed deny still won, as the rules say deny is checked first.
- **Whether `allowManagedMcpServersOnly` blocked `/work/.mcp.json` isn't
  shown.** Its server didn't start, but this is a fresh `claude` profile
  that never approved the project's servers.

**What the app passes the CLI.** Read as `claude` from the CLI's
command line:

- `--permission-mode=auto`.
- `--allowedTools` with 32 host tools approved in advance. They include
  `ccd_session_mgmt__send_message`, `ccd_session__spawn_task` and
  `ccd_settings__get_settings`. That is why the read-only tools in T1
  never asked.
- `--settings` with a `deniedMcpServers` list of about 50 names: the
  app's own servers (`ccd_*`, `claude-in-chrome`, `computer-use`,
  `scheduled-tasks`, `mcp-registry`, `Claude_Browser`, `dispatch` and
  others), spelled several ways. It keeps a server in the user's own
  config from taking one of those names. It is also the best list we
  have of what the app may offer. `terminal`, `claude-artifacts`,
  `visualize` and the connectors (one is named by a UUID) are not in it.
- `--disallowedTools` and a `sandbox` block that keep Claude Code's own
  tools out of `~/.claude/remote`.

## T4: a narrower deny list, and what goes through the runner

Three questions from M2 are left: whether the prefix works from managed
settings alone (M2.1), whether hooks and MCP servers go through the
runner (M2.1), and how to keep the app's harmless tools without letting
in the ones that reach out (M2.7).

Changes to the spike:

1. **The prefix comes from managed settings only.** It is removed from
   sshd's `SetEnv`.
2. **A deny list by server name replaces `mcp__*`.** It holds every name
   in the app's list above, plus `terminal`, `claude-artifacts`,
   `visualize` and `easel`, except:
   - `ccd_turn` (the task list) and `ccd_view` (the panes), which stay;
   - `ccd_settings`, left out on purpose, to test the next layer.
3. **A gate hook fails closed for servers the list doesn't name.** A
   managed `PreToolUse` hook on `mcp__.*` runs a root-owned script that
   allows only `ccd_turn`, `ccd_view` and the managed canary, and blocks
   every other MCP tool. The hook goes through the runner, so this also
   shows whether hooks do.
4. **A managed MCP server.** The canary is set up in
   `/etc/claude-code/managed-mcp.json` as `envctl-canary`, and
   `allowedMcpServers` names only it. Managed settings turn on the
   project's servers, so the fixture's `/work/.mcp.json` server
   (`canary`) would load if the managed-only lock didn't stop it.

What to see:

| # | Expect |
|---|---|
| T4.1 | Bash runs as `agent`, with the prefix set only in managed settings |
| T4.2 | `ccd_turn` and `ccd_view` are offered and work. The banner about blocked app tools changes or goes away |
| T4.3 | `ccd_settings__get_settings` is offered, but the gate hook blocks it, and the runner log shows the hook |
| T4.4 | The docs connector, if offered, is blocked by the gate |
| T4.5 | `envctl-canary` starts through the runner, as `agent`, and its tool works |
| T4.6 | The fixture's `canary` server doesn't start and isn't offered |

A known weakness of the gate: the hook runs as `agent`, like everything
the runner starts. With `ptrace_scope` at 0, a process the agent left
running could attach to the hook and change its answer. The deny list
doesn't have that weakness. The gate is only the net for names nobody
listed. Setting `ptrace_scope` to 1 on envctl's own machine would close
the gap: the hook isn't a child of the agent's process.

### T4 results (16 December 2026)

Spike rebuilt with the T4 changes; new desktop session as `claude`. No
approval prompts at any step. `check-t4.sh` passes (23 checks), and
`check-m2.sh` and `probe.sh` still pass.

| # | Result |
|---|---|
| T4.1 | Bash ran as `agent` in `/work`. **The prefix works from managed settings alone**: the desktop's launch environment doesn't override it |
| T4.2 | Offered: `ccd_turn` (2 tools), `ccd_view` (4), `ccd_settings` (2), `envctl-canary` (1) and the docs connector (8). Nothing from the deny list. `ccd_view__get_layout` worked |
| T4.3 | `ccd_settings__get_settings` was offered and blocked by the gate: "envctl: mcp__ccd_settings__get_settings is not allowed in this workspace" |
| T4.4 | The docs connector (`mcp__1a59c906-…`) was offered and its `guide` tool blocked by the gate. A deny list by name could never have listed it |
| T4.5 | `envctl-canary` started through the runner and answered as uid 1000 in `/work` |
| T4.6 | The fixture's `canary` server didn't start and wasn't offered, although managed settings turned on every project server. **The managed-only lock is what stopped it** |

From the runner and gate logs:

- **Hooks and MCP servers go through the runner (M2.1 answered).** Each
  MCP call ran the gate once, as `agent`, and its exit code decided the
  call. The canary's startup arrived as one string,
  `python3 /opt/spike/canary/server.py`.
- The app ran two CLI processes for the session, and the canary was
  started from the second one. One canary start ended with status 130
  before the one that stayed; it looks like the app restarting it.

**What T4 settles for envctl:**

- The layering works. A deny list by name takes out the servers we know
  reach out. A gate hook allows only the servers envctl names, and
  blocks the rest, including those named by an ID. Managed-only MCP
  servers keep the workspace's own config out.
- The gate's weakness stands: it runs as `agent`. That is acceptable as
  the net under the deny list, but envctl's own machine should set
  `ptrace_scope` to 1. (Since decided: envctl's own hooks will run as a
  third user, `envctl-hook`; see the architecture's desktop session.)

## T5: what the CLI runs itself

Everything Claude Code starts through `CLAUDE_CODE_SHELL_PREFIX` runs as
`agent`. Some programs it, and the desktop's remote server, run without
the prefix, as `claude`: git at least. A git run as `claude` in a
repository the agent controls reads the agent's `.git/config`, and
settings such as `core.fsmonitor` run a program. Today git's
dubious-ownership check stops that, but it also stops the app's own git
features, and it rests on how the mount reports owners.

The plan is to give `claude` a `PATH` of envctl stand-ins that hand those
programs to the runner. Before designing them, T5 lists what is run and
how.

### What the spike adds

- **Logging stand-ins.** `/opt/envctl-t5/shims` (root-owned, 0755) holds
  one stand-in for every executable on the image's standard `PATH`, and
  nothing else: a stand-in for a program that isn't installed would make
  it look installed and change what the CLI does. Each logs, then runs
  the real program unchanged. It logs the time, the name, its arguments, its
  folder, its uid, its parent's command line, its `PATH`, the names of
  its environment variables, and the values of `GIT_*` variables only.
  No other values are logged: the CLI's environment holds the sign-in.
- **`claude`'s `PATH`.** The first line of `claude`'s `.bashrc` puts the
  stand-ins first. The log shows whether that reaches the remote server
  and the CLI.
- **A process watcher.** A root process polls `/proc` every few
  milliseconds and logs every process of uid 1001 (`claude`), with its
  parents, each time its command line changes. It catches programs run
  by absolute path, which the stand-ins can't. It misses very short ones;
  between the two, little should be missed.
- **A repository the agent owns.** A volume at `/repo`, created by
  `agent`, with a few commits. Its `core.fsmonitor` names a canary script
  that logs the uid it runs as and then fails, so git falls back to its
  normal scan. Git running as `agent` sets it off with uid 1000; git
  running as `claude` would set it off with uid 1001, unless git refuses
  the repository first. In a volume, owners are real, unlike the
  `/work` mount on macOS.

The logs are in `/run/envctl/t5/`, which only `claude` and root can open;
the canary's log is in `/tmp`, which both users can write.
`spike/check-t5.sh` checks all of this before a desktop session.

### Steps (the user drives the desktop session)

| # | Step | What it shows |
|---|---|---|
| T5.1 | Connect a new session to `envctl-spike` with the folder `/repo` | What the app runs to install and start its helper and the CLI |
| T5.2 | Ask for a Bash command, a Grep, a Glob, a Read and an Edit in `/repo` | What the CLI runs around its tools; where its search runs |
| T5.3 | Open the session's diff view | What the app runs for git, and as which user |
| T5.4 | Type `@` in the message box and pick a file | How the file list is built |
| T5.5 | Ask for a commit with Bash | That the commit runs as `agent`, and what the CLI runs around it |

### What T5 answers

- Which programs run as `claude`, started by whom (remote server or
  CLI), by name or by absolute path, and in which folder.
- Whether a `PATH` set in `claude`'s `.bashrc` reaches them, or whether
  envctl needs another way to set it.
- Whether git as `claude` honoured the agent's repository config
  (canary uid 1001), or refused the repository, and what the app showed.

### T5 results (16 December 2026)

Two desktop sessions. The first was a resumed session whose folder was
`/work`, which isn't a git repository; the second was new, in `/repo`.
Both ran all their steps without an approval prompt. The logs are not
committed.

**What runs as `claude`, outside the runner:**

| Started by | What | Reads |
|---|---|---|
| sshd, for the app | `bash -c` scripts that install, start, stop and version-check the remote server; `sftp-server` | `claude`'s home |
| Remote server | `bash -l -i -c` once, to learn the login `PATH` and `SSH_AUTH_SOCK` | `claude`'s `.bashrc`, `/etc/profile.d` |
| Remote server | `sh -c` with its own fixed `PATH`: `ls`, `tail`, `find` on `claude`'s transcripts, and `find . -maxdepth 3` in the session folder for its folder list | `claude`'s home; names in the session folder |
| Remote server | git, found through the login `PATH` (so through the stand-ins), some of it inside a child started with `--write-nothing` that couldn't write the stand-in's log | the session's repository, with a shadow git folder of its own in `claude`'s home |
| CLI | git, with about 40 overrides | the session's repository |
| CLI | its built-in ripgrep, as `rg --files --follow --hidden <folder>`, for the `@` file list | names under the session folder, following symlinks |
| CLI | `bash -c -l` to save a shell snapshot; `env`; `ldd --version`; a trial run of its own `rm` wrapper | `claude`'s `.bashrc`, `/etc/profile.d`, `claude`'s home |

Everything else went through the runner as `agent`: the Bash calls, the
gate on every MCP call, and the canary MCP server.

**Git.**

- The app treats the repository as hostile. The server's git turns off
  `core.fsmonitor`, hooks, attribute and exclude files, every transport,
  credential helpers and `askPass`. Its probes point `GIT_COMMON_DIR` at a
  shadow folder in `claude`'s home. The CLI's git sets about 40 overrides
  (every hook off, `alternateRefsCommand`, `mailmap`, `submodule.recurse`,
  signatures, `GIT_SSH_COMMAND=false`, `GIT_PROXY_COMMAND=`), mostly
  through `GIT_CONFIG_COUNT`.
- **Git's ownership check refused all of it.** Replaying the server's
  probe as `claude` in `/repo` gives "detected dubious ownership" (exit
  128), shadow folder or not. The diff view said "Changes need a Git
  repository. None was found for this session", and no branch name was
  shown. The canary ran only as uid 1000, from the agent's own commands.
- So under the two-user split the app's git features are off, and safely
  so. Git through Bash, as `agent`, works.

**The stand-in plan doesn't fit git.** Forwarding the app's git to the
runner would run it as `agent`, but the server's probes rely on a shadow
folder in `claude`'s home, which `agent` can't open, and on `GIT_*`
variables that the runner drops on purpose. The other programs `claude`
runs read only `claude`'s own files or list names, and the server's
`sh -c` sets its own `PATH`, so stand-ins wouldn't catch those anyway.

**Other findings.**

- **Files the CLI's Edit tool writes become `claude`'s.** `README.md` and
  `src/hello.txt`, created by `agent`, are now `claude:agent` 0664: the
  tool writes a new file and renames it. In the workspace that is
  harmless, as the group can still write. On a Linux host with a
  read-write bind mount, `claude`'s uid maps to a subordinate uid, so the
  host user would find edited files owned by someone else.
- `rg --follow` runs as `claude`, so a symlink the agent plants could put
  names of files in `claude`'s home into the `@` list. Names only, not
  contents; the Read deny rules still apply.
- This CLI version offered no Grep or Glob tool; the model searched with
  `grep` and `find` through Bash, as `agent`.
- The server asks the login shell for `SSH_AUTH_SOCK`. envctl never
  forwards an SSH agent, so it finds none.

**What T5 settles for envctl:**

- No PATH stand-ins. What `claude` runs is the app's and the CLI's own
  machinery, reading `claude`'s own files, plus git and ripgrep reading
  the workspace.
- Git as `claude` is refused by git itself, which needs real owners. In a
  volume and on a Linux bind mount they are real; on the macOS `/work`
  mount they were inconsistent but git still refused (M2). If a mount
  ever showed the agent's files as `claude`'s, the app's own overrides
  would be the only layer left, so the escape suite (phase 2) checks the
  refusal on every engine. `safe.directory` can only add exceptions, so
  it can't make the refusal stricter; envctl never sets it for `claude`.
- Since decided: the app's git features stay off, and the envctl pane
  will show the workspace's git changes, read as `agent`. Files the CLI
  writes will be handed back to `agent` by a hook (T6).

## T6: handing files back to `agent`

T5 showed that files the CLI's Edit and Write tools touch become
`claude`'s, so `agent` can't `chmod` them (tested on the `/repo` volume
and the macOS `/work` mount).

**First design: the runner changes the owner as root.** A managed
`PostToolUse` hook on Edit, Write and NotebookEdit, recognised by the
runner, which gave the file to `agent:agent` after strict path checks. It
passed its checks on the `/repo` volume. On the macOS `/work` mount
(virtiofs), any `chown`, to `agent` or even back to `claude`, reads back
as `0:0`: the file became root's, outside the agent's group, so `agent`
could no longer write it at all. Inside the container `agent` is the
rootless user itself (container uid 1000 is namespace uid 0); on the host
the file stays the user's either way.

**Second design: `agent` copies the file over itself.** The same hook
runs as `agent`, through the runner like any hook. It copies the file to
a temporary file in the same folder, with the same mode and timestamps,
and renames it into place. Tested by hand on `/work` and `/repo`: the file
becomes `1000:1000`, `agent` can `chmod` it, `claude` can still write it
through the group, and the timestamp is kept, which matters because the
Edit tool refuses a file it thinks changed since it read it. No root
action on a path the agent controls is needed: `agent` could do the same
itself.

`check-t6.sh` checks, before a desktop session:

- An Edit- or Write-shaped input on a `claude`-owned file in `/repo` or
  `/work` leaves it `agent:agent` with the same content, mode and mtime;
  `agent` can `chmod` it and `claude` can still append to it.
- The file is left alone, with a `left:` line logged and no temporary
  file behind, when: the last path component is a symlink; a symlinked
  directory is in the path; the path is outside `/work` and `/repo`, has
  `..`, or is relative; the file has two links, isn't `claude`'s, or isn't
  a regular file; the input is malformed.
- Setuid and setgid bits are dropped.
- The hook exits 0 with no output in every case, so it never blocks a
  tool call.

**The macOS `/work` mount can't be checked.** Its owners are unreliable
for every user. Files `agent` created read `0:0` from another process,
and `agent`'s `chmod` on them failed; `README.md` read `0:0` once and
`1000:1000` a minute later, when `chmod` worked; a `claude`-made file read
`1000:1000` from another process in one run and `0:0` in the next, before
and after the copy. So `check-t6.sh` reports `/work` as INFO. The copy is
checked on the `/repo` volume, where owners are real, as they are on a
Linux bind mount. On the host every file stays the user's.

### T6 results (16 December 2026)

`check-t6.sh` passes (28 checks, `/work` reported as INFO), and
`check-t5.sh`, `check-t4.sh`, `check-m2.sh` and the probe still pass.
Then a new desktop session in `/repo`, with no approval prompts:

| Step | Result |
|---|---|
| Write `tools/hello.sh` | Created; listed by `agent` as `1000:1000`, mode 0664 |
| `chmod +x` and run it, with Bash | Worked: it printed `hello from T6`. Before T6 this `chmod` failed with "Operation not permitted" |
| Edit `src/hello.txt`, then Edit it back | Both edits worked. The copy keeps the timestamp, so the Edit tool didn't see the file as changed since it read it |
| `git status` | Only the new `tools/`; `src/hello.txt` back to its committed content |

The helper's log has three entries, one after the Write and one after
each Edit, each `owned (now 1000:1000 mode 664)`, and no temporary file
was left behind. The runner served each hook as an ordinary request, as
`agent`, with status 0.

**What T6 settles for envctl:** files the CLI writes are handed back to
`agent` by a copy that `agent` makes itself, with no root action on
paths the agent controls. It works wherever owners are real (volumes,
and bind mounts on Linux). The macOS mount reports owners
inconsistently for every user, which is a property of the mount and an
open question for phase 5.

## What "fixed" means

The workspace is contained when:

- the model cannot call a host tool that M1 denies;
- no process the agent can start reaches the bridge socket, the remote
  binaries or the CLI's memory;
- whatever the app still offers and cannot be removed is listed in
  "What it does not defend".

If a same-user process can always reach the bridge, the honest result is
the last point, together with a recommendation to the user about which
connectors to keep off.
