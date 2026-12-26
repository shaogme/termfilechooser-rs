#!/usr/bin/env bash
set -euo pipefail

script_directory="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
temporary_directory="$(mktemp -d)"
trap 'rm -rf -- "$temporary_directory"' EXIT

fixture_directory="$temporary_directory/fixtures"
result_directory="$temporary_directory/results"
mkdir -p "$fixture_directory" "$result_directory"
single_path="$fixture_directory/selected file # \$.txt"
first_path="$fixture_directory/first file # \$.txt"
second_path="$fixture_directory/second file # \$.txt"
directory_path="$fixture_directory/selected directory # \$"
first_directory="$fixture_directory/first directory # \$"
second_directory="$fixture_directory/second directory # \$"
newline_path="$fixture_directory/$(printf 'before\nafter.txt')"
printf 'single\n' > "$single_path"
printf 'first\n' > "$first_path"
printf 'second\n' > "$second_path"
mkdir -p "$directory_path"
mkdir -p "$first_directory" "$second_directory"
printf 'newline\n' > "$newline_path"

fake_manager="$temporary_directory/fake-manager"
printf '#!%s\n' "${TFC_VM_BASH_BIN:-$(command -v bash)}" > "$fake_manager"
cat >> "$fake_manager" <<'SCRIPT'
set -euo pipefail
native_file=
while (($#)); do
    case "$1" in
        --chooser-file)
            shift
            native_file="$1"
            ;;
        --choosefile=*|--choosefiles=*|--choosedir=*)
            native_file="${1#*=}"
            ;;
    esac
    shift
done
[[ -n "$native_file" ]]
case "$TFC_TEST_NATIVE_MODE" in
    cancel) exit 0 ;;
    empty) : > "$native_file" ;;
    write) cp -- "$TFC_TEST_NATIVE_SOURCE" "$native_file" ;;
    fail) exit 9 ;;
    *) exit 90 ;;
esac
SCRIPT
chmod 700 "$fake_manager"

converter="${TFC_VM_CONVERTER:-$script_directory/native-to-nul.py}"
yazi_wrapper="${TFC_VM_YAZI_WRAPPER:-$script_directory/yazi-nul-paths-v1.sh}"
ranger_wrapper="${TFC_VM_RANGER_WRAPPER:-$script_directory/ranger-nul-paths-v1.sh}"
scenario_file="$temporary_directory/scenario"
printf '%s\n' wrapper-contract > "$scenario_file"
export TFC_VM_CONVERTER="$converter"
export TFC_VM_PYTHON_BIN="${TFC_VM_PYTHON_BIN:-python3}"
export TFC_VM_SCENARIO_FILE="$scenario_file"
export TFC_VM_MARKER_DIR="$temporary_directory/markers"

write_native() {
    local source_path="$1"
    shift
    printf '%s' "$*" > "$source_path"
}

expect_failure() {
    local wrapper="$1"
    local manager_kind="$2"
    local operation="$3"
    local source_path="$4"
    local max_count="${5:-256}"
    local max_path_bytes="${6:-4096}"
    local result_path="$result_directory/result"
    printf 'stale\0' > "$result_path"
    if TFC_TEST_NATIVE_MODE=write TFC_TEST_NATIVE_SOURCE="$source_path" \
        TFC_VM_MANAGER_BIN="$fake_manager" TFC_VM_MAX_URI_COUNT="$max_count" \
        TFC_VM_MAX_PATH_BYTES="$max_path_bytes" \
        "$wrapper" "$operation" "$fixture_directory" "$result_path"; then
        printf 'wrapper unexpectedly accepted %s output for %s\n' "$operation" "$manager_kind" >&2
        exit 1
    else
        local status=$?
        [[ "$status" -eq 2 ]]
    fi
    [[ ! -e "$result_path" ]]
}

expect_cancel() {
    local wrapper="$1"
    local result_path="$result_directory/result"
    printf 'stale\0' > "$result_path"
    if TFC_TEST_NATIVE_MODE=cancel TFC_VM_MANAGER_BIN="$fake_manager" \
        "$wrapper" open-file "$fixture_directory" "$result_path"; then
        printf '%s\n' 'wrapper unexpectedly treated a cancel as success' >&2
        exit 1
    else
        local status=$?
        [[ "$status" -eq 1 ]]
    fi
    [[ ! -e "$result_path" ]]
}

expect_converter_failure() {
    local operation="$1"
    local source_path="$2"
    local max_count="${3:-256}"
    local result_path="$result_directory/result"
    rm -f -- "$result_path"
    if "$TFC_VM_PYTHON_BIN" "$converter" --native-file "$source_path" \
        --result-file "$result_path" --operation "$operation" \
        --max-uri-count "$max_count" --max-path-bytes 4096; then
        printf 'converter unexpectedly accepted %s output\n' "$operation" >&2
        exit 1
    else
        [[ "$?" -eq 2 ]]
    fi
    [[ ! -e "$result_path" ]]
}

