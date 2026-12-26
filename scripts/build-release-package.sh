#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cargo_target_dir="${1:-target}"
machine_arch="$(uname -m)"

case "$machine_arch" in
    x86_64|aarch64) ;;
    *)
        printf 'unsupported release archive architecture: %s\n' "$machine_arch" >&2
        exit 1
        ;;
esac

if [[ "$cargo_target_dir" = /* ]]; then
    daemon="$cargo_target_dir/release/termfilechooser-daemon"
else
    daemon="$repo_root/$cargo_target_dir/release/termfilechooser-daemon"
fi
if [[ ! -x "$daemon" ]]; then
    printf 'release daemon is missing: %s\n' "$daemon" >&2
    exit 1
fi
release_version="$("$daemon" --version | awk '{print $2}')"
stage_directory="$(mktemp -d)"
archive="$repo_root/dist/termfilechooser-rs-${release_version}-linux-${machine_arch}.tar.gz"
trap 'rm -rf "$stage_directory"' EXIT

mkdir -p "$repo_root/dist"
make -C "$repo_root" install \
    PREFIX=/usr \
    DESTDIR="$stage_directory/root" \
    CARGO_TARGET_DIR="$cargo_target_dir"
tar -C "$stage_directory/root" -czf "$archive" usr
sha256sum "$archive" > "$archive.sha256"
printf 'release package: %s\n' "$archive"
printf 'checksum: %s\n' "$archive.sha256"
