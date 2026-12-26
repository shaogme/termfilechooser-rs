# Configuration

`termfilechooser-rs` reads a TOML configuration file from:

```text
$XDG_CONFIG_HOME/termfilechooser-rs/config.toml
```

When `XDG_CONFIG_HOME` is unset, it uses:

```text
~/.config/termfilechooser-rs/config.toml
```

The daemon reads the file when it starts. Each terminal helper reads it when
that helper starts. Restart the daemon after changing the file so the daemon
and its helpers use the same terminal, runtime-directory, and IPC settings.

## Starting configuration

The checked-in [example configuration](../data/config.toml.example) includes
all settings and two example manager entries. Replace the example manager
commands with commands or scripts that you maintain. A small configuration
with one manager can look like this:

```toml
schema_version = 1

[terminal]
launcher = ["xterm", "-e", "{ui}", "--session", "{session}", "--title", "{title}"]

[chooser]
initial_directory = "home"
empty_selection = "cancel"

[[managers]]
id = "files"
display_name = "Files"
sort_order = 10
command = [
  "/home/alice/.local/bin/portal-file-manager",
  "{operation}",
  "{start_directory}",
  "{result_file}",
]
capabilities = ["open-file", "open-multiple-files", "open-directory", "save-directory"]
```

`general` and `limits` can be omitted; their defaults are described below.
Every `[[managers]]` entry must include all five fields shown above. There is
no built-in manager. At least one manager entry is required, so an absent
configuration file or a file with no manager entries cannot start the
backend.

## Parsing and validation

The current schema version is `1`. The parser applies defaults to omitted
settings and rejects unknown fields, invalid values, and unsupported schema
versions. `schema_version` may be omitted because its default is `1`, but
keeping it in the file makes the format explicit. Manager entries are sorted
by `sort_order`, regardless of their order in the TOML file.

Validate a file without starting the daemon:

```sh
termfilechooser-daemon --check-config ~/.config/termfilechooser-rs/config.toml
```

This command checks the file at the path supplied as its argument; it does not
look up the default configuration path for `--check-config`.

Older schema-1 files that set `chooser.command` or `chooser.capabilities` are
rejected. Put command and capability settings in one or more `[[managers]]`
entries instead.

Manager configuration and wrapper calls also use a deliberately incompatible
operation interface. Replace the `open-multiple` capability with
`open-multiple-files`, use `{operation}` instead of `{intent}` and
`{multiple}`, and change wrappers to accept `OPERATION START_DIRECTORY
RESULT_FILE`. The schema version remains `1`; old capability names and
placeholders are rejected rather than migrated.

## Settings

### Top level

| Setting | Default | Accepted values and behavior |
| --- | --- | --- |
| `schema_version` | `1` | Only `1` is supported. |

### `[general]`

| Setting | Default | Accepted values and behavior |
| --- | --- | --- |
| `log_level` | `"info"` | `"error"`, `"warn"`, `"info"`, `"debug"`, or `"trace"`. It is currently validated but is not connected to a logging framework. |
| `max_parallel_requests` | `4` | Integer from `1` through `64`. Requests over capacity fail immediately instead of waiting in a queue. |
| `request_start_timeout_ms` | `10000` | Integer from `100` through `120000`. Maximum time for the helper to connect after its terminal starts. |
| `interaction_timeout_ms` | `0` | `0` disables the timeout. Otherwise, an integer from `1000` through `86400000`; it bounds the wait for the helper's final result, including manager execution and prompts. |
| `ipc_timeout_ms` | `5000` | Integer from `100` through `120000`. Bounds reading the helper handshake and sending the request. |
| `runtime_subdir` | `"termfilechooser-rs"` | A non-empty single path component below `$XDG_RUNTIME_DIR`; it cannot contain `/` or NUL and cannot be `.` or `..`. The daemon and helper must use the same value. |

The manager command has no separate timeout. A nonzero
`interaction_timeout_ms` can bound the total wait for the helper to return,
which includes the time spent in that command.

### `[terminal]`

| Setting | Default | Accepted values and behavior |
| --- | --- | --- |
| `launcher` | `["xterm", "-e", "{ui}", "--session", "{session}"]` | Non-empty argv array whose first item is a non-empty executable. Supports `{ui}`, `{session}`, and `{title}`. |
| `title_format` | `"Select a file"` | Text prepended to the portal request title, with `": "` between them. The combined title is passed only to launcher arguments containing `{title}`. Control characters are removed and the displayed value is limited to 160 characters. |

`{ui}` expands to the `termfilechooser-ui` executable located next to the
daemon executable. `{session}` expands to the request's 32-character
hexadecimal session ID. `{title}` expands to the formatted title.

Launcher entries are argv values, not a shell command line. The program is
started directly: shell quoting, environment-variable expansion, command
substitution, and glob expansion do not occur. Placeholders may be embedded
within an argv value; each configured value remains one argument after
expansion. Unmatched braces and any placeholder other than the three listed
above are rejected.

### `[chooser]`

