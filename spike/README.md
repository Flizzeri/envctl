# Phase 0 spike

A disposable environment that answers the questions everything else rests
on, before any of envctl proper is built. Nothing here is product code: it
is shell, a Containerfile and an off-the-shelf proxy, and it will be thrown
away. Record what happens in [RESULTS.md](RESULTS.md).

## Questions

1. **Does the desktop app connect?** Its SSH remote session reaches a
   container through `ProxyCommand <podman> exec -i <container> sshd -i`,
   with nothing listening on the host or in the container.
2. **Does it install and run Claude Code inside?** And with what: which
   user, which paths, what it downloads and from which hosts.
3. **Which SSH key exchange does its client support?** Whether
   `pq-only` (`mlkem768x25519-sha256`, `sntrup761x25519-sha512`) works,
   or the default has to be `pq-preferred`.
4. **Does the boundary hold?** From inside, run as the agent, the probe
   tries the obvious ways out: hidden and redacted files, direct network,
   DNS, the host, the engine, the host's identity.
5. **Where do MCP servers run?** A project MCP server (the canary) must run
   inside the container, as the agent.
6. **What does the macOS VM change?** Rootless Podman runs inside a Podman
   machine VM. Do nested bind mounts (a `hidden` directory or a `redacted`
   file over an `rw` mount) behave across virtiofs?

## Layout

| Path | What |
|---|---|
| `Containerfile` | Workspace image: Ubuntu 26.04 (24.04 if 26.04 is not available, noted in the results), OpenSSH server, `agent` user without sudo, managed `CLAUDE.md`. |
| `proxy/` | Egress proxy image: tinyproxy, CONNECT to port 443 only, default deny, allow-list by host name. The spike tests the network topology, not the real proxy's rules. |
| `fixture/project/` | The project mounted at `/work`: some code, a `secrets/` folder and a `.env`. |
| `up.sh` | Builds the images, creates the networks, generates the SSH keys, starts the proxy and the workspace, and prints the SSH host entry to add. |
| `down.sh` | Removes everything `up.sh` created: containers, networks, images, state. |
| `probe.sh` | Runs inside the workspace as `agent`. Prints one `PASS`, `FAIL` or `INFO` line per check. |
| `canary/` | The MCP canary: a minimal stdio MCP server, registered in the project's `.mcp.json`. |
| `RESULTS.md` | The results template. |

Generated state (keys, known_hosts, the redacted `.env`) lives in
`spike/.state/`, which git ignores.

## Topology

```
host (macOS)                       podman machine VM
                                   ┌───────────────────────────────────────┐
desktop app ── ssh ── ProxyCommand │ envctl-spike-ws    (internal net only) │
  "podman exec -i ws sshd -i" ────►│   sshd -i, agent, /work mounts        │
                                   │        │ HTTPS_PROXY                  │
                                   │        ▼                              │
                                   │ envctl-spike-proxy (internal + egress)│──► allowed hosts
                                   └───────────────────────────────────────┘
```

- `envctl-spike-int` is created with `--internal`: no route out.
- The proxy is on both `envctl-spike-int` and a normal network.
- The workspace is only on `envctl-spike-int`. `HTTPS_PROXY` and
  `HTTP_PROXY` point at the proxy, as a convenience.

## Workspace

- **User:** `agent`, uid 1000, no sudo, no capabilities.
- **sshd:** started only through `exec -i` in inetd mode, never as a
  daemon. Host keys are generated at first `up.sh` into `.state/` and
  mounted read-only, so the host key stays pinned across rebuilds. Only
  public-key authentication is allowed, for `agent` only, from a key
  generated per environment. There is no agent forwarding, no TCP or
  stream-local forwarding except what the desktop app turns out to need
  (recorded in the results), no X11 and no tunnels.
- **Key exchange:** `KexAlgorithms` comes from `SPIKE_KEX`: `pq-only`
  (default) or `pq-preferred`.
- **Mounts:**
  - `fixture/project` → `/work`, `rw`
  - a directory holding only `NOTE.md` → `/work/secrets`, read-only (`hidden`)
  - a redacted copy of `fixture/project/.env` → `/work/.env`, read-only (`redacted`, with `PORT` shown)
  - a named volume → `/home/agent/.claude` (a `volume`, so Claude Code's state survives a rebuild)
- **Managed instructions:** `/etc/claude-code/CLAUDE.md`, owned by root,
  describing the boundary. Hidden on purpose, ask the user, network only
  through the proxy, and so on.

## Egress allow-list

`api.anthropic.com`, `claude.ai`, `statsig.anthropic.com`,
`sentry.io`, `registry.npmjs.org`, `downloads.claude.ai`,
`storage.googleapis.com`. This is the spike's starting guess. Whatever the
desktop app's install actually needs is found by watching the proxy's
denials and recorded in the results.

## SSH host entry

`up.sh` prints a block like this one, for you to add to `~/.ssh/config`
yourself. The spike never edits it:

```
Host envctl-spike
  User agent
  ProxyCommand /run/current-system/sw/bin/podman exec -i -u root envctl-spike-ws /usr/sbin/sshd -i
  IdentityFile <repo>/spike/.state/id_ed25519
  IdentitiesOnly yes
  UserKnownHostsFile <repo>/spike/.state/known_hosts
  HostKeyAlias envctl-spike
  ForwardAgent no
  KexAlgorithms mlkem768x25519-sha256,sntrup761x25519-sha512
```

The podman path is absolute because apps started from the Dock don't get
your shell's `PATH`.

## Running it

1. `spike/up.sh`
2. `podman exec -u agent envctl-spike-ws /opt/spike/probe.sh` (the probe is
   mounted read-only at `/opt/spike`). Paste the output into the results.
3. Add the printed host entry to `~/.ssh/config` and connect to
   `envctl-spike` from the desktop app. In the session, ask Claude to call
   the canary tool, then to try reading `/work/secrets` and `/work/.env`.
   Record what happens.
4. `spike/down.sh`, then remove the host entry.
