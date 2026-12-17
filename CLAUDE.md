# envctl

A sandbox for Claude Code: the agent runs in a container that sees only
chosen folders, reaches only allowed hosts, and cannot change its own
limits. Read [docs/architecture.md](docs/architecture.md) before any design
or code work. Its trust rules are not to be bent without the user's
explicit agreement.

## Who writes what

- **The main session plans, specifies, reviews and commits.** It writes
  prose: docs, README, CLAUDE.md, agent definitions, issue and PR
  templates. It never edits source, tests or build/CI config itself.
- **All source, tests and build/CI config are written by the `implementer`
  subagent** (Sonnet, `.claude/agents/implementer.md`). That covers `crates/`,
  `mod/`, `images/`, `spike/`, `test/`, every `Cargo.toml`,
  `rust-toolchain.toml`, `rustfmt.toml`, `deny.toml`, `.github/workflows/`,
  `.github/dependabot.yml`, Containerfiles and scripts.
- Give the implementer one task at a time, with the behaviour to build
  written as acceptance criteria and the cases that must be refused listed
  explicitly. Then check its report: the failing test output must come
  before the passing one. Re-run the checks yourself before accepting the
  work.

## Test-driven development, always

Red, green, refactor. A failing test that fails for the right reason, then
the least code that passes it, then a refactor with the tests still green.
Bug fixes start with a reproducing test. Never weaken or delete a test to
make it pass. Config with nothing to unit-test (CI, lints) is verified by
running the tools it configures.

## Checks

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check
```

`just check` runs all four. Dev-side commands (the spike, checks) are
recipes in the `justfile`; add one rather than a loose script.

## Code rules

- Rust, edition 2024; `unsafe` is forbidden workspace-wide. TypeScript only
  for the desktop mod.
- Fail closed, with an error that says what was refused and why.
- Unit tests never touch the network or a real container engine.
- Parse configuration strictly (`deny_unknown_fields`).
- Create a crate only when its first failing test needs it.

## Git and GitHub

- Never commit to `main`. Branch as `<type>/<short-description>`, open a PR,
  wait for CI, squash-merge.
- Conventional Commits for messages and PR titles (`feat(config): ...`).
- Ask the user before pushing, opening or merging a PR.
