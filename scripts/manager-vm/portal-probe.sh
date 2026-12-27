#!/usr/bin/env bash
set -euo pipefail

service_name="${1:?usage: manager-vm-portal-probe.sh BUS_NAME}"
portal_client_probe="${TFC_VM_PORTAL_CLIENT_PROBE:?TFC_VM_PORTAL_CLIENT_PROBE is required}"
wrapper_test="${TFC_VM_WRAPPER_TEST:?TFC_VM_WRAPPER_TEST is required}"
runtime_directory="${XDG_RUNTIME_DIR:?XDG_RUNTIME_DIR is required}"
chooser_directory="$HOME/bin"
config_directory="$HOME/.config/termfilechooser-rs"
fixture_root="$HOME/manager-vm-fixtures"
scenario_file="$HOME/.manager-vm-active-scenario"
marker_directory="$HOME/.manager-vm-markers"
transcript_directory="$HOME/.manager-vm-transcripts"
save_target="$fixture_root/save-start/save directory # \$/save target # \$.txt"
session_root="$runtime_directory/termfilechooser-rs"

mkdir -p "$runtime_directory" "$config_directory" "$fixture_root" "$chooser_directory" "$marker_directory" "$transcript_directory"
chmod 700 "$runtime_directory"
rm -rf -- "$fixture_root" "$marker_directory" "$transcript_directory"
mkdir -p \
    "$fixture_root/yazi-single" \
    "$fixture_root/ranger-single" \
    "$fixture_root/multiple" \
    "$fixture_root/open-directory/selected directory # \$" \
    "$fixture_root/save-start/save directory # \$"
mkdir -p \
    "$fixture_root/open-multiple-directories/first directory # \$" \
    "$fixture_root/open-multiple-directories/second directory # \$"
printf 'Yazi fixture\n' > "$fixture_root/yazi-single/chosen file # \$.txt"
printf 'ranger fixture\n' > "$fixture_root/ranger-single/chosen file # \$.txt"
printf 'first multiple fixture\n' > "$fixture_root/multiple/first file # \$.txt"
printf 'second multiple fixture\n' > "$fixture_root/multiple/second file # \$.txt"
printf 'directory fixture\n' > "$fixture_root/open-directory/selected directory # \$/inside.txt"
rm -f -- "$save_target"

cat > "$chooser_directory/multiple-directory" <<'SCRIPT'
#!/bin/sh
operation="$1"
start_directory="$2"
result_file="$3"
case "$operation" in
    open-directory)
        printf '%s\0' "$TFC_VM_FIRST_DIRECTORY" > "$result_file"
        ;;
    open-multiple-directories)
        printf '%s\0%s\0' "$TFC_VM_FIRST_DIRECTORY" "$TFC_VM_SECOND_DIRECTORY" > "$result_file"
        ;;
    *) exit 2 ;;
esac
if [ -z "$start_directory" ]; then
    exit 2
fi
if [ -n "${TFC_VM_SCENARIO_FILE:-}" ] && [ -r "$TFC_VM_SCENARIO_FILE" ]; then
    IFS= read -r scenario < "$TFC_VM_SCENARIO_FILE" || true
    mkdir -p "$TFC_VM_MARKER_DIR/$scenario"
    printf 'manager=multiple-directory\noperation=%s\nstart_directory=%s\n' \
        "$operation" "$start_directory" > "$TFC_VM_MARKER_DIR/$scenario/multiple-directory"
fi
SCRIPT
chmod 700 "$chooser_directory/multiple-directory"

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
launcher = ["${TFC_VM_TERMINAL_PTY}", "-title", "{title}", "-e", "{ui}", "--session-bootstrap", "{session_bootstrap}"]
title_format = "Manager VM acceptance"

[[executors]]
id = "yazi"
display_name = "Yazi"
sort_order = 10
command = ["${TFC_VM_YAZI_WRAPPER}", "{operation}", "{start_directory}", "{result_file}"]

[[executors]]
id = "ranger"
display_name = "ranger"
sort_order = 20
command = ["${TFC_VM_RANGER_WRAPPER}", "{operation}", "{start_directory}", "{result_file}"]