| Setting | Default | Accepted values and behavior |
| --- | --- | --- |
| `initial_directory` | `"home"` | `"home"` or `"current"`. Applies only when the request does not provide an existing start directory. |
| `empty_selection` | `"cancel"` | Only `"cancel"` is accepted. Empty successful manager output is still invalid; a manager reports cancellation with exit status `1` as described below. |

The effective manager start directory is selected in this order:

1. The parent of `current_file`, if it exists and is a directory.
2. `current_folder`, if it exists and is a directory.
3. `$HOME`, when `initial_directory = "home"` and `$HOME` is a directory.
4. The process current directory. If that cannot be read, `/` is used.

With `initial_directory = "current"`, the `$HOME` fallback is skipped.
`empty_selection` currently has no alternative behavior: it is retained in the
schema, and its only accepted value is `"cancel"`.

### `[[managers]]`

Each `[[managers]]` table describes one external command that can handle some
portal requests.

| Setting | Required | Accepted values and behavior |
| --- | --- | --- |
| `id` | Yes | Unique, non-empty string made only of lowercase ASCII letters, digits, `-`, and `_`. |
| `display_name` | Yes | 1–80 non-control characters, not blank after trimming. Shown in the manager menu. |
| `sort_order` | Yes | Unsigned 32-bit integer, unique across manager entries. Smaller values appear first. |
| `command` | Yes | Non-empty argv array with a non-empty executable in the first element. Arguments cannot contain NUL. Must include `{result_file}` at least once. |
| `capabilities` | Yes | Non-empty list of known capability strings, without duplicates. `open-multiple-files` requires `open-file`; `open-multiple-directories` requires `open-directory`. |

The capability values map to portal requests as follows:

| Capability | Request supported |
| --- | --- |
| `open-file` | Open one file. It is also required when declaring `open-multiple-files`. |
| `open-multiple-files` | Open multiple files. |
| `open-directory` | Open a directory (`OpenFile` with the portal's directory option). |
| `open-multiple-directories` | Open multiple directories (`OpenFile` with both `directory` and `multiple` set). It also requires `open-directory`. |
| `save-directory` | Choose a directory for a `SaveFile` request. The helper then prompts for a file name and returns the proposed path; it does not create the file. |

Each portal request maps to exactly one operation. Managers that do not declare
that operation's capability are skipped; `open-directory` managers do not
match `open-multiple-directories` requests. If a manager declares a multiple
selection capability, it must also declare the corresponding single-selection
capability.
If exactly one manager supports the request, it runs without a menu. If more
than one supports it, the helper lists them in ascending `sort_order` and asks
the user to choose one for that request.

Manager commands support these placeholders:

| Placeholder | Expanded value |
| --- | --- |
| `{operation}` | `open-file`, `open-multiple-files`, `open-directory`, `open-multiple-directories`, or `save-directory`. |
| `{start_directory}` | The selected start directory path. The command also runs with this directory as its working directory. |
| `{result_file}` | Private path where the command must write its result. |

Manager placeholders can appear in any argv value and can be combined with
literal text. Expansion preserves argument boundaries. As with the terminal
launcher, the command is started directly without a shell, so shell quoting,
variable expansion, substitutions, and globbing are not performed. Unknown or
incomplete placeholders are rejected.

#### Manager result file

The configured command must implement the generic `nul-paths-v1` result
contract; the project does not provide file-manager-specific CLI support. The
result file contains absolute Unix path bytes, each followed by a NUL byte.
For multiple paths, every path, including the last one, ends in NUL:

```text
/home/alice/one.txt\0/home/alice/two.txt\0
```

This byte-oriented format supports newlines and non-UTF-8 path bytes.

| Command exit status | Required result file | Meaning |
| --- | --- | --- |
| `0` | Must be a regular file containing one or more valid paths. | Successful selection. |
| `1` | Must be absent or empty. | User cancelled. |
| Any other status | No success contract. | Request fails. |

On success, every path must be non-empty and absolute. For an open request,
every selected path must exist and match the requested file or directory kind.
Single-selection operations return exactly one path. The two multiple-selection
operations may return up to `limits.max_uri_count` paths. The result file is
removed before the command starts. Reads are capped at 16 MiB, regardless of
the configured path and count limits.

### `[limits]`

| Setting | Default | Accepted values and behavior |
| --- | ---: | --- |
| `max_uri_count` | `256` | Integer from `1` through `4096`. Maximum manager paths accepted for a multiple-file or multiple-directory selection. |
| `max_ipc_frame_bytes` | `1048576` | Integer from `1024` through `16777216`. Maximum payload size for a daemon/helper IPC frame. |
| `max_path_bytes` | `4096` | Integer from `1` through `1048576`. Maximum byte length of each manager output path; this counts bytes, not characters, and excludes the terminating NUL. |

## Editing safely

Configuration values are validated before use. A parse or validation error
includes the path and a description of the invalid setting. Run
`--check-config` after editing, then restart the daemon to apply the change.
Keep the `runtime_subdir` value consistent for the daemon and helper; changing
it while the daemon is running can prevent a newly launched helper from
finding its request session.
