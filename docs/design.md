# Design

## Purpose and scope

`termfilechooser-rs` is a Linux implementation of the XDG Desktop Portal
`org.freedesktop.impl.portal.FileChooser` backend. Applications continue to
call the normal portal API. After the desktop portal selects this backend, the
daemon opens a terminal, starts the helper UI, and delegates file navigation
to a user-configured command.

The implementation supports the portal `OpenFile` and `SaveFile` methods and
returns local `file://` URIs. Open requests can select files, multiple files,
or directories. A save request asks the configured manager for a directory,
then asks for a file name in the terminal UI. The backend returns the proposed
path; it does not create or write the file.

The project provides a generic manager command protocol. It does not bundle a
file manager, implement file manager specific command-line handling, or
provide a graphical chooser. A manager command and terminal emulator are
selected by the user in configuration. There is no implicit manager: at least
one `[[managers]]` entry is required before the backend can start.

## Architecture

The workspace separates portal integration, domain rules, terminal behavior,
and manager process integration:

| Crate | Responsibility |
| --- | --- |
| `termfilechooser-domain` (`crates/domain`) | Request and result models, Unix byte paths, request validation, result validation, and portal outcome types. |
| `termfilechooser-config` (`crates/config`) | Loads schema version 1 TOML, rejects unknown fields and invalid values, and sorts manager entries by `sort_order`. |
| `termfilechooser-ui-protocol` (`crates/ui-protocol`) | Defines versioned CBOR messages, length-prefixed framing, protocol errors, and the daemon-side session state machine. |
| `termfilechooser-manager` (`crates/manager`) | Checks manager capabilities, expands command arguments, runs the selected command, and parses its NUL-delimited result file. |
| `termfilechooser-terminal-ui` (`crates/terminal-ui`) | Implements the helper's IPC flow, terminal prompts, manager selection, and save-target construction. |
| `termfilechooser-backend` (`crates/backend`) | Implements the portal D-Bus interface, validates and limits calls, creates private helper sessions, and launches the terminal/helper exchange. |
| `termfilechooser-daemon` (`crates/daemon`) | Loads daemon configuration, composes the backend, owns the session bus name, and handles command-line modes. |
| `termfilechooser-ui` (`crates/ui`) | Small executable entry point for the terminal helper. |

The main dependency direction is:

```mermaid
flowchart LR
    daemon[daemon] --> backend[backend]
    daemon --> config[config]
    backend --> domain[domain]
    backend --> protocol[ui-protocol]
    protocol --> domain
    ui[ui executable] --> terminalui[terminal-ui]
    terminalui --> config
    terminalui --> manager[manager]
    terminalui --> protocol
    terminalui --> domain
    manager --> config
    manager --> domain
```

The backend does not depend on manager-specific behavior. The manager crate
only knows the configured argv template, the explicit request operation, and
the result file contract. This keeps portal request decoding and D-Bus
response encoding separate from external command integration.

## Request lifecycle

```mermaid
sequenceDiagram
    participant App as Portal client
    participant Portal as xdg-desktop-portal
    participant Daemon as termfilechooser-daemon
    participant Terminal as Terminal emulator
    participant UI as termfilechooser-ui
    participant Manager as Configured manager command

    App->>Portal: OpenFile or SaveFile
    Portal->>Daemon: D-Bus method call
    Daemon->>Daemon: Decode options, validate request, reserve handle and capacity
    Daemon->>Daemon: Create private request directory, socket, and nonce
    Daemon->>Terminal: Launch configured terminal and helper argv
    UI->>Daemon: Connect to request socket and send Hello
    Daemon->>UI: Send validated request
    UI->>UI: Filter configured managers by requested capability
    opt Multiple managers support this request
        UI->>UI: Prompt for one manager
    end
    UI->>Manager: Run selected argv in start directory
    Manager-->>UI: Exit status and NUL path result file
    UI->>UI: Prompt for filters, choices, or save name as needed
    UI->>Daemon: Selected, cancelled, or failed result
    Daemon->>Daemon: Validate selected paths and portal fields
    Daemon->>Portal: Portal response and local file URIs
    Portal-->>App: Response
    Daemon->>Daemon: Remove private request directory
```

For each D-Bus call, the backend creates a random 128-bit request ID. It is
separate from the portal's request handle. The active handle is reserved while
the call runs so that a duplicate in-flight handle fails. A semaphore enforces
`general.max_parallel_requests`; requests over capacity fail immediately
instead of waiting in a queue.

