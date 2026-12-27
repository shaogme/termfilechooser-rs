# File manager support

`termfilechooser-rs` connects the XDG FileChooser portal to external terminal
file managers through small commands configured by the user. The portal
backend does not embed a file manager or guess how a manager's command-line
interface works. A configured command, usually a wrapper script, translates
the request into the manager's CLI and translates its selection into the
`nul-paths-v1` result format described below.

This approach works with Yazi, ranger, and other managers that can open at a
requested directory and write or expose the selected path or paths. See the
[configuration reference](config.md) for all settings and validation rules.
This guide assumes the portal backend and a terminal launcher are already
installed and selected; see the [`termfilechooser-rs(7)` manual](../man/termfilechooser-rs.7)
for portal setup.

## How a manager is started

The daemon route table selects exact executor IDs before opening a session.
If one executor is routed, its command runs directly. If several are routed,
the helper shows a numbered menu in the terminal. The choice is made for
that request only.

The helper starts the configured command directly as an argument vector. It
does not start a shell. The manager command runs with the request's start
directory as its current working directory and inherits the terminal's
standard input, output, and error streams.

The command can use these placeholders in any argument:

| Placeholder | Value |
| --- | --- |
| `{operation}` | `open-file`, `open-multiple-files`, `open-directory`, `open-multiple-directories`, or `save-directory`. |
| `{start_directory}` | The initial directory chosen for the portal request. |
| `{result_file}` | A private per-request file where the wrapper must write the selected path or paths. |

The values remain individual arguments after expansion. Do not add shell
quoting around placeholders or expect `$HOME`, `~`, pipes, redirections, or
wildcards in `command` to be interpreted. Use a wrapper executable when shell
logic or manager-specific argument handling is needed. The wrapper's path
should be explicit, and the file must be executable.

The daemon resolves the start directory. It uses the parent directory of the
portal's requested current file when that parent exists, then the requested
current folder when it exists as a directory. Otherwise it uses the startup
snapshot of `$HOME` when `chooser.initial_directory = "home"`, then the
daemon's working directory.

## App-sandbox integration

An application that needs paths from its own sandbox can run the chooser and
grant verifier in its app process, then return a grant-bound result through a
managed provider. This uses a separate startup seam from the configured host
manager routes; it does not add daemon configuration.

In the daemon process, build the app-instance channel and provider before
starting the service. Pass a factory to `Daemon::run_with_pipeline_factory`
that composes the managed registry with the initialized host pipeline:

```rust,ignore
let channel: Arc<dyn AppInstanceChannel> =
    Arc::new(UnixAppInstanceChannel::new(endpoint));
let provider = Arc::new(ManagedAppProvider::new(
    identity.clone(),
    channel,
    request_timeout,
));
let mut registry = ManagedProviderRegistry::default();
registry.register_provider(identity.app_id(), provider)?;

Daemon::run_with_pipeline_factory(&logger, move |host| {
    Arc::new(registry.compose(host))
})
.await?;
```

`UnixAppInstanceChannel` is the built-in adapter. A downstream can implement
`AppInstanceChannel` when it uses an inherited socket or a connection broker;
the provider registry and factory do not depend on the concrete transport.
Keep managed IDs explicit. If an ID is marked managed but has no online
provider, the request fails and does not fall back to the host chooser.

In the app process, construct `ChooserApi` with the app's chooser driver and
interaction implementation, then give it to `ManagedAppSession` with an
`Arc<dyn GrantVerifier>` and the selection limits. Serve that session through
`AppInstanceServer`. The grant verifier checks and maps selected paths before
the session creates a request-bound granted selection. Keep that verifier on
the app side, where it can check the app's grants and map sandbox-visible
paths. The backend still validates the request ID and common result shape
before encoding the response, but it does not require granted paths to exist
in the host filesystem.

The normal daemon CLI startup uses the initialized host runtime unchanged.
The downstream factory is called once per service startup, after the host
runtime is ready and before the portal interface is registered.

## Requests and routes