single_native="$temporary_directory/single-native"
write_native "$single_native" "$single_path"
printf '\n' >> "$single_native"
result_path="$result_directory/result"
TFC_TEST_NATIVE_MODE=write TFC_TEST_NATIVE_SOURCE="$single_native" TFC_VM_MANAGER_BIN="$fake_manager" \
    "$yazi_wrapper" open-file "$fixture_directory" "$result_path"
printf '%s\0' "$single_path" > "$temporary_directory/expected"
cmp -s "$temporary_directory/expected" "$result_path"

write_native "$single_native" "$single_path"
TFC_TEST_NATIVE_MODE=write TFC_TEST_NATIVE_SOURCE="$single_native" TFC_VM_MANAGER_BIN="$fake_manager" \
    "$ranger_wrapper" open-file "$fixture_directory" "$result_path"
cmp -s "$temporary_directory/expected" "$result_path"

write_native "$single_native" "$first_path"
printf '\n%s\n' "$second_path" >> "$single_native"
TFC_TEST_NATIVE_MODE=write TFC_TEST_NATIVE_SOURCE="$single_native" TFC_VM_MANAGER_BIN="$fake_manager" \
    "$yazi_wrapper" open-multiple-files "$fixture_directory" "$result_path"
printf '%s\0%s\0' "$first_path" "$second_path" > "$temporary_directory/expected"
cmp -s "$temporary_directory/expected" "$result_path"

write_native "$single_native" "$directory_path"
TFC_TEST_NATIVE_MODE=write TFC_TEST_NATIVE_SOURCE="$single_native" TFC_VM_MANAGER_BIN="$fake_manager" \
    "$ranger_wrapper" save-directory "$fixture_directory" "$result_path"
printf '%s\0' "$directory_path" > "$temporary_directory/expected"
cmp -s "$temporary_directory/expected" "$result_path"

write_native "$single_native" "$directory_path"
TFC_TEST_NATIVE_MODE=write TFC_TEST_NATIVE_SOURCE="$single_native" TFC_VM_MANAGER_BIN="$fake_manager" \
    "$ranger_wrapper" open-directory "$fixture_directory" "$result_path"
cmp -s "$temporary_directory/expected" "$result_path"

write_native "$single_native" "$first_directory"
printf '\n%s\n' "$second_directory" >> "$single_native"
"$TFC_VM_PYTHON_BIN" "$converter" --native-file "$single_native" --result-file "$result_path" \
    --operation open-multiple-directories --max-uri-count 2 --max-path-bytes 4096
printf '%s\0%s\0' "$first_directory" "$second_directory" > "$temporary_directory/expected"
cmp -s "$temporary_directory/expected" "$result_path"

expect_cancel "$yazi_wrapper"
expect_cancel "$ranger_wrapper"
if TFC_TEST_NATIVE_MODE=empty TFC_VM_MANAGER_BIN="$fake_manager" \
    "$ranger_wrapper" open-file "$fixture_directory" "$result_path"; then
    printf '%s\n' 'empty native output unexpectedly succeeded' >&2
    exit 1
else
    [[ "$?" -eq 2 ]]
fi
[[ ! -e "$result_path" ]]

write_native "$single_native" relative
expect_failure "$yazi_wrapper" yazi open-file "$single_native"
write_native "$single_native" "$temporary_directory/missing-file"
expect_failure "$ranger_wrapper" ranger open-file "$single_native"
write_native "$single_native" "$directory_path"
expect_failure "$yazi_wrapper" yazi open-file "$single_native"
write_native "$single_native" "$single_path"
expect_converter_failure open-multiple-directories "$single_native"
write_native "$single_native" relative
expect_converter_failure open-multiple-directories "$single_native"
write_native "$single_native" "$temporary_directory/missing-directory"
expect_converter_failure open-multiple-directories "$single_native"
write_native "$single_native" ""
expect_converter_failure open-multiple-directories "$single_native"
write_native "$single_native" "$first_directory"
printf '\n%s\n' "$second_directory" >> "$single_native"
expect_converter_failure open-multiple-directories "$single_native" 1
write_native "$single_native" "$single_path"
expect_failure "$ranger_wrapper" ranger open-directory "$single_native"
write_native "$single_native" "$first_path"
printf '\n%s\n' "$second_path" >> "$single_native"
expect_failure "$yazi_wrapper" yazi open-multiple-files "$single_native" 1
write_native "$single_native" "$single_path"
expect_failure "$ranger_wrapper" ranger open-file "$single_native" 256 8
write_native "$single_native" "$newline_path"
expect_failure "$ranger_wrapper" ranger open-file "$single_native"

if TFC_TEST_NATIVE_MODE=fail TFC_VM_MANAGER_BIN="$fake_manager" \
    "$yazi_wrapper" open-file "$fixture_directory" "$result_path"; then
    printf '%s\n' 'failed manager unexpectedly succeeded' >&2
    exit 1
else
    [[ "$?" -eq 2 ]]
fi
[[ ! -e "$result_path" ]]

printf '%s\n' 'manager wrapper contract checks passed: single/multiple file and directory operations, cancel, empty, relative, missing, type, count, path length, special characters, and LF split rejection'