[[executors]]
id = "multiple-directory"
display_name = "Multiple directory fixture"
sort_order = 30
command = ["$chooser_directory/multiple-directory", "{operation}", "{start_directory}", "{result_file}"]

[chooser]
initial_directory = "home"

[limits]
max_uri_count = 256
max_path_bytes = 4096

[[routes]]
operation = "open-file"
executors = ["yazi", "ranger"]

[[routes]]
operation = "open-multiple-files"
executors = ["yazi", "ranger"]

[[routes]]
operation = "open-directory"
executors = ["ranger", "multiple-directory"]

[[routes]]
operation = "open-multiple-directories"
executors = ["multiple-directory"]

[[routes]]
operation = "save-directory"
executors = ["ranger"]
CONFIG

export TFC_VM_FIXTURE_ROOT="$fixture_root"
export TFC_VM_FIRST_DIRECTORY="$fixture_root/open-multiple-directories/first directory # \$"
export TFC_VM_SECOND_DIRECTORY="$fixture_root/open-multiple-directories/second directory # \$"
export TFC_VM_SCENARIO_FILE="$scenario_file"
export TFC_VM_MARKER_DIR="$marker_directory"
export TFC_VM_TRANSCRIPT_DIR="$transcript_directory"
export TFC_VM_MAX_URI_COUNT=256
export TFC_VM_MAX_PATH_BYTES=4096

printf 'manager-vm nixpkgs_revision=%s\n' "${TFC_VM_NIXPKGS_REVISION:?TFC_VM_NIXPKGS_REVISION is required}"
printf 'manager-vm yazi_package_version=%s\n' "${TFC_VM_YAZI_PACKAGE_VERSION:?TFC_VM_YAZI_PACKAGE_VERSION is required}"
printf 'manager-vm ranger_package_version=%s\n' "${TFC_VM_RANGER_PACKAGE_VERSION:?TFC_VM_RANGER_PACKAGE_VERSION is required}"
"${TFC_VM_YAZI_BIN:?TFC_VM_YAZI_BIN is required}" --version
"${TFC_VM_RANGER_BIN:?TFC_VM_RANGER_BIN is required}" --version

export TFC_VM_CONVERTER="${TFC_VM_CONVERTER:?TFC_VM_CONVERTER is required}"
export TFC_VM_PYTHON_BIN="${TFC_VM_PYTHON_BIN:-python3}"
"$wrapper_test"
printf '%s\n' 'LF-path manager-key-path=not-covered; offline-wrapper-split-rejection=passed'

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

assert_marker() {
    local scenario="$1"
    local manager="$2"
    if [[ ! -s "$marker_directory/$scenario/$manager" ]]; then
        printf 'missing manager marker scenario=%s manager=%s\n' "$scenario" "$manager" >&2
        return 1
    fi
}

assert_no_marker() {
    local scenario="$1"
    local manager="$2"
    if [[ -e "$marker_directory/$scenario/$manager" ]]; then
        printf 'unexpected manager marker scenario=%s manager=%s\n' "$scenario" "$manager" >&2
        return 1
    fi
}

assert_transcript_contains() {
    local scenario="$1"
    local expected="$2"
    local transcript="$transcript_directory/$scenario.expect.log"
    if ! grep -aFq -- "$expected" "$transcript"; then
        printf 'PTY transcript for scenario=%s did not contain %s\n' "$scenario" "$expected" >&2
        cat "$transcript" >&2
        return 1
    fi
}

assert_session_clean() {
    if [[ -n "$(find "$session_root" -mindepth 1 -maxdepth 1 -print -quit 2>/dev/null)" ]]; then
        printf 'session cleanup failed after scenario=%s\n' "$1" >&2
        find "$session_root" -mindepth 1 -maxdepth 1 -print >&2
        return 1
    fi
    printf 'scenario=%s session_directory=empty\n' "$1"
}

