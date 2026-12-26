#!/usr/bin/env python3

import argparse
import os
import stat
import sys
import tempfile
from pathlib import Path


class InvalidNativeOutput(Exception):
    pass


def parse_paths(data: bytes, operation: str, max_count: int, max_path_bytes: int) -> list[bytes]:
    if not data or b"\0" in data:
        raise InvalidNativeOutput("native output is empty or contains NUL")

    records = data.split(b"\n")
    if records[-1] == b"":
        records.pop()
    if not records or any(not record for record in records):
        raise InvalidNativeOutput("native output contains an empty path")

    if operation == "open-file":
        expected_kind = "file"
        limit = 1
    elif operation == "open-multiple-files":
        expected_kind = "file"
        limit = max_count
    elif operation == "open-directory" or operation == "save-directory":
        expected_kind = "directory"
        limit = 1
    elif operation == "open-multiple-directories":
        expected_kind = "directory"
        limit = max_count
    else:
        raise InvalidNativeOutput("operation is not supported")

    if len(records) > limit:
        raise InvalidNativeOutput("native output contains too many paths")

    for record in records:
        if len(record) > max_path_bytes or not record.startswith(b"/"):
            raise InvalidNativeOutput("native output contains a relative or oversized path")
        path = Path(os.fsdecode(record))
        try:
            metadata = path.stat()
        except OSError as error:
            raise InvalidNativeOutput("native output names a missing path") from error
        valid_kind = stat.S_ISREG(metadata.st_mode) if expected_kind == "file" else stat.S_ISDIR(metadata.st_mode)
        if not valid_kind:
            raise InvalidNativeOutput("native output path has the wrong type")

    if not operation.startswith("open-multiple-") and len(records) != 1:
        raise InvalidNativeOutput("single selection returned more than one path")
    return records


def atomic_write(result_path: Path, paths: list[bytes]) -> None:
    result_path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    descriptor, temporary_name = tempfile.mkstemp(prefix=".nul-paths-", dir=result_path.parent)
    try:
        with os.fdopen(descriptor, "wb") as result:
            result.write(b"\0".join(paths) + b"\0")
            result.flush()
            os.fsync(result.fileno())
        os.replace(temporary_name, result_path)
    except BaseException:
        try:
            os.unlink(temporary_name)
        except FileNotFoundError:
            pass
        raise


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--native-file", required=True, type=Path)
    parser.add_argument("--result-file", required=True, type=Path)
    parser.add_argument(
        "--operation",
        required=True,
        choices=(
            "open-file",
            "open-multiple-files",
            "open-directory",
            "open-multiple-directories",
            "save-directory",
        ),
    )
    parser.add_argument("--max-uri-count", type=int, default=256)
    parser.add_argument("--max-path-bytes", type=int, default=4096)
    arguments = parser.parse_args()

    try:
        records = parse_paths(
            arguments.native_file.read_bytes(),
            arguments.operation,
            arguments.max_uri_count,
            arguments.max_path_bytes,
        )
        atomic_write(arguments.result_file, records)
    except (OSError, InvalidNativeOutput) as error:
        print(f"manager native output rejected: {error}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
