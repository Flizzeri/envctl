# Contributing to envctl

Thanks for helping. envctl is in its design phase, so the most useful
contributions right now are review of
[docs/architecture.md](docs/architecture.md), especially anything that
would let an agent get around the boundary, and work on the roadmap's
current phase.

For a vulnerability, follow [SECURITY.md](SECURITY.md) instead.

## Before you start

Open an issue (or comment on an existing one) before a large change, so the
design can be agreed before the code. Small fixes can go straight to a pull
request.

## Development

You need the Rust toolchain named in `rust-toolchain.toml` (rustup installs
it on first use) and [cargo-deny](https://github.com/EmbarkStudios/cargo-deny).
These are the checks CI runs; run them before pushing:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check
```

## Tests come first

Every change to behaviour starts with a test that fails for the right
reason, then the smallest code that makes it pass, then a refactor with the
tests still green. A bug fix starts with a test that reproduces the bug.
Reviewers will ask where the failing test came first if it isn't clear.

For a security boundary, the tests that matter most are the ones that try
to cross it: a path that should be refused, a host that should be blocked,
input that should fail closed. Write those as well as the ones that check
the happy path.

## Code rules

- No `unsafe` code (it is forbidden workspace-wide).
- Fail closed: when in doubt, refuse, and say why in the error.
- Unit tests do not touch the network or the real container engine.
- A crate is created when its first failing test needs it, not before.
- Keep the trust rules in the architecture document true. A change that
  bends one needs a design discussion first.

## Commits and pull requests

- Branch from `main` and name the branch `<type>/<short-description>`, for
  example `feat/mount-validation`.
- Write commit messages as
  [Conventional Commits](https://www.conventionalcommits.org/):
  `feat:`, `fix:`, `docs:`, `test:`, `refactor:`, `chore:`, `ci:`, with a
  scope where it helps (`feat(config): ...`).
- Keep pull requests small and about one thing. CI must pass, and they are
  squash-merged, so the PR title becomes the commit message on `main` and
  must follow the same convention.

## AI-assisted contributions

They are welcome under the same rules: you are responsible for every line,
the tests come first, and the PR description says what was generated.

## License

By contributing, you agree that your contributions are licensed under the
[Apache License 2.0](LICENSE), as described in its section 5.
