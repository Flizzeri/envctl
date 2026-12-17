# envctl: architecture

> **Status: design.** This document describes what envctl is meant to be.
> Most of it is not built yet; the roadmap at the end says in what order it
> will be. Decisions still open are listed under
> [Open questions](#open-questions).

## Purpose

envctl lets you use Claude Code from the Claude desktop app while the agent
runs inside a sandbox. The sandbox sees only the folders you choose, reaches
only the hosts you allow, and cannot change its own limits. You configure it
from a pane in the desktop app, and approve the agent's requests for new
tools or hosts with a click.

## Problem

Claude Code's permission rules and its built-in sandbox check individual
tool calls. A file that is readable at all can still be reached another way:
a script, a symbolic link, a build tool, a test that prints it. Usually this
is not malice: it is an agent trying hard to finish a request it can't do
without the file. A boundary that holds has to be enforced below the agent,
by the operating system, and has to be stated clearly enough that the agent
does not try to work around it.

## Approach

- **Claude Code runs in a container.** Its tools, hooks and MCP servers run
  inside the boundary. The desktop app connects to it with its built-in SSH
  remote sessions.
- **The desktop's helper and the agent are different users.** The app's
  helper, which holds a bridge back to the host, runs as one user; every
  command the agent runs, as another. Managed settings decide which of the
  app's host-side tools the session gets. See
  [The desktop session](#the-desktop-session).
- **No port is opened.** The SSH host entry's `ProxyCommand` runs
  `<engine> exec -i <container> sshd -i`, so sshd serves one connection over
  a pipe and nothing listens, on the host or in the container.
- **Secrets are absent, not forbidden.** Folders and files that are not
  mounted cannot be read. Hidden paths are replaced by a note, and `.env`
  files can be shown redacted.
- **Egress is a property of the network.** The container sits on an
  internal network with no route out. Its only exit is a proxy that forwards
  HTTPS to allow-listed host names.
- **The control plane stays on the host.** A daemon applies configuration;
  the GUI is a mod in a local desktop session. Approvals are buttons, never
  a model.

## Architecture

```
HOST (trusted)                              CONTAINERS (untrusted)
┌───────────────────────────────┐           ┌──────────────────────────────────┐
│ envctl daemon + CLI           │◄─request──│ envctl-request (MCP tool)        │
│  control socket (0600)        │  pipe     │ claude: Desktop's helper + CLI   │
│ Claude Desktop                │           │ agent: commands, hooks, MCP      │
│  mod pane: config, plan,      │           │ mounts: rw · ro · volume ·       │
│  approvals                    │           │ hidden (note) · redacted .env    │
│ env files, keys, known_hosts  │           └───────────────┬──────────────────┘
└──────────────┬────────────────┘                           │ internal network only
               │ SSH via ProxyCommand                       ▼
               │ "<engine> exec -i ws sshd -i"  ┌──────────────────────────────────┐
               └───────────────────────────────►│ egress proxy: CONNECT only,      │──► allowed hosts
                 (no port anywhere)             │ allow-list, no IPs, no private   │
                                                └──────────────────────────────────┘
```

| Component | Runs on | Role |
|---|---|---|
| `envctl` daemon and CLI | host | Turns environment files into running containers: images, networks, proxy, SSH identity. Holds the approval queue and audit log. |
| Desktop mod | host, local desktop session | Config editor, plan of each change with its cost, approval queue, start, stop, rebuild, and the workspace's git changes. |
| Workspace container | container | Claude Code and the desktop's helper (installed by the app, run as `claude`), the agent's tools (run as `agent`), the mounts. sshd in inetd mode only. |
| `envctl-runner` | workspace, as root | Starts every command Claude Code spawns as `agent`, and envctl's own hooks as `envctl-hook`, for `claude` only. See [The desktop session](#the-desktop-session). |
| Egress proxy | its own container | HTTPS (CONNECT) to allow-listed names only. Refuses IP literals and private, loopback and link-local addresses; dials the address it checked. No TLS interception. |
| `envctl-request` | workspace | MCP tool through which the agent asks for a toolchain, a package or a host. Requests reach the daemon through `envctl-request-relay`, which the daemon starts with `<engine> exec -i`. |

### Trust rules

1. Anything that creates containers, changes mounts or opens network access
   runs on the host, outside the agent's reach.
2. The model never approves. Approvals are button clicks; request text is
   never passed to a model on the host.
3. The control socket (full power) never enters a container. A
   container's only channel to the daemon is a request relay that the
   daemon itself starts with `<engine> exec -i`, the same pattern as SSH,
   so nothing is mounted on any engine, including Podman's VM on macOS.
   Mounts are never requestable.
4. Nothing of the host's identity crosses: no SSH agent forwarding, no
   container engine socket, no credential folders, no envctl state.
5. Egress is enforced by the network; proxy settings inside the container
   are a convenience only.
6. Nothing the agent runs shares a user with the desktop's helper or with
   the envctl hooks that decide which tools the session may call. The
   helper holds the bridge to the host and the Claude sign-in; the agent's
   processes can't reach either.

### Mounts

| Mode | What the workspace sees |
|---|---|
| `rw` / `ro` | A host path, read-write or read-only. |
| `volume` | Workspace-only storage, never on the host. |
| `hidden` | A read-only note in place of the path, saying it is hidden on purpose and to ask the user. |
| `redacted` | A dotenv file with real variable names and replaced values, except those listed in `show`. Fails closed. |

The workspace also receives root-owned managed instructions
(`/etc/claude-code/CLAUDE.md`) describing its boundary, and managed
settings (see [The desktop session](#the-desktop-session)).

### Mount validation

Validation protects envctl's guarantees and catches accidents; it does not
overrule a deliberate choice. Every host path is resolved (symbolic links
followed) before it is checked, `plan` shows the resolved path, and the
checks run again at `apply`, so what was approved is what gets mounted.

| Tier | Paths | Rule |
|---|---|---|
| Refused | Container engine sockets, envctl's own state, configuration and control socket, the host root and system paths | Always. Mounting these would let the agent change its own limits, and envctl could no longer say what the boundary is. |
| Opt-in | Credential folders: `~/.ssh`, `~/.aws`, `~/.kube`, `~/.gnupg` and the like, or any mount that contains one | Only with `sensitive = true` on that mount, shown prominently in `plan`. Without it, validation fails and says how to allow it. |
| Allowed | Everything else | |

```toml
{ host = "~/.ssh", at = "/home/agent/.ssh", mode = "ro", sensitive = true }
```

[Validation](validation.md) specifies the tiers' paths, where mounts may
go in the container, nesting, and what `apply` checks again.

`hidden` and `redacted` remove a path from the working tree, not from git
history. When the mounted repository's history contains such a path,
`plan` warns, names the path, and says how to purge it; the managed
instructions tell the agent that a hidden path's history is off-limits
too. It warns rather than refuses: hiding `.git` would break git for the
agent.

### Egress

Every rule names a host; the proxy resolves it itself, refuses private,
loopback and link-local addresses, and dials the address it checked.

| Rule | Meaning |
|---|---|
| `"example.com"` | HTTPS: CONNECT to port 443 only. |
| `"example.com:22"` | Any TCP protocol to that port, through a CONNECT tunnel. No wildcard ports. |
| `"http://example.com"` | Plain HTTP through the proxy as a forward proxy, for that host only. The host in the request URL must match the `Host` header. Downloads have no integrity protection, and `plan` says so. |

A rule allows an address, reached through a name. It does not limit what
is said to that address. Through a tunnel or a forwarded connection to an
allowed host, the agent can ask for any other site that the same address
serves: a CDN or a shared host answers for many names (domain fronting).
The proxy checks the name in a plain-HTTP request against its `Host`
header, but it forwards one connection per request without parsing the
body, so the same connection can carry a second request that names
another site. Closing this gap would need TLS interception, which is not
planned; see [Read-only HTTPS](#considered-not-planned). Allow hosts that
share an address with sites you do not trust only knowing this.

Clients that do not read proxy settings are configured by envctl: a managed
`/etc/ssh/ssh_config` sets `ProxyCommand envctl-connect %h %p`, where
`envctl-connect` is a small static binary that opens a CONNECT tunnel; git,
apt and the proxy environment variables are set the same way. Anything else
simply fails, which is the intended result.

### The desktop session

When the desktop app connects, it installs a helper in the workspace: a
remote server, the Claude Code CLI, and a socket that bridges back to the
app. Through that bridge the session is offered the app's own tools, about
150 of them, which act on the host: the user's Chrome, other sessions,
settings, scheduled tasks, artifacts, connectors. The CLI also receives
the Claude sign-in in its environment. If the agent's processes ran as the
helper's user, any of them could read the sign-in, connect to the socket,
or take over the CLI's memory, and the boundary would end at the
bridge ([spike](../spike/BRIDGE.md)).

envctl keeps the two apart with users, not a sandbox inside the
container, so the same design works on every engine and on macOS without
Seatbelt:

- **`claude`** is the SSH login user. The helper, the CLI, the socket and
  the sign-in live in its home, which only it can open.
- **`agent`** runs everything the agent starts. Its processes can't open
  `claude`'s home or socket, and can't read or trace `claude`'s
  processes. On Podman, `/proc` is mounted with `hidepid=2`, so they
  don't see them at all.
- **`envctl-runner`** joins them. Managed settings set Claude Code's
  `CLAUDE_CODE_SHELL_PREFIX` to a root-owned client, so every shell
  command Claude Code spawns, Bash calls, hooks and MCP server startup
  alike, is handed to a small root daemon in the workspace. The daemon
  serves only `claude`, checked by the socket's peer credentials. It
  starts the command as `agent`, in the same folder, with a clean
  environment and the caller's standard streams. Exit codes and signals
  pass through. If the runner can't run a command as `agent`, nothing
  runs.
- **`envctl-hook`** runs envctl's hooks that make a decision, such as the
  MCP gate below. The runner recognises them by their exact root-owned
  path. A hook that only does what `agent` could do itself runs as
  `agent`. A hook run
  as `agent` could be traced and have its answer changed by a process the
  agent left behind; one run as a third user can't, whatever the host's
  `ptrace_scope`.

Root-owned managed settings (`/etc/claude-code/managed-settings.json`)
close the rest. Nothing in user or project settings overrides them:

| Setting | Why |
|---|---|
| `env.CLAUDE_CODE_SHELL_PREFIX` | Every command goes through the runner |
| A deny rule for each of the app's servers that reaches out (Chrome, terminal, sessions, settings, scheduled tasks, artifacts, connectors, the registry, and others) | The model can't call them; the app stops offering them |
| A `PreToolUse` gate on every MCP tool that allows only the tools envctl names, each by its full name | Fails closed for anything the deny list doesn't name: connectors named by an ID, new servers, and new tools on a server envctl allows |
| A `PostToolUse` hook on Edit, Write and NotebookEdit that has `agent` copy the file over itself | Files the CLI writes stay the agent's (see below) |
| `allowManagedMcpServersOnly` and `allowManagedHooksOnly` | The workspace's own config can't add an MCP server or a hook |
| Deny `Edit` in `claude`'s home, and `Read` on the helper's install, `/proc` and the runner | Claude Code's own file tools run as `claude`, outside the runner |
| `disableBypassPermissionsMode` | None of the above can be skipped |

The app's harmless tools stay: the task list (`update_plan`, `wrap_up`)
and the view panes. Which tools are harmless is envctl's list, not the
app's. It names each tool, so a new app version gets nothing new until
an envctl release adds it. At each connection envctl also compares the
server names the app passes its CLI with its own list and says when there
are new ones; that is a notice, not a control. The deny list by name
stays as a second layer, and keeps the blocked tools out of the session's
tool list.

The project's `.claude/` folder is mounted read-only in the workspace,
because project settings are read by the CLI as `claude`. They are
edited from the host. Telling the CLI to ignore project settings instead
would lose them entirely.

Some programs still run as `claude`, outside the runner: the app's
install and start scripts, a login shell started once by the app and
once by the CLI, `ls` and `find` on the session's own transcripts, the
CLI's built-in ripgrep listing file names, and git
([T5](../spike/BRIDGE.md#t5-results-16-december-2026)). Apart from git
and ripgrep they read only `claude`'s own files. Git run as `claude` in
the agent's repository is refused by git's own ownership check, so the
repository's config never runs as `claude`; the app and the CLI also
switch off hooks, `fsmonitor`, transports and credential helpers on
every call.

**The app's git features are off on purpose.** Because git refuses the
agent's repository when run as `claude`, the app's diff view, its branch
name, the git status the CLI adds to the model's context, and subagents
in their own worktree don't work in a workspace. Git works through the
agent's Bash, and the managed instructions say to use it. Turning the
app's features back on would mean either letting `claude`'s git read
config the agent controls, and trusting the app's overrides to cover
every driver that config and a `.gitattributes` file can switch on, or
running the app's git as `agent`, which its shadow folder in `claude`'s
home and its environment don't allow. The workspace's git changes will
be shown in the envctl pane instead (phase 4): the daemon runs git in the
workspace as `agent` and shows its output as text, so a hostile
repository's config only ever runs as `agent`. envctl never runs git on
the host in a mounted repository.

**Files the CLI writes are handed back to `agent`.** Claude Code's Edit,
Write and NotebookEdit tools run as `claude` and replace a file rather
than write into it, so a file they touch becomes `claude`'s. `agent` can
still write it (same group) but not `chmod` it, so a script written with
Write can't be made executable from Bash. On a Linux host with a
read-write bind mount, `claude`'s uid also maps to a subordinate uid, so
the user would find edited files owned by someone else; on macOS the host
sees them as the user's. Changing the owner as root would need root
to act on paths the agent controls, and on the macOS mount any `chown`
reads back as root, which leaves the file worse off
([T6](../spike/BRIDGE.md#t6-handing-files-back-to-agent)). Instead, a managed `PostToolUse` hook on those tools runs as `agent`, like
any hook, and copies the file over itself: a new file with the same
content, mode and timestamps, renamed into place. The file is then
`agent`'s wherever the mount reports owners faithfully (volumes, and bind
mounts on Linux), and `claude` can still write it through the group. The hook does nothing `agent` couldn't do itself, so
no tricks with links or paths gain anything. It acts only on a regular
file owned by `claude`, with one link, inside a writable workspace mount
and reached without symlinks; it drops setuid and setgid bits, and
leaves the file alone if it changed during the copy. It never blocks the
tool call.

The CLI learns each command's working directory from a temporary file the
command writes, so the agent can point its next command at another
folder. That is accepted: the runner still starts it as `agent`, and
refuses a folder `agent` can't enter.

On macOS with the planned user engine (phase 6), `claude` and `agent` are
two macOS users and the runner is part of the envctl daemon.

### Changes and their cost

`envctl plan` sorts every change: **live** (allow-list, toolchains: no
interruption), **restart** (mounts: the container is recreated), **rebuild**
(apt packages, base image, a new desktop app version).

### What it does not defend

Exfiltration through allowed hosts; the app tools envctl lets through (the
task list and the view panes) and Terminal panel tabs the user opens, which
run as `claude`; Claude Code's own permission checks on its file tools,
which run as `claude` and are limited only by the managed deny rules; on
Docker, which can't hide processes, the command lines of `claude`'s
processes;
files written to `rw` mounts that you later run on the host, including
a repository's git config and hooks, which git on the host obeys; kernel or
container runtime escapes (reduced by rootless Podman and optional gVisor;
on macOS, envctl's own Podman machine mounts only the environments' host
paths, so an escape into the VM does not reach the whole home folder).

## Configuration

One TOML file per environment, parsed strictly (unknown keys are errors)
and validated as described in [Mount validation](#mount-validation):

```toml
envctl = 1
name = "myproject"
engine = "podman"
mounts = [
  { host = "~/code/myproject", at = "/work", mode = "rw" },
  { at = "/work/secrets", mode = "hidden" },
  { at = "/work/.env", mode = "redacted", show = ["PORT"] },
]
toolchains = ["node@22"]

[network]
allow = ["api.anthropic.com", "registry.npmjs.org"]

[ssh]
kex = "pq-only"
```

## Technology

- **Rust** for the CLI, daemon, proxy and request tool; static musl
  binaries, and a `FROM scratch` proxy image. **TypeScript** for the mod.
- **Rootless Podman** by default, Docker supported, driven through their
  command lines; gVisor optional.
- **OpenSSH** with hybrid post-quantum key exchange (ML-KEM, sntrup761);
  per-environment keys, pinned host key.
- **Ubuntu 26.04** base image (OpenSSH 10.2).

## Repository

Planned layout. A crate is created when its first failing test is written,
not before.

| Path | Contents |
|---|---|
| `crates/envctl` | CLI: `validate`, `plan`, `apply`, `up`, `down`, `status` (see [The envctl command line](cli.md)); planned modules, each documenting its job and rules |
| `crates/envctl-config` | Environment file format, validation, redaction, workspace notes |
| `crates/envctl-egress` | Allow-list policy and proxy library |
| `crates/egress-proxy` | Proxy binary |
| `crates/envctl-request` | MCP request tool (stub) |
| `images/` | Workspace base image and proxy image |
| `spike/` | Phase 0: disposable environment, probe, MCP canary, results template |
| `examples/` | Example environment file |
| `docs/` | Architecture, configuration reference, roadmap |
| `mod/`, `test/escape/` | Plans for the desktop mod and the escape test suite |

## Roadmap

| Phase | Deliverable |
|---|---|
| 0 | Spike: a disposable environment proving that the desktop app connects through the `ProxyCommand` pipe and installs its helper, that the boundary holds against a probe, and that the desktop bridge can be kept from the agent. Done |
| 1 | CLI and daemon MVP: `plan`, `apply`, `up`, `down`, `status` on rootless Podman |
| 2 | Escape suite: scripted checks and an agent red-team run, in CI |
| 3 | Change requests and toolchains, approved without a restart |
| 4 | The desktop mod, including the workspace's git changes, read as `agent` |
| 5 | Breadth: Docker parity, macOS and Windows hosts, gVisor, packages |
| 6 | A user engine: a dedicated OS user per project, for native toolchains (macOS first) |

## Open questions

- **Owners on the macOS mount.** Podman's virtiofs mount on macOS
  reports a file's owner inconsistently: the same file reads as `agent`'s
  in one process and root's in another, whoever created it. When it
  reads as root's, `agent` can't `chmod` it, so a script can't be made
  executable, with or without the two users. On the host every file stays
  the user's. envctl's own Podman machine (phase 5) needs a mount that
  reports owners consistently, or a workspace copy of the folder kept in
  a volume and synced with the host.

## Considered, not planned

- **Transparent proxying.** Routing all container traffic through the
  proxy, so that tools that ignore proxy settings still work, needs
  `NET_ADMIN` in the proxy, picks destinations from SNI or the `Host`
  header, and breaks down for protocols that carry no host name (SSH)
  unless the proxy also runs DNS. Managed client configuration covers
  nearly every case for far less.
- **UDP.** The proxy resolves names, so DNS is not needed; QUIC and HTTP/3
  fall back to TCP.
- **Read-only HTTPS (GET and HEAD only).** Parked. A CONNECT tunnel hides
  the method, so the options are a GET-only fetch tool served by the proxy
  (no interception), or TLS interception per host with a per-environment CA
  whose key stays in the proxy container (never for hosts that carry the
  user's credentials). Either way, upgrades and request bodies are refused
  and URL and header sizes capped. Interception, if ever built, comes after
  the escape suite.