run_scenario() {
    local scenario="$1"
    printf '%s\n' "$scenario" > "$scenario_file"
    rm -rf -- "$marker_directory/$scenario"
    if ! "$portal_client_probe" "$scenario"; then
        printf 'portal request failed; scenario=%s diagnostics follow\n' "$scenario" >&2
        find "$marker_directory/$scenario" "$transcript_directory" -maxdepth 1 -type f -print 2>/dev/null | sort >&2
        for diagnostic_file in "$marker_directory/$scenario"/* "$transcript_directory/$scenario"*; do
            [[ -f "$diagnostic_file" ]] || continue
            printf 'diagnostic_file=%s\n' "$diagnostic_file" >&2
            cat "$diagnostic_file" >&2
        done
        return 1
    fi
    assert_session_clean "$scenario"
    for _ in {1..100}; do
        [[ -s "$transcript_directory/$scenario.exit" ]] && break
        sleep 0.1
    done
    if [[ ! -s "$transcript_directory/$scenario.exit" ]]; then
        printf 'missing Expect status for scenario=%s\n' "$scenario" >&2
        if [[ -f "$transcript_directory/$scenario.expect.log" ]]; then
            cat "$transcript_directory/$scenario.expect.log" >&2
        fi
        return 1
    fi
    cat "$transcript_directory/$scenario.exit"
}

export DBUS_SESSION_BUS_ADDRESS
export XDG_CURRENT_DESKTOP=manager-vm
export XDG_DATA_DIRS="${XDG_DATA_DIRS:-/run/current-system/sw/share}"

run_scenario yazi-single
assert_marker yazi-single yazi
assert_no_marker yazi-single ranger
assert_transcript_contains yazi-single 'Manager [1-2, q cancels]'

run_scenario writable-open
assert_marker writable-open yazi
assert_no_marker writable-open ranger
assert_transcript_contains writable-open 'Manager [1-2, q cancels]'
if ! grep -aFq -- 'operation=open-file' "$marker_directory/writable-open/yazi"; then
    printf '%s\n' 'writable-open did not reach the configured open-file manager operation' >&2
    cat "$marker_directory/writable-open/yazi" >&2
    exit 1
fi

run_scenario yazi-multiple
assert_marker yazi-multiple yazi
assert_no_marker yazi-multiple ranger
assert_transcript_contains yazi-multiple 'Manager [1-2, q cancels]'

run_scenario ranger-single
assert_no_marker ranger-single yazi
assert_marker ranger-single ranger
assert_transcript_contains ranger-single 'Manager [1-2, q cancels]'

run_scenario open-multiple-files
assert_no_marker open-multiple-files yazi
assert_marker open-multiple-files ranger
assert_transcript_contains open-multiple-files 'Manager [1-2, q cancels]'

run_scenario open-directory
assert_no_marker open-directory yazi
assert_marker open-directory ranger
assert_no_marker open-directory multiple-directory
assert_transcript_contains open-directory 'Manager [1-2, q cancels]'

run_scenario open-multiple-directories
assert_no_marker open-multiple-directories ranger
assert_no_marker open-multiple-directories yazi
assert_marker open-multiple-directories multiple-directory
if grep -aFq 'Manager [1-2, q cancels]' "$transcript_directory/open-multiple-directories.expect.log"; then
    printf '%s\n' 'multiple-directory request unexpectedly listed the single-directory ranger manager' >&2
    exit 1
fi

run_scenario save-file
assert_no_marker save-file yazi
assert_marker save-file ranger
if [[ -e "$save_target" ]]; then
    printf 'SaveFile unexpectedly created %s\n' "$save_target" >&2
    exit 1
fi
printf 'scenario=save-file target_created=false path=%s\n' "$save_target"

run_scenario cancel-menu
assert_no_marker cancel-menu yazi
assert_no_marker cancel-menu ranger

run_scenario cancel-manager
assert_no_marker cancel-manager yazi
assert_marker cancel-manager ranger

printf '%s\n' 'manager VM scenario markers and PTY transcripts:'
find "$marker_directory" "$transcript_directory" -maxdepth 2 -type f -print | sort
while IFS= read -r marker_file; do
    printf 'marker_contents=%s\n' "$marker_file"
    cat "$marker_file"
done < <(find "$marker_directory" -mindepth 2 -maxdepth 2 -type f -print | sort)
for transcript_file in "$transcript_directory"/*.expect.log; do
    printf 'expect_transcript=%s\n' "$transcript_file"
    cat "$transcript_file"
done
printf '%s\n' 'manager VM acceptance passed: real Yazi/ranger chooser flows, writable-open results, exact multi-directory route selection, portal URIs, cancellation, errors, SaveFile, and session cleanup'
