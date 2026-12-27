# Design and request lifecycle

`termfilechooser-rs` is a backend for the XDG Desktop Portal FileChooser
interface. It accepts portal requests over the session D-Bus, opens a terminal
through a configured launcher, and delegates filesystem navigation to a
configured external file manager. A small helper process coordinates the
manager and returns the selected paths to the daemon.

The project separates portal protocol handling from manager command-line
syntax. The daemon owns portal requests, routing, session setup, and final
validation. The helper owns terminal interaction and runs the selected manager
command. A user-provided command or wrapper translates between a manager's
native output and the stable `nul-paths-v1` result file protocol.

## Component layout

```mermaid
flowchart LR
    App[Portal client application] --> XDP[xdg-desktop-portal]
    XDP -->|OpenFile / SaveFile over D-Bus| Backend[termfilechooser-backend]
    Config[Validated configuration] --> Daemon[termfilechooser-daemon]
    Daemon --> Backend
    Backend --> Route[Exact operation router]
    Route -->|executor candidates| Backend
    Backend -->|task and bootstrap path| Channel[Private Unix session channel]
    Backend -->|launch argv| Terminal[Configured terminal]
    Terminal --> Helper[termfilechooser-ui]
    Helper <-->|authenticated CBOR task/result| Channel
    Helper -->|argv, inherited terminal streams| Manager[Configured manager command]
    Manager -->|NUL-terminated path bytes| ResultFile[Private result file]
    ResultFile --> Helper
    Helper -->|validated selection| Backend
    Backend -->|file URIs and portal options| XDP
    XDP --> App
```

The workspace crates divide those responsibilities as follows:

| Crate | Responsibility |
| --- | --- |
| `domain` | Portal request and result types, Unix byte-preserving local paths, shared selection limits, host/caller result validation, and grant-bound selections. |
| `config` | TOML loading, schema validation, executor ordering, and compilation of configured routes. |
| `logging` | Process logger initialization, stderr formatting, and runtime level updates. |
| `routing-protocol` | Normalized operation names and the exact-operation router interface. |
| `session-channel` | Private per-request helper transport and authenticated app-instance registration/request channels, bounded CBOR frames, peer credentials, request IDs, and cancellation. |
| `execution-location` | Execution-location registry and direct launch of the configured host terminal command. |
| `manager` | Direct executor invocation and parsing of `nul-paths-v1` output. |
| `terminal-ui` | Public chooser driver/interaction API, app-side grant verification flow, helper session, manager selection, prompts, and save-name handling. |
| `backend` | D-Bus FileChooser methods, option decoding, request concurrency, host/managed provider selection, result validation, and portal response encoding. |
| `daemon` | Configuration snapshot, injectable provider registry, runtime wiring, session-bus registration, and process lifetime. |
| `ui` | Small executable entry point for `terminal-ui`. |

## Request lifecycle

1. **Portal call and option decoding.** `BackendInterface` exports the
   `org.freedesktop.impl.portal.FileChooser` interface at
   `/org/freedesktop/portal/desktop`, with `OpenFile` and `SaveFile` methods.
   The backend converts the D-Bus arguments and supported option values into a
   `PortalRequest`. It assigns a random request ID, normalizes filters and
   choices, and decodes path options from the portal's NUL-terminated Unix
   byte arrays. Known option values with an invalid D-Bus type or malformed
   path encoding fail before any process is started.

2. **Request admission and validation.** `BackendService` rejects a request
   when its D-Bus handle is already active or when all configured request
   permits are in use; it does not queue calls waiting for capacity. The
   service validates request text, IDs, filter and choice references, path
   shape, and mode-specific constraints. `SaveFile` cannot request multiple,
   directory, or writable selection. `OpenFile` may request one or multiple
   files or directories.

3. **Operation normalization and routing.** `RequestOperation::from_request`
   maps the portal mode and the `multiple` / `directory` flags to one exact
   operation:

   | Portal request | Operation |
   | --- | --- |
   | One file | `open-file` |
   | Multiple files | `open-multiple-files` |
   | One directory | `open-directory` |
   | Multiple directories | `open-multiple-directories` |
   | Save a file (directory-selection stage) | `save-directory` |

   `CompositePipeline` first checks the explicit managed app ID registry. A
   configured managed app is sent only to its app-instance provider; a missing
   or offline instance is an error and never falls back to the host terminal.
   Other applications use `BackendRuntime`, whose `ExactOperationRouter`
   looks up only the normalized operation. A route miss is an error; a route
   for `open-directory` is not used for `open-multiple-directories`.

