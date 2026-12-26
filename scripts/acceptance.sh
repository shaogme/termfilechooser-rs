#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if ! command -v cargo >/dev/null && [[ "${TERMFILECHOOSER_ACCEPTANCE_SHELL:-}" != 1 ]]; then
    exec nix-shell "$repo_root/nix/acceptance-shell.nix" --run \
        "TERMFILECHOOSER_ACCEPTANCE_SHELL=1 '$repo_root/scripts/acceptance.sh'"
fi

cd "$repo_root"
cargo fmt --all -- --check
cargo clippy --all-targets --all-features --workspace -- -D warnings
cargo test --workspace --all-targets --all-features
if command -v cargo-cop >/dev/null; then
    cargo cop --all-targets --all-features --workspace
fi
"$repo_root/scripts/manager-vm/test-wrappers.sh"
"$repo_root/scripts/check-deployment.sh"
"$repo_root/scripts/check-deployment-vm.sh"
"$repo_root/scripts/check-manager-vm.sh"
printf '%s\n' 'all deployment and real-manager acceptance checks passed'
