#!/usr/bin/env bash
set -euo pipefail

portal_client_probe="${TFC_VM_PORTAL_CLIENT_PROBE:-$(dirname "${BASH_SOURCE[0]}")/portal-client-probe}"
service_name="${1:?usage: terminal-manager-vm-probe.sh BUS_NAME}"
runtime_directory="${XDG_RUNTIME_DIR:?XDG_RUNTIME_DIR is required for the private test runtime directory}"
config_directory="$HOME/.config/termfilechooser-rs"
chooser_directory="$HOME/bin"
selected_file="$HOME/selected # \$ file.txt"
save_target="$HOME/save # \$ file.txt"
first_directory="$HOME/multiple # \$ first directory"
second_directory="$HOME/multiple # \$ second directory"

mkdir -p "$runtime_directory" "$config_directory" "$chooser_directory"
chmod 700 "$runtime_directory"
printf 'selection fixture\n' > "$selected_file"
mkdir -p "$first_directory" "$second_directory"
rm -f "$save_target"

cat > "$chooser_directory/terminal-test" <<'SCRIPT'
#!/bin/sh
while [ "$#" -gt 0 ] && [ "$1" != "-e" ]; do
    shift
done
[ "$#" -gt 0 ] || exit 2
shift
printf '\n' | "$@" >> "$HOME/terminal-test.log" 2>&1
SCRIPT
cat > "$chooser_directory/portal-chooser" <<'SCRIPT'
#!/bin/sh
operation="$1"
start_directory="$2"
result_path="$3"
case "$operation" in
    open-file) selected_path="$TFC_VM_SELECTED_FILE" ;;
    open-directory|save-directory) selected_path="$TFC_VM_SELECTION_DIRECTORY" ;;
    open-multiple-directories)
        printf '%s\0%s\0' "$TFC_VM_FIRST_DIRECTORY" "$TFC_VM_SECOND_DIRECTORY" > "$result_path"
        exit 0
        ;;
    *) exit 2 ;;
esac
if [ -z "$start_directory" ]; then
    exit 2
fi
printf '%s\0' "$selected_path" > "$result_path"
SCRIPT
chmod 700 "$chooser_directory/terminal-test" "$chooser_directory/portal-chooser"

cat > "$config_directory/config.toml" <<CONFIG
schema_version = 1

[general]
request_start_timeout_ms = 10000
interaction_timeout_ms = 0

[session_channel]
ipc_timeout_ms = 5000

[placement]
default_location = "host"

[[execution_locations]]
id = "host"
launcher = ["$chooser_directory/terminal-test", "-title", "{title}", "-e", "{ui}", "--session-bootstrap", "{session_bootstrap}"]
title_format = "VM acceptance"

[[executors]]
id = "vm-portal-chooser"
display_name = "VM portal chooser"
sort_order = 10
command = ["$chooser_directory/portal-chooser", "{operation}", "{start_directory}", "{result_file}"]

[chooser]
initial_directory = "home"

[[routes]]
operation = "open-file"
executors = ["vm-portal-chooser"]

[[routes]]
operation = "open-multiple-files"
executors = ["vm-portal-chooser"]

[[routes]]
operation = "open-directory"
executors = ["vm-portal-chooser"]

[[routes]]
operation = "open-multiple-directories"
executors = ["vm-portal-chooser"]

[[routes]]
operation = "save-directory"
executors = ["vm-portal-chooser"]
CONFIG

export PATH="$chooser_directory:$PATH"
export TFC_VM_SELECTED_FILE="$selected_file"
export TFC_VM_SELECTION_DIRECTORY="$HOME"
export TFC_VM_FIRST_DIRECTORY="$first_directory"
export TFC_VM_SECOND_DIRECTORY="$second_directory"
export TFC_VM_SAVE_TARGET="$save_target"

if [[ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ]]; then
    exec dbus-run-session -- "$0" "$service_name"
fi

cleanup_service() {
    local owner_reply owner pid_reply service_pid
    owner_reply="$(dbus-send --session --print-reply --dest=org.freedesktop.DBus \
        /org/freedesktop/DBus org.freedesktop.DBus.GetNameOwner string:"$service_name" 2>/dev/null)" || return 0
    owner="$(printf '%s\n' "$owner_reply" | awk -F '"' '/string/ { print $2; exit }')"
    pid_reply="$(dbus-send --session --print-reply --dest=org.freedesktop.DBus \
        /org/freedesktop/DBus org.freedesktop.DBus.GetConnectionUnixProcessID string:"$owner" 2>/dev/null)" || return 0
    service_pid="$(printf '%s\n' "$pid_reply" | awk '$1 == "uint32" { print $2; exit }')"
    if [[ "$service_pid" =~ ^[0-9]+$ ]]; then
        kill -TERM "$service_pid" 2>/dev/null || true
    fi
}
trap cleanup_service EXIT

if ! "$portal_client_probe"; then
    cat "$HOME/terminal-test.log" >&2
    exit 1
fi
if [[ -e "$save_target" ]]; then
    printf '%s\n' 'SaveFile unexpectedly created its target' >&2
    exit 1
fi
session_root="$runtime_directory/termfilechooser-rs"
if [[ -n "$(find "$session_root" -mindepth 1 -maxdepth 1 -type d -print -quit 2>/dev/null)" ]]; then
    printf '%s\n' 'request session directory was not cleaned up after portal responses' >&2
    exit 1
fi

owner_reply="$(dbus-send --session --print-reply --dest=org.freedesktop.DBus \
    /org/freedesktop/DBus org.freedesktop.DBus.GetNameOwner string:"$service_name")"
owner="$(printf '%s\n' "$owner_reply" | awk -F '"' '/string/ { print $2; exit }')"
pid_reply="$(dbus-send --session --print-reply --dest=org.freedesktop.DBus \
    /org/freedesktop/DBus org.freedesktop.DBus.GetConnectionUnixProcessID string:"$owner")"
service_pid="$(printf '%s\n' "$pid_reply" | awk '$1 == "uint32" { print $2; exit }')"
[[ "$owner" =~ ^:[0-9]+\.[0-9]+$ && "$service_pid" =~ ^[0-9]+$ ]]
printf '%s\n' 'NixOS portal acceptance passed: generic chooser returned OpenFile and SaveFile URIs and request sessions were cleaned'
kill -TERM "$service_pid"