4. **Host chooser start directory and session creation.** The daemon chooses the
   parent of a valid requested `current_file` first, then a valid
   `current_folder`, otherwise the startup-resolved configured fallback
   (`home` or `current`). It creates a private session channel and launches
   the configured host terminal with the helper executable, formatted title,
   and bootstrap-file path. The title combines `title_format` and the portal
   title, removes control characters, and is capped at 160 characters.
   Launcher and executor commands are argument vectors. Neither is
   interpreted by a shell.

5. **Helper attachment and manager choice.** The helper accepts only
   `--session-bootstrap PATH`, attaches to the session channel, and receives an
   `ExecuteTask` containing the validated request, ordered executor
   candidates, chooser settings, and limits. It does not read configuration
   or reconstruct defaults from its own environment. With one candidate it
   starts that command directly; with several, it presents a numbered menu.
   An empty candidate list is treated as an invalid task.

6. **Manager execution and path parsing.** The helper starts the chosen
   executor directly, sets its working directory to the resolved start
   directory, and inherits the terminal's standard streams. The manager must
   write its selection to the private `{result_file}` path. The helper removes
   any stale result file before launch. A successful command must exit `0`
   and produce a regular, non-empty result file containing absolute Unix path
   bytes, with a NUL byte after every path, including the last one. Exit `1`
   with a missing or empty file means cancellation. Other exit statuses,
   malformed data, relative paths, excessive output, or a mismatch between
   exit status and file content are failures. The result read is capped at 16
   MiB; configured path-count and path-byte limits are applied while parsing.

7. **Terminal prompts and helper-side validation.** For successful manager
   output, the helper prompts for a portal filter and each portal choice, then
   validates the selection before sending it. Filter rules are passed through
   as portal metadata: this helper presents the filter names and returns the
   selected filter, but does not translate filter rules into manager-specific
   filtering behavior. Choice IDs and values must match the request.

   For a save request, the manager selects exactly one existing directory.
   The helper proposes `current_name`, or the basename of `current_file` when
   it can be represented as text, and prompts for a name. It accepts a single
   filename within the selected directory, rejects path traversal and
   absolute names, and asks before replacing an existing regular file. It
   returns the proposed target path; it does not create or write the file.

8. **Daemon-side validation and portal response.** The daemon validates the
   helper result again. It deduplicates identical paths while preserving the
   first occurrence, checks count and absolute-path requirements, verifies
   that open selections exist and have the requested file/directory type,
   validates save targets, and checks filters, choices, and the requested
   writable value. It converts paths to local `file://` URIs and encodes the
   portal response. Success uses response code `0`; cancellation uses `1`;
   invalid requests, route misses, launch failures, and invalid results use
   error code `2`.

## Data and validation boundaries

`LocalPath` stores a `PathBuf` and serializes its Unix bytes as a CBOR byte
string. It does not require UTF-8, so spaces, newlines, and non-UTF-8 file
names survive the manager protocol and helper IPC without lossy conversion.
NUL is rejected because it cannot be part of a Unix path and is reserved as
the record separator in manager output. `file_uri()` performs the final URI
encoding after the path passes validation.

Validation happens at more than one boundary by design. The backend validates
the incoming portal request before routing. The helper validates the request
it receives and checks manager output before returning it. Managed apps use
their `GrantVerifier` before constructing a grant-bound selection. The backend
then applies common validation to both result types, applies filesystem
`metadata` and file/directory checks only to host paths, and independently
checks the current request ID on granted results before a portal success
response.

The manager result contract is deliberately small and manager-independent:

| Exit status | Result file | Interpretation |
| --- | --- | --- |
| `0` | Regular, non-empty file with valid NUL-terminated absolute paths | Selection |
| `1` | Missing or empty | Cancellation |
| Any other status | Any content | Failure |

Output paths must refer to existing regular files for file-open requests and
existing directories for directory-open requests. For save requests the
manager returns an existing directory, after which the helper builds the
target file path. The manager is a user-configured process with the user's
normal privileges; this protocol does not sandbox it.

## Session channel and process lifetime

Each request gets its own session directory below `$XDG_RUNTIME_DIR`, with a
Unix socket and a bootstrap file. The implementation checks that the runtime
directory is owned by the effective user and has mode `0700`; the private
root and session directory use the same mode. The socket and bootstrap file
use mode `0600`. The bootstrap document contains the endpoint, request and
session IDs, a random 32-byte one-time credential, the configured log level,
and the IPC limits. Only the bootstrap path is passed on the terminal command
line.

