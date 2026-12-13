## What and why

<!-- One or two sentences. Link the issue: "Closes #..." -->

## Tests

- [ ] Each behaviour change started with a failing test (a bug fix with a test that reproduces it)
- [ ] Tests that try to cross the boundary are included where the change touches it
- [ ] `cargo fmt`, `clippy -D warnings`, `cargo test` and `cargo deny check` pass locally

## Boundary

<!-- Does this change what an agent can read, reach or request, or any
trust rule in docs/architecture.md? Explain, or write "no change". -->
