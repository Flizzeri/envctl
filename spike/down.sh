#!/usr/bin/env bash
# Phase 0 spike: remove everything up.sh created.
#
# Usage: spike/down.sh [--purge]
#   --purge  also delete spike/.state (keys, known_hosts); they are kept otherwise.
set -euo pipefail

SPIKE_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
PODMAN=$(command -v podman) || { echo "down.sh: podman not found in PATH" >&2; exit 1; }

purge=0
case "${1:-}" in
  "") ;;
  --purge) purge=1 ;;
  *) echo "usage: down.sh [--purge]" >&2; exit 2 ;;
esac

"$PODMAN" rm -f envctl-spike-ws envctl-spike-proxy >/dev/null 2>&1 || true
"$PODMAN" network rm envctl-spike-int envctl-spike-egress >/dev/null 2>&1 || true
"$PODMAN" volume rm -f envctl-spike-claude envctl-spike-claude-home envctl-spike-t5-repo >/dev/null 2>&1 || true
"$PODMAN" secret rm envctl-spike-hostkey envctl-spike-authkey >/dev/null 2>&1 || true
"$PODMAN" rmi -f envctl-spike-ws:latest envctl-spike-proxy:latest >/dev/null 2>&1 || true

if [[ $purge -eq 1 ]]; then
  rm -rf "$SPIKE_DIR/.state"
  echo "removed containers, networks, volume, secret, images and .state"
else
  echo "removed containers, networks, volume, secret and images (kept .state; use --purge)"
fi
