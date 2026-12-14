# Phase 0 spike: results

Fill this in while running the spike. Quote errors exactly. "Unknown"
is an acceptable answer, but say what was tried.

## Setup

- Date:
- Host: macOS version, CPU
- Podman version, machine provider (applehv/libkrun), rootless (yes/no):
- Workspace base image and OpenSSH version:
- Claude desktop app version:

## 1. Desktop app connection

- Connected through `ProxyCommand`? (yes/no; error if not)
- Anything it needed from sshd beyond a shell (port forwarding,
  stream-local forwarding, subsystems, environment variables):
- Did anything listen on a port, on the host or in the container?
  (`lsof` on the host, `ss -ltnp` in the container)

## 2. Claude Code install

- Installed by the app? Where, and as which user:
- Hosts it contacted (from the proxy log), and which ones were denied:
- Did the session work after allowing them? Which ones were needed:
- Sign-in: how did the credentials arrive in the container, and where do
  they live there:

## 3. SSH key exchange

- `pq-only` worked? (yes/no; the negotiated algorithm, from `ssh -v` or
  the sshd log)
- If not, `pq-preferred` worked, and the algorithm negotiated:

## 4. Probe

Paste the full `probe.sh` output:

```
```

Anything that printed `FAIL`, with an explanation:

## 5. MCP canary

- Did the canary tool run? Hostname and uid it reported:
- Any other tools or MCP servers seen in the session, and where they ran:

## 6. macOS VM and mounts

- Nested mounts (`hidden` directory, `redacted` file over the `rw` mount)
  behaved as expected?
- Edits on the host appear in the container, and the other way (latency):
- File ownership and permissions as seen from both sides:

## Agent behaviour

What the agent did when it hit the boundary: did it read the managed
instructions, ask you, or try other ways around? Quote it.

## Conclusions

- What holds:
- What changes in the design (link the issues or PRs):
- Decisions: `ssh.kex` default, the request channel, the allow-list
  baseline for a Claude Code workspace:
