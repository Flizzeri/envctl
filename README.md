# envctl

Run Claude Code from the Claude desktop app with the agent inside a sandbox
it cannot talk its way out of. The sandbox sees only the folders you choose,
reaches only the hosts you allow, and cannot change its own limits.

> **Status: pre-alpha, design phase.** There is nothing to install yet. The
> design is in [docs/architecture.md](docs/architecture.md); the roadmap at
> its end says what comes first.

## Why

Permission rules check individual tool calls. A file the agent can read at
all can still be reached another way: a script, a symbolic link, a build
tool, a test that prints it. envctl puts the boundary below the agent,
where the operating system enforces it:

- **Claude Code runs in a container.** Every tool, hook and MCP server runs
  inside it. The desktop app connects through its SSH remote sessions,
  without opening a port anywhere.
- **Secrets are absent, not forbidden.** What is not mounted cannot be
  read. Hidden paths are replaced by a note, and `.env` files can be shown
  with their values redacted.
- **Egress is a property of the network.** The container has no route out
  except a proxy that allows only the hosts you list.
- **You approve, not a model.** The agent can ask for a new tool or host;
  the answer is a button you click.

## What it will look like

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
```

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). To report a vulnerability, follow
[SECURITY.md](SECURITY.md) and do not open a public issue.

## License

[Apache-2.0](LICENSE).
