# Configuration

The daemon reads `$XDG_CONFIG_HOME/termfilechooser-rs/config.toml`, or
`~/.config/termfilechooser-rs/config.toml` when `XDG_CONFIG_HOME` is unset.
It loads, validates, and freezes this snapshot once at startup. The UI helper
does not load configuration. Restart the daemon to apply changes.

The schema version remains `1`, but the format is intentionally incompatible
with earlier configuration files. Unknown fields are rejected; there is no
migration or legacy parsing path.

## Example

The checked-in [example](../data/config.toml.example) has two executors and
routes for every supported operation. A small setup with one executor looks
like this:

```toml
schema_version = 1

[chooser]
initial_directory = "home"

[placement]
default_location = "host"

[[execution_locations]]
id = "host"
launcher = ["xterm", "-title", "{title}", "-e", "{ui}", "--session-bootstrap", "{session_bootstrap}"]
title_format = "Select a file"

[[executors]]
id = "files"
display_name = "Files"
sort_order = 10
command = [
  "/home/alice/.local/bin/portal-file-manager",
  "{operation}",
  "{start_directory}",
  "{result_file}",
]

[[routes]]
operation = "open-file"
executors = ["files"]

[[routes]]
operation = "save-directory"
executors = ["files"]
```

An operation without a `[[routes]]` entry has no route and returns a portal
error. A route must name at least one configured executor. Executors listed
for the same route are ordered by ascending `sort_order`, regardless of the
order in the route array. One candidate runs directly; multiple candidates
are shown in a terminal menu.

Validate a file without starting the daemon:

```sh
termfilechooser-daemon --check-config ~/.config/termfilechooser-rs/config.toml
```

`--check-config` validates exactly the path passed to it.

## Settings

### Top level

| Setting | Default | Accepted values and behavior |
| --- | --- | --- |
| `schema_version` | `1` | Only version `1` is accepted. |

### `[general]`

| Setting | Default | Accepted values and behavior |
| --- | --- | --- |
| `log_level` | `"info"` | `error`, `warn`, `info`, `debug`, or `trace`; controls project logs from the daemon and UI helper, written to standard error. |
| `max_parallel_requests` | `4` | Integer from `1` through `64`. Over-capacity calls fail immediately. |
| `request_start_timeout_ms` | `10000` | Integer from `100` through `120000`; maximum time for the helper to attach after launch. |
| `interaction_timeout_ms` | `0` | `0` disables the interaction timeout. Otherwise, `1000` through `86400000`; covers manager execution and helper prompts. |

### `[session_channel]`

| Setting | Default | Accepted values and behavior |
| --- | --- | --- |
| `ipc_timeout_ms` | `5000` | Integer from `100` through `120000`; bounds each attach and message exchange step. |
| `max_frame_bytes` | `1048576` | Integer from `1024` through `16777216`; maximum CBOR payload size in either direction. |

The Unix transport uses a private directory below `$XDG_RUNTIME_DIR`, a
`0600` socket, same-UID peer credentials, a random one-time credential, and
length-prefixed CBOR frames. The daemon writes the endpoint, credential, and
validated log level to a `0600` bootstrap file in the session directory and
passes only that file's path to the helper. The file is removed with the
channel when a request ends or is cancelled.

`error` records failures that stop a request or process. `warn` records
rejected requests and invalid external results. `info` records daemon startup,
configuration loading, bus registration, and shutdown. `debug` records request
and manager stages; `trace` records session protocol stages. Project logs do
not include portal titles, application IDs, selected paths, raw options,
manager command arguments, bootstrap paths, credentials, frame payloads, or
result-file bytes. Manager output is inherited by the terminal and is outside
the project logger.

### `[chooser]`

| Setting | Default | Accepted values and behavior |
| --- | --- | --- |
| `initial_directory` | `"home"` | `home` or `current`. The daemon resolves this startup fallback once. A valid request `current_file` parent or `current_folder` takes precedence for that request. |

The resolved directory is sent as task data. The helper does not consult its
own `HOME`, current directory, or configuration file to reconstruct it.

### `[limits]`

| Setting | Default | Accepted values and behavior |
| --- | ---: | --- |
| `max_uri_count` | `256` | Integer from `1` through `4096`; maximum selected path count for multiple operations. |
| `max_path_bytes` | `4096` | Integer from `1` through `1048576`; maximum byte length of a selected path, excluding its NUL terminator. |