The backend decodes D-Bus options into a `PortalRequest`, applies domain
validation, and starts one `TerminalExecutor` exchange. The executor creates
the helper session before spawning the terminal, so the helper can connect as
soon as it starts. Once the helper result arrives, the backend validates it
again before creating a portal response. This second validation is an
important boundary: manager output and helper IPC are not trusted as final
portal results.

### Manager selection and request mapping

The UI maps the request's directory and multiple options to one explicit
manager operation:

| Portal request | Manager operation | Required capability | Path kind |
| --- | --- | --- | --- |
| `OpenFile`, `directory=false`, `multiple=false` | `open-file` | `open-file` | Existing regular file |
| `OpenFile`, `directory=false`, `multiple=true` | `open-multiple-files` | `open-multiple-files` | Existing regular files |
| `OpenFile`, `directory=true`, `multiple=false` | `open-directory` | `open-directory` | Existing directory |
| `OpenFile`, `directory=true`, `multiple=true` | `open-multiple-directories` | `open-multiple-directories` | Existing directories |
| `SaveFile` | `save-directory` | `save-directory` | Existing directory |

Managers that do not declare the exact operation capability are skipped. A
single-directory manager is not a fallback for a multiple-directory request.
The `open-multiple-files` capability requires `open-file`, and
`open-multiple-directories` requires `open-directory`. No compatible manager
produces an unsupported-capability result. A single compatible manager runs
without a manager-selection prompt. Multiple matches are shown in ascending
`sort_order` as `display_name (id)` and require a numbered choice. Invalid
manager-menu input is reprompted; `q` or end of input cancels the request.
Manager choice is local to that request.

The helper asks for the returned filter and portal choices after the manager
has returned selected paths. Each prompt starts at the request's current or
initial value. A one-option filter or choice is selected without asking for
input.

## Private helper session and IPC

For a request ID `id`, the daemon uses:

```text
$XDG_RUNTIME_DIR/<runtime_subdir>/<id>/
    helper.sock
    nonce
    manager-result
```

`runtime_subdir` is a single path component. The runtime directory must be
absolute, owned by the effective user, and inaccessible to group and other
users. The project-owned root and per-request directory use mode `0700`; the
Unix socket and nonce file use mode `0600`. The daemon checks the socket peer's
kernel credentials and accepts only a helper running under the same user ID.
The session directory is removed when its request session is dropped.

The nonce is 32 random bytes. The helper reads it from the private session
directory and sends it in its first message along with the request ID and
protocol version. The daemon requires the matching ID and nonce, protocol
major version 1, and a minor version no newer than the version it supports.
The protocol state machine accepts one ordered exchange only:

1. Helper sends `Hello`.
2. Daemon sends `Request`.
3. Helper sends `Result`.

Messages use CBOR payloads prefixed by a four-byte unsigned big-endian payload
length. Empty, oversized, truncated, malformed, trailing-data, out-of-order,
and mismatched-ID messages are rejected. The current protocol version is
`1.0`. Message structures deny unknown fields.

The configured frame limit defaults to 1 MiB and may be set from 1 KiB through
16 MiB. `request_start_timeout_ms` bounds the wait for the helper to connect.
`ipc_timeout_ms` bounds reading the helper hello and writing the request.
`interaction_timeout_ms` bounds the wait for the final helper result; zero
means no interaction timeout. The manager's own command execution is
synchronous inside the helper and has no separate manager-command timeout.

## Configuration and command execution

The config path is
`$XDG_CONFIG_HOME/termfilechooser-rs/config.toml`, or
`~/.config/termfilechooser-rs/config.toml` when
`XDG_CONFIG_HOME` is unset. The parser accepts schema version 1 only, applies
defaults to omitted fields, and rejects unknown fields. The daemon loads its
configuration at startup. Each helper loads configuration when it starts.
There is no automatic migration for the removed `chooser.command` and
`chooser.capabilities` fields; manager commands now live in one or more
`[[managers]]` entries.

Relevant defaults and bounds are:

