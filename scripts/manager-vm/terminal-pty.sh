#!/usr/bin/env bash
set -euo pipefail

expect_bin="${TFC_VM_EXPECT_BIN:-expect}"
expect_script="${TFC_VM_EXPECT_SCRIPT:?TFC_VM_EXPECT_SCRIPT is required}"
transcript_directory="${TFC_VM_TRANSCRIPT_DIR:?TFC_VM_TRANSCRIPT_DIR is required}"
scenario_file="${TFC_VM_SCENARIO_FILE:?TFC_VM_SCENARIO_FILE is required}"

scenario=untracked
if [[ -r "$scenario_file" ]]; then
    IFS= read -r scenario < "$scenario_file" || true
fi
mkdir -p "$transcript_directory"

while [[ "$#" -gt 0 && "$1" != "-e" ]]; do
    shift
done
if [[ "$#" -eq 0 ]]; then
    printf '%s\n' 'terminal launcher did not receive an -e command boundary' >&2
    exit 2
fi
shift

status=0
"$expect_bin" -f "$expect_script" -- "$@" || status=$?
printf 'scenario=%s exit=%s\n' "$scenario" "$status" > "$transcript_directory/$scenario.exit"
printf 'expect scenario=%s exit=%s transcript=%s/%s.expect.log\n' \
    "$scenario" "$status" "$transcript_directory" "$scenario" >&2
exit "$status"
