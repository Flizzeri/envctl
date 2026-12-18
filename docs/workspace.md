# The workspace

> **Status: implemented.** First run in a real environment on 2026-12-18,
> on rootless Podman on macOS.

The workspace is the container the agent works in. This document says
what its image holds, what envctl writes into it per environment, and what
the programs inside it do and refuse. The trust model behind it is in
[The desktop session](architecture.md#the-desktop-session). The phase 0
spike proved each piece ([spike/managed](../spike/managed),
[spike/BRIDGE.md](../spike/BRIDGE.md)). Phase 1 ports the spike's shell and
Python programs to Rust and keeps their behaviour, except where this
document says otherwise.

## Users

| User | uid | Primary group | Other groups | Home | Logs in |
|---|---|---|---|---|---|
| `agent` | 1000 | `agent` (1000) | none | `/home/agent`, `0700` | never |
| `claude` | 1001 | `agent` (1000) | `envctl-run` (1002) | `/home/claude`, `0700`, owned `claude:agent`, with `.claude` inside (`0700`, `claude:agent`) | by SSH, key only |
| `envctl-hook` | 1003 | `envctl-hook` (1003) | none | `/nonexistent`, shell `nologin` | never |

- Ubuntu's own `ubuntu` user (uid 1000) is removed to make room for
  `agent`.
- Every account has `*` as its password, so none can log in with one.
- No `sudo` is installed.
- `/home/claude/.claude` exists in the image so that the volume the engine
  mounts there takes its owner and mode from it.
- `claude`'s primary group is `agent`, so files the CLI creates belong to
  `agent`'s group, which `agent` can then write.
- Only `claude` is in `envctl-run`, the group that may open the runner's
  socket.
- With `--userns keep-id:uid=1000,gid=1000` ([engine](engine.md#the-workspace)),
  `agent` is the host user, so files the agent writes in a bind mount are
  the user's on the host.

## The image

`localhost/envctl-workspace:dev`, built by `just workspace-image` from
`images/workspace/Containerfile`. It has two stages:

1. **A Rust stage** builds the four programs below as static musl binaries
   from the `envctl-workspace` crate.
2. **The image itself**, from `docker.io/library/ubuntu:26.04`, with:
   - `openssh-server`, `ca-certificates`, `curl`, `git` and `procps`, and
     nothing else. Toolchains come in phase 3;
   - no SSH host keys. They come from a Podman secret
     ([engine](engine.md#ssh));
   - the users above;
   - the files below, all owned by root and not writable by anyone else.

| Path | Mode | What |
|---|---|---|
| `/usr/local/sbin/envctl-runner` | `0755` | The runner daemon |
| `/usr/local/bin/envctl-run` | `0755` | The runner's client |
| `/usr/local/libexec/envctl-mcp-gate` | `0755` | The MCP gate hook |
| `/usr/local/libexec/envctl-own-file` | `0755` | The hook that hands files back to `agent` |
| `/usr/local/sbin/envctl-sshd` | `0755` | Starts `sshd -i` for the SSH entry's `ProxyCommand` |
| `/etc/claude-code/managed-settings.json` | `0644` | Managed settings, below |
| `/etc/claude-code/managed-mcp.json` | `0644` | `{"mcpServers": {}}`: no MCP server in phase 1 |
| `/etc/profile.d/envctl-umask.sh` | `0644` | `umask 002` |

- **`envctl-sshd`** is a two-line script that runs `/usr/sbin/sshd -i`.
  It exists so the SSH entry in the user's `ssh_config` needn't change if
  the way sshd starts does.
- **The umask.** `claude`'s `.bashrc` sources `envctl-umask.sh` on its
  first line, before the guard for interactive shells. sshd resets the
  umask to `022` for its sessions, and bash started by sshd reads
  `.bashrc`, so this is where `002` is set. Files the CLI creates are then
  group-writable for `agent`.

## Files envctl writes per environment

These depend on the environment. `apply` writes them to
`<state>/<name>/workspace/`, and the engine layer mounts each one
read-only. They are rewritten, like the redacted copies, before every
start of the workspace.

| Mounted at | What |
|---|---|
| `/etc/ssh/sshd_config.d/00-envctl.conf` | sshd's settings, below |
| `/etc/claude-code/CLAUDE.md` | The managed instructions, below |
| `/etc/envctl/workspace.json` | `{"schema": 1, "writable": [...]}`: the `at` of every `rw` bind mount of a folder and every volume, for `envctl-own-file` |

### sshd's settings

```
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
KexAlgorithms <the environment's kex setting>
SetEnv HTTPS_PROXY=http://envctl-proxy:3128 HTTP_PROXY=http://envctl-proxy:3128 https_proxy=http://envctl-proxy:3128 http_proxy=http://envctl-proxy:3128 NO_PROXY=localhost,127.0.0.1 no_proxy=localhost,127.0.0.1
```

- Forwarding of every kind is off. The desktop app needed none in the spike.
- sshd sessions don't inherit the container's environment, so `SetEnv`
  gives `claude`'s sessions the proxy.

### The managed instructions

Generated from the applied environment, in plain sentences, so the agent
knows its limits and asks instead of searching:
- which folders are mounted, and whether each is read-only;
- each hidden path, saying it holds only a note on purpose;
- each redacted file, naming the variables that are shown;
- that the network reaches only the allowed hosts, listed, through the
  proxy, and that direct connections and DNS lookups are blocked on
  purpose;
- that git works through Bash, and that the app's own git features are
  off on purpose;
- that the limits can't be changed from inside, and that when something
  is missing (a file, a secret, a host, a tool) the agent stops and asks
  the user.

It names nothing from the host that the environment file doesn't already
name: no resolved paths, no state folder.

## Managed settings

As in the spike's
[managed-settings.json](../spike/managed/managed-settings.json), with
three changes:

- **No MCP server is allowed.** `allowedMcpServers` is empty, and the
  spike's canary is gone.
- **The gate names each tool.** It lets through only these, by full name:
  - `mcp__ccd_turn__update_plan`
  - `mcp__ccd_turn__wrap_up`
  - `mcp__ccd_view__show_pane`
  - `mcp__ccd_view__close_pane`
  - `mcp__ccd_view__get_layout`
  - `mcp__ccd_view__set_transcript_view`

  The spike allowed whole servers by prefix. The architecture asks for
  each tool by name, so a new tool on an allowed server gets nothing until
  an envctl release adds it.
- **The deny list** keeps every entry the spike had. It is kept in the
  repository as one file, used both to build the image and by the tests.

## The runner

`envctl-runner` is a root daemon. The engine layer starts it with
`podman exec -d -u root` after the workspace starts
([engine](engine.md#the-workspace)). It runs each command Claude Code
spawns as `agent`.

- **Socket:** `/run/envctl/runner.sock`, `root:envctl-run`, `0660`, in
  `/run/envctl` (`root:envctl-run`, `0750`).
- **Who may use it:** only uid 1001, `claude`, checked by the socket's
  peer credentials. Anyone else is refused before anything is read.
- **Log:** `/run/envctl/runner.log`, root, `0600`. One line per request:
  the time, the peer's uid, the user the command ran as, the command
  (cut at 500 bytes), the folder, and the exit status or the reason it
  was refused.

### A request

The client sends a 4-byte big-endian length, then that many bytes of JSON,
`{"argv": [...], "cwd": "...", "env": {...}}`. Its standard input, output
and error go with the first message, as three file descriptors.

The runner refuses, and runs nothing, when:
- the request isn't complete within 10 s;
- the length is over 1 MiB;
- there aren't exactly three file descriptors;
- the JSON is invalid or has other fields;
- `argv` is empty or not a list of strings;
- a string holds a NUL byte;
- `cwd` isn't absolute.

### Running it

- **As whom:**
  - `argv` that is exactly one string, equal to `/usr/local/libexec/envctl-mcp-gate`,
    runs that program directly as `envctl-hook`.
  - Everything else runs as `agent`, with no supplementary groups.
- **How:** one string is run with `/bin/bash -c`, several as a program
  and its arguments, found in `PATH`. This is how Claude Code calls
  `CLAUDE_CODE_SHELL_PREFIX`.
- **Where:** in `cwd`, entered as the user it runs as, never as root: the
  runner starts its own binary as that user, which enters the folder and
  then replaces itself with the command. That step refuses to run as
  root. A folder the user can't enter means nothing runs: the client gets
  `EXIT 126` and the line `envctl-run: refused: cannot enter <dir> as
  <user> (<why>)` on its standard error.
- **Process:** in a new process group, with umask `002` and the client's
  three streams.
- **Environment:** a fixed base, `PATH`, `HOME`, `USER`, `LOGNAME`,
  `SHELL` and `LANG=C.UTF-8`, for the user it runs as. Then the six proxy
  variables, taken from the runner's own environment, which the container
  set. Then only these names from the request: `TERM`, `COLORTERM`,
  `COLUMNS`, `LINES`, `NO_COLOR`, `FORCE_COLOR`, `CLAUDECODE`,
  `GIT_EDITOR`. Nothing else from the client passes, so no `CLAUDE_CODE_*`
  variable and no sign-in reaches the command.
- **If it can't start** as that user, nothing runs, and the client is
  told why the same way, with `EXIT 126`.

### While it runs

- **Signals:** the client may send lines `SIG <n>`. INT, TERM and HUP are
  passed to the command's process group; any other is ignored.
- **The client goes away:** the group gets TERM, then KILL 2 s later.
- **The command ends:** if the client left first, any process left in its
  group gets KILL.
- **Who sends signals:** root in the workspace has no `CAP_KILL`, so the
  runner signals as the user the command runs as.
- **The reply** is one line: `EXIT <n>`, with 128 plus the signal number
  when the command was killed by one, or `REFUSED <reason>`.

### The program

- Written in Rust, without `unsafe`. Commands are started with
  `std::process::Command` and its `uid`, `gid` and `process_group`, never
  with a raw `fork`. The runner sets its own umask to `002` once, at
  start, and creates its socket and log with explicit modes.
- One thread per connection, and at most 64 at once. Further connections
  are refused, with a reason.
- It refuses to start if `/run/envctl` exists with another owner or mode.
- **A socket already at `/run/envctl/runner.sock`:** the runner connects
  to it before anything else.
  - If the connection is accepted, another runner is listening. It refuses
    to start, with `envctl-runner: refused: a runner is already listening
    on /run/envctl/runner.sock`, and leaves that socket alone.
  - If the connection is refused, the socket is stale, and it is replaced.
  - Any other answer refuses to start, with the reason, because it can't
    tell which it is. So does a path there that isn't a socket.
- **`envctl-runner --probe`** tells whether a runner is listening. It
  connects to the socket, sends nothing and closes. It exits:
  - 0 if a runner accepted the connection;
  - 1 if none is listening: there's no socket, or the connection is
    refused;
  - 2 if it can't tell, with the reason on standard error.

  The runner refuses the probe's connection like any peer that isn't
  `claude`, and logs it. The engine runs the probe as root to decide
  whether to start the runner. The socket file alone proves nothing:
  `/run/envctl` is in the container's own filesystem, so the socket
  outlives a stopped container.

## The client

`envctl-run` is Claude Code's `CLAUDE_CODE_SHELL_PREFIX`.
- It sends its arguments, its working folder, the allowed variable names
  from its environment, and its three standard streams.
- It passes INT, TERM and HUP on as `SIG` lines.
- It exits with the command's status.
- It never runs anything itself. If the runner refuses or can't be
  reached, it prints `envctl-run: refused: <what> (<why>)` and exits 126.

## The MCP gate

`envctl-mcp-gate` is the `PreToolUse` hook for every tool whose name
starts with `mcp__`. It runs as `envctl-hook`.

- It reads the hook's JSON on standard input, at most 1 MiB, within 5 s.
- **Exit 0 allows** a name on the list above, or a name that doesn't start
  with `mcp__`, which isn't the gate's business.
  A name that starts with `mcp__` in any case, or after leading blanks,
  counts as an MCP name, so `MCP__x` is blocked rather than waved through.
- **Exit 2 blocks** everything else, with one line on standard error that
  the model sees. That includes input it can't read, that isn't JSON, or
  that has no string `tool_name`.
- It writes nothing anywhere else. The runner's log already records each
  call.

## Handing files back to `agent`

`envctl-own-file` is the `PostToolUse` hook for Edit, MultiEdit, Write and
NotebookEdit. It runs as `agent`, like any hook. It does what the spike's
[envctl-own-file](../spike/managed/envctl-own-file) does:
- It copies the file over itself, as `agent`, keeping its content, mode
  (without setuid and setgid) and times. `agent` then owns it.
- **It acts only on** a regular file:
  - owned by `claude`;
  - with one link;
  - inside a writable mount listed in `/etc/envctl/workspace.json`;
  - on that mount's filesystem;
  - reached without following any symbolic link.
- It leaves the file alone if the file changed during the copy.
- It always exits 0 and prints nothing to standard output, so it never
  blocks the tool call.

## Getting the mounts ready

After the workspace's first start, the engine layer prepares each volume
mount as root, once: while the volume's root is still owned by root, it
`chown`s it to `agent:agent`, and `agent` then sets it to `2775`. Root has
`CHOWN` but not `FOWNER`, which is why `agent` sets the mode.

**`rw` folder mounts.** `claude` must be able to create files at the top
of an `rw` folder mount, so that folder needs group write. On a bind
mount, that changes the folder's mode on the host too: the user's folder
becomes writable by the user's own group. `apply` does it once, for each
`rw` folder mount that lacks group write, and `plan` lists each one as a
change to the host, with its path, before it happens. envctl never
removes group write again, and changes no other mode on the host.

## Not in phase 1

- Toolchains, which come in phase 3;
- comparing the app's MCP server names with envctl's list at each
  connection, a notice the architecture plans;
- `ptrace_scope`, which belongs to envctl's own Podman machine, in phase 5.
