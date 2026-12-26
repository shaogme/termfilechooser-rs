#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 3 ]]; then
    printf '%s\n' 'usage: yazi-nul-paths-v1.sh OPERATION START_DIRECTORY RESULT_FILE' >&2
    exit 2
fi

operation="$1"
start_directory="$2"
result_file="$3"
case "$operation" in
    open-file|open-multiple-files) ;;
    *)
        printf '%s\n' 'Yazi adapter supports open-file and open-multiple-files only' >&2
        exit 2
        ;;
esac

manager_bin="${TFC_VM_MANAGER_BIN:-yazi}"
converter="${TFC_VM_CONVERTER:?TFC_VM_CONVERTER is required}"
python_bin="${TFC_VM_PYTHON_BIN:-python3}"
native_file="$(mktemp "$(dirname "$result_file")/.yazi-native.XXXXXX")"
rm -f -- "$result_file" "$native_file"
trap 'rm -f -- "$native_file"' EXIT

scenario=untracked
if [[ -n "${TFC_VM_SCENARIO_FILE:-}" && -r "$TFC_VM_SCENARIO_FILE" ]]; then
    IFS= read -r scenario < "$TFC_VM_SCENARIO_FILE" || true
fi
if [[ -n "${TFC_VM_MARKER_DIR:-}" ]]; then
    marker_directory="$TFC_VM_MARKER_DIR/$scenario"
    mkdir -p "$marker_directory"
    printf 'manager=yazi\noperation=%s\nstart_directory=%s\n' \
        "$operation" "$start_directory" > "$marker_directory/yazi"
fi

status=0
"$manager_bin" --chooser-file "$native_file" -- "$start_directory" || status=$?
if (( status != 0 )); then
    if (( status == 1 )) && [[ ! -e "$native_file" ]]; then
        exit 1
    fi
    exit 2
fi
if [[ ! -e "$native_file" ]]; then
    exit 1
fi
if [[ ! -s "$native_file" ]]; then
    printf '%s\n' 'Yazi exited successfully with an empty chooser file' >&2
    exit 2
fi

"$python_bin" "$converter" \
    --native-file "$native_file" \
    --result-file "$result_file" \
    --operation "$operation" \
    --max-uri-count "${TFC_VM_MAX_URI_COUNT:-256}" \
    --max-path-bytes "${TFC_VM_MAX_PATH_BYTES:-4096}"
