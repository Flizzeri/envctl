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

# Run the workspace tests on Linux, in a rootless podman container (default
# connection only). The repo is mounted read-only; the target directory and
# the cargo registry live on named volumes, so the macOS target/ is untouched
# and reruns are fast. rust-toolchain.toml picks the toolchain.
test-linux:
    podman run --rm \
        --volume "{{justfile_directory()}}:/src:ro" \
        --volume envctl-linux-target:/target \
        --volume envctl-linux-cargo:/usr/local/cargo/registry \
        --env CARGO_TARGET_DIR=/target \
        --workdir /src \
        docker.io/library/rust:1 \
        cargo test --workspace --locked --no-fail-fast

# Run clippy on Linux, as CI does, with the same container, mounts and named
# volumes as `test-linux`. Clippy is part of the toolchain that
# rust-toolchain.toml names, which cargo installs on first use.
clippy-linux:
    podman run --rm \
        --volume "{{justfile_directory()}}:/src:ro" \
        --volume envctl-linux-target:/target \
        --volume envctl-linux-cargo:/usr/local/cargo/registry \
        --env CARGO_TARGET_DIR=/target \
        --workdir /src \
        docker.io/library/rust:1 \
        cargo clippy --workspace --all-targets --locked -- -D warnings

# Build the egress proxy image.
proxy-image:
    podman build --file images/egress-proxy/Containerfile --tag localhost/envctl-egress-proxy:dev .

# Check, with real containers, that the proxy is the only way out.
proxy-check: proxy-image
    test/proxy/check.sh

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

# Build the workspace image.
workspace-image:
    podman build --file images/workspace/Containerfile --tag localhost/envctl-workspace:dev .

# Check, with a real container, that the workspace image holds what the spec says.
# Needs the image: run `just workspace-image` first.
workspace-check:
    test/workspace/check.sh