Both channel peers check Unix peer credentials and require the same effective
UID. The helper presents the one-time credential when attaching. Messages are
CBOR payloads prefixed by a four-byte big-endian length, bounded by
`session_channel.max_frame_bytes`, and carry both session and request IDs.
The allowed exchange is attach, task, then result. Unexpected message order,
wrong IDs, invalid bootstrap metadata, oversized frames, and timeouts fail the
request. The daemon removes the session directory when the channel is dropped;
the helper removes its per-request result workspace when its task ends.

The daemon and helper create a request span with the same portal request ID
and normalized operation. This lets logs from both processes be correlated
without transferring log settings in launcher arguments or environment
variables.

`request_start_timeout_ms` bounds how long the daemon waits for the helper to
attach. `ipc_timeout_ms` bounds individual IPC steps. A nonzero
`interaction_timeout_ms` bounds the helper's wait for its final result,
including manager activity and prompts; `0` disables that overall interaction
timeout. The daemon also monitors the terminal process. If it exits before
returning a result, the backend allows a short drain for a final IPC message,
then reports a helper-exit failure. The terminal is launched with disconnected
standard streams; the terminal itself provides the interactive TTY used by
the helper and manager.

## Configuration and extension points

The daemon loads and validates one configuration snapshot at startup. Unknown
fields are rejected. At least one executor and exactly one `host` execution
location are required by the current config validator. Routes name exact
operations and known executor IDs; entries for one operation can list several
executors to offer a per-request menu. Configuration changes require a daemon
restart.

The main runtime defaults are four parallel portal requests, a 10-second
helper-start window, a 5-second timeout for each IPC step, and no overall
interaction timeout. The default result limits are 256 paths and 4096 bytes
per path; the CBOR frame limit defaults to 1 MiB. The configuration reference
documents accepted ranges and all other settings.

The code exposes interfaces for the main replaceable boundaries:

- `RequestRouter` selects executor IDs from a route table. The current
  implementation is `ExactOperationRouter`.
- `SessionChannelFactory` creates the per-request task/result channel. The
  current implementation is `UnixSessionChannelFactory`.
- `ExecutionLocation` launches the helper in a location. The registry and
  placement types support that boundary, while configuration currently
  validates only the `host` location.
- `RequestPipeline` lets the D-Bus-facing service delegate request execution;
  `BackendRuntime` implements the host pipeline and `CompositePipeline`
  dispatches configured managed app IDs. `Daemon::run_with_pipeline_factory`
  gives downstream code the initialized host pipeline and installs the
  returned pipeline in `BackendService`; the regular CLI path uses the host
  pipeline directly.

A downstream can build its provider registry before startup, then compose it
with the host pipeline in the factory:

```rust,ignore
let mut registry = ManagedProviderRegistry::default();
registry.register_provider(app_id, Arc::new(provider))?;

Daemon::run_with_pipeline_factory(&logger, move |host| {
    Arc::new(registry.compose(host))
})
.await?;
```

The provider receives an `Arc<dyn AppInstanceChannel>`. The built-in
`UnixAppInstanceChannel` implements that boundary; downstream code can
implement the same trait for another app-instance transport. A wrapper should
delegate non-managed app IDs to the supplied host pipeline. Managed IDs stay
explicit: a missing or offline provider is an error and cannot fall back to
the host chooser.

On the app side, `ManagedAppSession` combines a `ChooserApi` with an
`Arc<dyn GrantVerifier>`. The verifier checks and maps selected paths before
the session creates a request-bound granted selection. Grant verification
stays in the app process, where sandbox-visible paths can be checked. The
daemon's `BackendService` performs common structural and request-ID validation
for granted results and host-path validation for host results before encoding
either response.

This keeps portal handling independent of each manager's CLI. Adding a
manager normally means supplying an executable wrapper that accepts the
configured placeholders and emits `nul-paths-v1` output, then adding its ID to
the desired routes. See [File manager support](support.md) for adapter
examples and [Configuration](config.md) for exact fields and limits.

## Current behavioral boundaries

The terminal UI displays the request title and application ID. The
`parent_window`, `modal`, and `accept_label` values do not create a native
window relationship or alter terminal prompts. `writable` is returned with a
successful `OpenFile` response when requested; it does not change route
selection, file permissions, or file contents. Save requests return a
proposed target URI only; the application remains responsible for creating
or writing the file.