### `[placement]`

| Setting | Required | Accepted values and behavior |
| --- | --- | --- |
| `default_location` | Yes | ID of a configured execution location. The first implementation supports `host`. |

### `[[execution_locations]]`

Exactly one location with ID `host` is currently required.

| Setting | Required | Accepted values and behavior |
| --- | --- | --- |
| `id` | Yes | Must be `host`. |
| `launcher` | Yes | Non-empty argv with a non-empty executable in the first item. Supports `{ui}`, `{session_bootstrap}`, and `{title}`. |
| `title_format` | Yes | Non-empty text up to 160 bytes. It is prefixed to the portal title with `: `; control characters are removed and the final title is limited to 160 characters. |

`{ui}` expands to the `termfilechooser-ui` binary beside the daemon.
`{session_bootstrap}` expands to a private bootstrap file reference. The
credential itself is never put in argv or the environment. `{title}` expands
to the formatted title.

Launcher values are argv elements, not a shell command line. The process is
started directly with stdin, stdout, and stderr disconnected. Shell quoting,
variable expansion, command substitution, and glob expansion do not occur.
Placeholders can be embedded in an argument while preserving argument
boundaries.

### `[[executors]]`

Each executor describes one external manager command. At least one is
required.

| Setting | Required | Accepted values and behavior |
| --- | --- | --- |
| `id` | Yes | Unique lowercase ASCII letters, digits, `-`, or `_`. |
| `display_name` | Yes | 1–80 non-control characters and not blank after trimming. |
| `sort_order` | Yes | Unique unsigned 32-bit value; smaller values appear first in routes and menus. |
| `command` | Yes | Non-empty argv with a non-empty executable first, no NUL bytes, and at least one `{result_file}`. |

Executor commands support these placeholders:

| Placeholder | Expanded value |
| --- | --- |
| `{operation}` | `open-file`, `open-multiple-files`, `open-directory`, `open-multiple-directories`, or `save-directory`. |
| `{start_directory}` | The daemon-resolved directory; the command also runs in this directory. |
| `{result_file}` | Private per-task result path. |

The command must implement the NUL path result contract documented in
[File manager support](support.md). The helper runs only executors delivered
by the daemon as route candidates; it does not make route decisions.

### `[[routes]]`

Each operation can appear once. Route entries can be omitted to make an
operation unavailable.

| Setting | Required | Accepted values and behavior |
| --- | --- | --- |
| `operation` | Yes | One exact operation string listed above. |
| `executors` | Yes | Non-empty list of unique configured executor IDs. Unknown IDs are rejected. |

The first router matches the normalized operation exactly. It does not fall
back to a related operation: `open-directory` never matches
`open-multiple-directories`. The daemon orders candidates by executor
`sort_order`. Request `app_id` is included in the route query but is not used
by the first route table format.

The operations correspond to portal requests as follows:

| Operation | Portal request |
| --- | --- |
| `open-file` | `OpenFile`, one file. |
| `open-multiple-files` | `OpenFile`, multiple files. |
| `open-directory` | `OpenFile` with `directory=true`, one directory. |
| `open-multiple-directories` | `OpenFile` with `directory=true` and `multiple=true`. |
| `save-directory` | `SaveFile` directory-selection stage. |

Writable OpenFile requests use the same route as ordinary opens.

## Manager result file

The executor writes absolute Unix path bytes to `{result_file}`, with a NUL
byte after every path, including the last one:

```text
/home/alice/one.txt\0/home/alice/two.txt\0
```

The byte-oriented format supports spaces, newlines, and non-UTF-8 bytes.

| Exit status | Result file | Meaning |
| --- | --- | --- |
| `0` | Regular, non-empty file with one or more valid paths. | Selection succeeded. |
| `1` | Missing or empty. | User cancelled. |
| Other | Any content. | Request failed. |

Open results must refer to existing files or directories of the requested
kind. SaveFile first selects an existing directory, then the helper prompts
for a name and confirms overwrite of an existing regular file. The backend
returns the proposed path; it does not create or truncate it. Result reads
are capped at 16 MiB.

## Editing safely

Parse and validation errors include the file path and invalid setting. Old
`[terminal]`, `[[managers]]`, capability, `runtime_subdir`, and `--session`
configuration contracts are rejected. Update the daemon and helper together;
the project does not support cross-version IPC between separately deployed
binaries.