| Setting | Default | Validation / behavior |
| --- | ---: | --- |
| `general.log_level` | `info` | Accepts `error`, `warn`, `info`, `debug`, or `trace`; currently validated but not connected to a logging framework. |
| `general.max_parallel_requests` | `4` | 1–64 concurrent requests. |
| `general.request_start_timeout_ms` | `10000` | 100–120000 ms. |
| `general.interaction_timeout_ms` | `0` | `0` disables it; otherwise 1000–86400000 ms. |
| `general.ipc_timeout_ms` | `5000` | 100–120000 ms. |
| `general.runtime_subdir` | `termfilechooser-rs` | One non-empty path component. |
| `chooser.initial_directory` | `home` | `home` or `current`; an existing request directory takes precedence. |
| `chooser.empty_selection` | `cancel` | Only `cancel` is accepted. |
| `limits.max_uri_count` | `256` | 1–4096 results for either multiple-selection operation. |
| `limits.max_ipc_frame_bytes` | `1048576` | 1024–16777216 bytes. |
| `limits.max_path_bytes` | `4096` | 1–1048576 bytes for manager output paths. |

Manager IDs must be unique lowercase ASCII letters, digits, `-`, or `_`.
Display names must contain 1–80 non-control characters. Sort orders and IDs
must be unique. Each manager needs a non-empty argv command and at least one
known capability; capabilities cannot repeat, `open-multiple-files` requires
`open-file`, and `open-multiple-directories` requires `open-directory`.

Commands are arrays of argv values. No shell is used, and no shell quoting,
variable expansion, or glob expansion occurs. Placeholders are expanded
within each argv value while preserving argument boundaries.

The terminal launcher supports `{ui}`, `{session}`, and `{title}`. The daemon
finds `termfilechooser-ui` next to its own executable. The title is built from
`terminal.title_format` and the portal title, with control characters removed
and a 160-character display limit. The terminal process receives no stdin,
stdout, or stderr from the daemon.

Manager commands support `{operation}`, `{start_directory}`, and
`{result_file}`. The operation is one of `open-file`, `open-multiple-files`,
`open-directory`, `open-multiple-directories`, and `save-directory`.
`{result_file}` must appear at least once. The manager runs with
`start_directory` as its working directory and inherits the terminal's
standard streams, allowing the configured manager's own terminal UI to be
used. The wrapper interface is `wrapper OPERATION START_DIRECTORY
RESULT_FILE`; old `{intent}`/`{multiple}` placeholders and four-argument
wrappers are rejected.

### Manager result contract: `nul-paths-v1`

The manager writes the selected absolute Unix path bytes to the supplied
result file. Paths are separated by NUL bytes and the final path must also end
with NUL. This byte-oriented format preserves newlines and non-UTF-8 path
bytes. The backend does not parse or execute manager-specific command syntax.

- Exit status `0`: the result file must exist and contain one or more valid
  paths. A single-selection operation returns one path; either multiple-
  selection operation uses `limits.max_uri_count`.
- Exit status `1`: cancellation. The result file must be absent or empty.
- Any other exit status, malformed output, missing success output, or
  non-regular result file fails the request.

The result file is removed before command execution. Reads are capped at 16
MiB. Every path must be non-empty, absolute, and no longer than
`limits.max_path_bytes`. The generic dispatcher enforces this protocol only;
users maintain and validate their configured manager commands.

## Domain model and validation

`PortalRequest` carries the generated request ID, application ID, parent
window identifier, title, mode, and options. Options include accept label,
modal, multi-select, directory, writable, filters, choices, current folder,
current name, and current file. Unix paths are represented as raw byte paths
rather than UTF-8 strings, so non-UTF-8 file names can pass through IPC and
manager output without replacement characters.

Request validation rejects unsupported save combinations, invalid or
relative paths, embedded NUL bytes, oversized text, too many filters or
choices, duplicate IDs, empty required labels/values, and invalid current
filter or choice references. Text fields are capped at 65536 bytes; filters
and choices are each capped at 1024 entries; path fields are capped at 1 MiB.

For `OpenFile`, the helper returns `writable` with the same value as the
request: `true` for a writable request and `false` for an ordinary open. This
value is part of the backend response; it does not choose a different manager
operation, add a manager capability, or change filesystem permissions. The
backend validates the selected path's file or directory type but does not
infer writability from filesystem metadata, and the helper does not modify the
selected file. Successful `SaveFile` results omit `writable`.

The terminal UI displays the request title and application ID. It does not
attach to the portal's parent window, and the `modal` and `accept_label`
fields do not alter terminal behavior.

