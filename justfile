set shell := ["bash", "-euo", "pipefail", "-c"]

# List the available recipes.
default:
    just --list

# Run the four project checks: fmt, clippy, test, deny.
check:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace
    @cargo deny --version >/dev/null 2>&1 || { echo "error: cargo-deny is not installed; install it with 'cargo install cargo-deny --locked' and re-run" >&2; exit 1; }
    cargo deny check

# Format all crates.
fmt:
    cargo fmt --all

# Bring the spike up; arguments are passed through to spike/up.sh.
spike-up *args:
    spike/up.sh {{args}}

# Bring the spike down; arguments such as --purge are passed through.
spike-down *args:
    spike/down.sh {{args}}

# Run the spike probe in the workspace, then the M2, T4, T5 and T6 checks.
spike-check:
    podman exec -u agent envctl-spike-ws /opt/spike/probe.sh
    spike/check-m2.sh
    spike/check-t4.sh
    spike/check-t5.sh
    spike/check-t6.sh
