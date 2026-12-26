#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if ! command -v nix-build >/dev/null; then
    printf '%s\n' 'Manager VM acceptance needs nix-build' >&2
    exit 1
fi

if ! command -v npins >/dev/null; then
    if ! command -v nix-shell >/dev/null; then
        printf '%s\n' 'Manager VM acceptance needs npins (or nix-shell)' >&2
        exit 1
    fi
    exec nix-shell "$repo_root/nix/acceptance-shell.nix" --run \
        "'$repo_root/scripts/check-manager-vm.sh'"
fi

npins verify nixpkgs
nix-build "$repo_root/nix/manager-vm-test.nix" --no-out-link
printf '%s\n' 'NixOS QEMU real-manager acceptance passed'