Add an explicit `[[routes]]` entry for each operation an executor can handle.
The route miss is an error; the daemon does not fall back to a related
operation.

| Portal request | Route operation | Wrapper must return |
| --- | --- | --- |
| Open one file | `open-file` | One existing regular file. |
| Open multiple files | `open-multiple-files` | One or more existing regular files. |
| Open a directory | `open-directory` | One existing directory. |
| Open multiple directories | `open-multiple-directories` | One or more existing directories. |
| Save a file | `save-directory` | One existing directory. The helper then asks for a file name and, if needed, confirms replacement. |

Matching is exact: a route for one directory does not qualify for
multiple-directory selection. The daemon orders executor candidates by
`sort_order`. For a save request, the executor selects the destination
directory only; the helper builds the target path and the backend does not
create or write the file.

The `writable` option on an `OpenFile` request does not change the route or
operation passed to the wrapper. The backend success response includes the
requested value, while the `nul-paths-v1` selection format stays the same.
This value does not change filesystem permissions or cause the helper to
modify the selected file.

## The `nul-paths-v1` result contract

The configured command must write its result to `{result_file}`. Writing
selected paths to stdout is not sufficient. The result file must be a regular
file containing absolute Unix path bytes. End every path, including the last
one, with a NUL byte (`0x00`):

```text
/home/alice/report.txt\0/home/alice/notes.txt\0
```

This is a byte-oriented format. It supports spaces, tabs, newlines, and
non-UTF-8 bytes in path names. NUL itself cannot occur in a Unix path. Any
manager-native format that cannot represent a path losslessly needs a clear
limitation. Reject malformed output that can be detected; prefer a manager
output mode with escaping or NUL separators when available.

The exit status and result file must agree:

| Exit status | Result file | Portal meaning |
| --- | --- | --- |
| `0` | Present, non-empty, and contains one or more valid NUL-terminated paths. | Selection succeeded. |
| `1` | Missing or empty. | User cancelled. |
| Any other status | Ignored as a selection. | Manager request failed. |

An empty result with status `0`, a non-empty result with status `1`, a missing
file after status `0`, a non-absolute path, or a path of the wrong type is an
error. The helper removes any old result file before it runs the manager.
Selected paths must exist for open requests. A save request's selected
directory must exist; the helper separately validates the proposed file path.

The default limits are 256 returned paths for either multiple-selection
operation and 4096 bytes per path. They can be changed under `[limits]`
(`max_uri_count` and `max_path_bytes`). Result reads are capped at 16 MiB. The
backend validates the paths again before returning local `file://` URIs to the
portal client.

## Yazi

The repository's Yazi adapter invokes the chooser output option and starts
Yazi in the requested directory:

```sh
yazi --chooser-file "$native_file" -- "$start_directory"
```

It supports single and multiple file opens. Its corresponding manager entry
can be configured as:

```toml
[[executors]]
id = "yazi"
display_name = "Yazi"
sort_order = 10
command = [
  "/home/alice/.local/bin/termfilechooser-yazi",
  "{operation}",
  "{start_directory}",
  "{result_file}",
]

[[routes]]
operation = "open-file"
executors = ["yazi"]

[[routes]]
operation = "open-multiple-files"
executors = ["yazi"]
```

The wrapper maps `open-file` and `open-multiple-files` to Yazi's chooser-file
mode, then converts the native chooser file to the NUL format. The repository
acceptance adapter has no directory routes. Add
`open-directory` or `open-multiple-directories` only if your installed Yazi
version or an additional wrapper can return the matching number and kind of
directories.

## ranger

The repository's ranger adapter maps request types to ranger's chooser
options, starts ranger in the requested directory, and converts its native
output:

```sh
# One file
ranger --clean --choosefile="$native_file" -- "$start_directory"

# Multiple files
ranger --clean --choosefiles="$native_file" -- "$start_directory"

# Directory selection, including the directory step of SaveFile
ranger --clean --choosedir="$native_file" -- "$start_directory"
```

An example configuration is:

