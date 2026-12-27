#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

missing_tool=
for required_tool in cargo dbus-run-session dbus-send gdbus install make rg; do
    if ! command -v "$required_tool" >/dev/null; then
        missing_tool="$required_tool"
        break
    fi
done

if [[ -n "$missing_tool" ]]; then
    if ! command -v nix-shell >/dev/null; then
        printf 'deployment check needs %s (or nix-shell)\n' "$missing_tool" >&2
        exit 1
    fi
    exec nix-shell "$repo_root/nix/acceptance-shell.nix" --run \
        "TERMFILECHOOSER_DEPLOYMENT_SHELL=1 '$repo_root/scripts/check-deployment.sh'"
fi

if [[ "${TERMFILECHOOSER_DEPLOYMENT_SHELL:-}" != 1 ]] && ! command -v cargo >/dev/null; then
    printf '%s\n' 'deployment check needs cargo in PATH' >&2
    exit 1
fi

temporary_root="$(mktemp -d)"
trap 'rm -rf "$temporary_root"' EXIT
prefix="$temporary_root/prefix"
config_home="$temporary_root/config"
config_directory="$config_home/termfilechooser-rs"
runtime_directory="$temporary_root/runtime"
mkdir -p "$config_directory"
mkdir -m 700 "$runtime_directory"
cat > "$config_directory/config.toml" <<'CONFIG'
schema_version = 1

[placement]
default_location = "host"

[[execution_locations]]
id = "host"
launcher = ["xterm", "-e", "{ui}", "--session-bootstrap", "{session_bootstrap}"]
title_format = "Select a file"

[[executors]]
id = "deployment-probe"
display_name = "Deployment probe"
sort_order = 10
command = ["deployment-probe-chooser", "{result_file}"]

[[routes]]
operation = "open-file"
executors = ["deployment-probe"]
CONFIG

cd "$repo_root"
cargo build --workspace --release
cargo run --quiet -p termfilechooser-daemon -- --check-config data/config.toml.example
make install PREFIX="$prefix" INSTALL="$(command -v install)"

descriptor="$prefix/share/xdg-desktop-portal/portals/termfilechooser-rs.portal"
service="$prefix/share/dbus-1/services/org.freedesktop.impl.portal.desktop.termfilechooser_rs.service"
daemon="$prefix/bin/termfilechooser-daemon"
manpage="$prefix/share/man/man1/termfilechooser-daemon.1"
readme="$prefix/share/doc/termfilechooser-rs/README.md"
support_guide="$prefix/share/doc/termfilechooser-rs/support.md"
logging_guide="$prefix/share/doc/termfilechooser-rs/logging.md"
test -s "$descriptor"
test -s "$service"
test -s "$manpage"
test -s "$readme"
test -s "$support_guide"
test -s "$logging_guide"
test -x "$daemon"
rg -q '^DBusName=org\.freedesktop\.impl\.portal\.desktop\.termfilechooser_rs$' "$descriptor"
rg -q '^Interfaces=org\.freedesktop\.impl\.portal\.FileChooser$' "$descriptor"
rg -q "^Exec=$daemon$" "$service"
workspace_version="$(sed -n '/^\[workspace\.package\]/,/^\[/{ s/^version = "\([^"]*\)"$/\1/p; }' Cargo.toml | head -n 1)"
daemon_version="$("$daemon" --version)"
[[ "$daemon_version" == "termfilechooser-daemon $workspace_version" ]]

dbus_options=()
if [[ -n "${TERMFILECHOOSER_DBUS_SESSION_CONFIG:-}" ]]; then
    dbus_options+=(--config-file "$TERMFILECHOOSER_DBUS_SESSION_CONFIG")
fi

XDG_CONFIG_HOME="$config_home" \
    XDG_RUNTIME_DIR="$runtime_directory" \
    XDG_DATA_DIRS="$prefix/share${XDG_DATA_DIRS:+:$XDG_DATA_DIRS}" \
    dbus-run-session "${dbus_options[@]}" -- \
        "$repo_root/scripts/dbus-activation-probe.sh" \
        org.freedesktop.impl.portal.desktop.termfilechooser_rs

printf '%s\n' 'staging deployment acceptance passed'