### Open and save behavior

For opening, a manager result must name an existing regular file, or an
existing directory when the request sets `directory=true`. Paths must be
absolute. Empty selections are invalid as results; manager cancellation is a
separate outcome. Duplicate paths are removed while preserving the first
occurrence and selection order. Single-open requests require exactly one
unique path; multiple-open requests allow up to 4096 unique paths at the
domain boundary, with the configured manager limit optionally lower.

The start directory is chosen in this order:

1. The parent of a requested `current_file`, if it exists as a directory.
2. The requested `current_folder`, if it exists as a directory.
3. `$HOME` when `chooser.initial_directory = "home"` and it exists as a
   directory.
4. The process current directory, falling back to `/` if it cannot be read.

For saving, the manager selects a directory. The helper proposes a file name
from `current_name`, then the basename of `current_file`, or prompts for one.
The name must be a single relative path component; empty names, `.`, `..`,
and path traversal are rejected. If the target already exists, it must be a
regular file and the helper asks for overwrite confirmation. The result
validator requires an existing parent directory and an absent or regular-file
target. No file is created or truncated by this flow.

After UI validation, selected Unix paths are converted to `file://` URIs with
URI escaping. The D-Bus success response contains `uris` and, when present,
`current_filter`, `choices`, and `writable`. Cancellation and error responses
have no result fields. Portal response codes are `0` for success, `1` for
cancellation, and `2` for error.

## Failure handling and resource ownership

Invalid D-Bus option types, invalid request models, duplicate in-flight
handles, request saturation, session setup failures, terminal launch failures,
IPC failures, helper failures, and invalid selected results all end as portal
errors. Manager cancellation, manager-menu cancellation, EOF at a user prompt,
and a declined overwrite return cancellation. A save target that fails
validation or a manager command that exits unexpectedly returns an error.

Request-handle membership, semaphore permits, child-process ownership, and
request-session directories are scoped to the call. Rust drop guards release
the handle and permit when the call completes or is cancelled. Dropping an
active request session removes its directory; the terminal child is configured
for kill-on-drop. Errors sent to the portal use the standard error response
without partial result values; diagnostics from configured manager failures
are written by the helper to stderr.

## Security and trust boundaries

The daemon and helper communicate over a per-request Unix socket inside a
private runtime directory. Directory ownership/modes, socket permissions,
same-user peer credentials, a random nonce, request IDs, protocol sequencing,
and bounded frame lengths protect the local IPC boundary. Path values remain
byte paths until URI conversion, avoiding lossy decoding.

Terminal and manager commands are started directly from validated argv
arrays, without a shell. Displayed text has control characters removed and
is length-limited. Configured commands are still user-selected programs that
run as the user with inherited terminal streams; the manager protocol is not
a sandbox and does not isolate those programs from the user's normal
permissions.

## Packaging and integration

The daemon registers `org.freedesktop.impl.portal.desktop.termfilechooser_rs`
on the user's session bus and exports
`org.freedesktop.impl.portal.FileChooser` at
`/org/freedesktop/portal/desktop`. The portal descriptor advertises that
interface. The D-Bus activation service starts `termfilechooser-daemon` from
the installation prefix. The daemon expects `termfilechooser-ui` beside the
daemon executable.

Portal selection is controlled by `portals.conf`, for example:

```ini
[preferred]
org.freedesktop.impl.portal.FileChooser=termfilechooser-rs;gtk
```

The backend can coexist with other chooser backends; the left-to-right list
provides fallback order. The Make and Nix packaging definitions install the
two binaries, portal and D-Bus metadata, sample configuration, and manual
pages. The daemon also supports `--check-config PATH`, `--version`, and
`--help`.

## Tests and verification seams

Unit tests cover domain validation, config validation, IPC framing and state
transitions, manager command expansion and result parsing, portal encoding,
request concurrency, and terminal UI selection/save behavior. The
`ui-protocol` integration test exercises one helper exchange over a private
Unix session. Deployment and manager VM scripts probe D-Bus activation,
portal behavior, and wrapper compatibility at the process boundary.

The crate boundaries provide useful extension seams: a new IPC version belongs
in `ui-protocol`; new portal option or result rules belong in `domain` and
`backend`; manager-specific adaptation can be provided as an external command
without changing the portal backend; and changes to the terminal prompts stay
inside `terminal-ui`.