```toml
[[executors]]
id = "ranger"
display_name = "ranger"
sort_order = 20
command = [
  "/home/alice/.local/bin/termfilechooser-ranger",
  "{operation}",
  "{start_directory}",
  "{result_file}",
]

[[routes]]
operation = "open-file"
executors = ["ranger"]

[[routes]]
operation = "open-multiple-files"
executors = ["ranger"]

[[routes]]
operation = "open-directory"
executors = ["ranger"]

[[routes]]
operation = "save-directory"
executors = ["ranger"]
```

If both example entries are installed, put both IDs in the `open-file` and
`open-multiple-files` routes to display the manager menu. Directory-open and
save routes can name ranger alone, so it starts without that menu.

For `save-directory`, ranger chooses a directory. After ranger exits, the
helper prompts for the output file name and asks before replacing an existing
regular file. Ranger's native chooser options and Yazi's CLI can vary by
installed version; check the installed manager's help if an option is
unavailable.

## Adapting another manager

Implement a wrapper with three positional arguments:

```text
wrapper OPERATION START_DIRECTORY RESULT_FILE
```

The wrapper should:

1. Reject an operation that the wrapper does not support.
2. Start the manager at `START_DIRECTORY`, using its native output mechanism.
3. Treat an explicit user cancellation as exit status `1` and leave
   `RESULT_FILE` missing or empty.
4. On a selection, validate and convert the manager's output to absolute path
   bytes, one NUL-terminated record per selected path, then exit `0`.
5. Exit with any other status on a manager error or invalid output, and write
   diagnostics to stderr.

Write the final result atomically when practical: create a temporary file in
the result file's directory, write all NUL-terminated paths, then rename it to
`RESULT_FILE`. Do not use newline-delimited text as the final protocol. Avoid
splitting a native manager result on newlines if that manager permits newline
characters in file names. A line-based native format cannot distinguish a
newline inside one path from a record separator unless it defines an escaping
rule; document that limitation if no lossless output mode exists.

The command entry can then be added to `config.toml`:

```toml
[[executors]]
id = "my-manager"
display_name = "My manager"
sort_order = 30
command = ["/home/alice/.local/bin/my-manager-portal", "{operation}", "{start_directory}", "{result_file}"]

[[routes]]
operation = "open-file"
executors = ["my-manager"]
```

Use a unique lowercase ID containing only ASCII letters, digits, `-`, and
`_`. `sort_order` must also be unique; smaller values appear earlier in the
manager menu. A command must include `{result_file}` at least once.

## Repository adapters and validation

The manager-specific scripts in [`scripts/manager-vm`](../scripts/manager-vm)
are used by the repository's NixOS acceptance test. The Yazi and ranger
scripts show the native CLI mapping and result conversion. The acceptance
route table includes ranger for single-directory requests but excludes it
from multiple-directory requests. A
separate deterministic fixture tests multiple-directory selection. These
scripts depend on the test environment to provide `TFC_VM_CONVERTER` and
related variables, so they are acceptance fixtures rather than installed,
end-user wrappers. The converter in
[`native-to-nul.py`](../scripts/manager-vm/native-to-nul.py) validates output
by operation, including path count, path length, path type, and atomic
NUL-format output.

The NixOS acceptance setup wires both managers through those adapters in
[`manager-vm-test.nix`](../nix/manager-vm-test.nix). It exercises Yazi file
selection and ranger file, multiple-file, directory, and save-directory
requests. A deterministic helper returns two existing directories for an
`open-multiple-directories` portal request, and that route names only the
dedicated fixture. Its newline-path check is deliberately a rejection: the native
newline-separated output cannot unambiguously carry such a path.

After installing your wrapper and editing the configuration, validate the
file and restart the daemon so it reloads the settings:

```sh
termfilechooser-daemon --check-config \
  "$HOME/.config/termfilechooser-rs/config.toml"
```

Then try each operation you routed from an application that uses the
portal. Include paths with spaces and shell metacharacters. If the manager's
native format is line-based, test its newline-path behavior and document that
limitation unless it has an escaping rule. For route definitions, defaults,
and all limits, see [Configuration](config.md).
