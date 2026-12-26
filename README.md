# termfilechooser-rs

> **License:** The project’s original material is covered by the custom
> Permissive No-Anthropic License. It grants broad royalty-free permissions to
> eligible users, while excluding Anthropic, PBC and specified related parties
> from ordinary use rights (subject to limited exceptions in the license).
> Third-party material may have separate terms. Read [LICENSE](LICENSE) before
> using or redistributing the project.

`termfilechooser-rs` is a Linux backend for the XDG Desktop Portal FileChooser
interface. It opens a terminal for file selection and delegates navigation to
an external, user-configured file manager command.

Applications continue to use the standard `org.freedesktop.portal.FileChooser`
API. When this backend is selected by `xdg-desktop-portal`, the daemon starts a
terminal and a small helper UI, which runs the configured manager command and
returns the selection to the application as local `file://` URIs.

## Features

- Implements the portal `OpenFile` and `SaveFile` methods.
- Supports opening one file, multiple files, one directory, or multiple
  directories when a configured manager declares the corresponding operation.
- For save requests, lets the manager choose a destination directory, then
  prompts for a file name and confirms replacement of an existing regular
  file. The backend returns the proposed path; it does not create or write the
  file.
- Handles portal-provided filter and choice options with terminal prompts.
- Lets you configure the terminal emulator, manager commands, startup
  directory, request limits, and timeouts.
- Preserves Unix path bytes through the manager and helper protocols, including
  non-UTF-8 file names.
- Keeps portal handling independent of manager-specific command-line syntax.

The project does not include a file manager or a graphical chooser. You must
configure at least one manager command that can implement the result protocol
described below.

## Requirements

- Linux with a session D-Bus and an `xdg-desktop-portal` implementation.
- Rust and Cargo 1.89 or newer, and `make`, to build from source.
- A terminal emulator. The default terminal launcher uses `xterm`.
- An executable wrapper or command for a terminal file manager, configured for
  the portal request types you want to support.

## Install from source

Clone the repository and install the binaries and portal metadata:

```sh
git clone https://github.com/shaogme/termfilechooser-rs
cd termfilechooser-rs
make
sudo make install
```

`make install` builds the release workspace and installs both
`termfilechooser-daemon` and `termfilechooser-ui`, the portal descriptor,
D-Bus activation service, example configuration, and manual pages. The default
prefix is `/usr/local`. To install under another prefix, for example `/usr`,
run:

```sh
sudo make PREFIX=/usr install
```

The daemon expects `termfilechooser-ui` beside the daemon executable, so keep
the two binaries in the same installation prefix. The example configuration
is installed as
`<prefix>/share/termfilechooser-rs/config.toml.example`;
installation does not create a user configuration file.

## Configure

Create the user configuration directory and copy the installed example. For a
default `/usr/local` installation:

```sh
mkdir -p "${XDG_CONFIG_HOME:-$HOME/.config}/termfilechooser-rs"
cp /usr/local/share/termfilechooser-rs/config.toml.example \
  "${XDG_CONFIG_HOME:-$HOME/.config}/termfilechooser-rs/config.toml"
```

Edit `config.toml` before starting the portal backend. In particular, replace
the example manager paths with an executable wrapper that exists on your
system. The daemon and each helper read this file when they start. Restart the
portal backend after changing it.

Here is a small configuration with one manager:

```toml
schema_version = 1

[terminal]
launcher = ["xterm", "-e", "{ui}", "--session", "{session}", "--title", "{title}"]

[chooser]
initial_directory = "home"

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

`command` is an argument vector, not a shell command line. The program is
started directly: shell quoting, `$HOME`, `~`, pipes, redirections, and glob
expansion are not interpreted. Use a wrapper script for manager-specific
arguments or shell logic. The available placeholders are:

| Placeholder | Expanded value |
| --- | --- |
| `{ui}` | The `termfilechooser-ui` executable installed beside the daemon. |
| `{session}` | The helper session identifier. |
| `{title}` | The formatted portal request title. |
| `{operation}` | `open-file`, `open-multiple-files`, `open-directory`, `open-multiple-directories`, or `save-directory`. |
| `{start_directory}` | The selected initial directory; the manager also runs with it as its working directory. |
| `{result_file}` | Private per-request file where the manager command must write its result. |

A manager needs `open-file` for single-file opens and `open-multiple-files`
for multiple-file opens. It needs `open-directory` for single-directory opens
and `open-multiple-directories` for multiple-directory opens. The two
multiple-selection capabilities also require their corresponding single
capability. A request only matches a manager that declares its exact
operation; `open-directory` alone does not qualify for a multiple-directory
request. `save-directory` handles the directory-selection stage of a save
request. If several configured managers match a request, the helper shows a
menu in ascending `sort_order`; if only one matches, it starts that command
directly.
Add `open-multiple-directories` together with `open-directory` only when the
configured wrapper can return several directories.

**Manager configuration and wrapper interface changed incompatibly.** Replace
`open-multiple`, `{intent}`, `{multiple}`, and the old four-argument wrapper
interface with the operation-based interface above. The configuration schema
remains version `1`, but old capabilities and placeholders are rejected.

### Manager result protocol

The command must write selected paths to `{result_file}`. Writing paths to
stdout is not enough. The file must contain absolute Unix path bytes, with a
NUL byte (`0x00`) after every path, including the last one:

```text
/home/alice/report.txt\0/home/alice/notes.txt\0
```

The format supports spaces, newlines, and non-UTF-8 bytes in paths. The
command's exit status and result file must agree:

| Exit status | Result file | Meaning |
| --- | --- | --- |
| `0` | A regular, non-empty file with one or more valid paths. | Selection succeeded. |
| `1` | Missing or empty. | User cancelled. |
| Any other status | Not treated as a selection. | Request failed. |

Malformed output, a missing result after status `0`, a non-absolute path, or a
path that does not match the requested type is an error. Open-file results
must refer to existing regular files; open-directory and save-directory
results must refer to existing directories. The helper removes a stale result
file before starting the command.

For the full schema, defaults, validation rules, and limits, see the
[configuration reference](docs/config.md). For wrapper examples and guidance
for Yazi, ranger, and other managers, see [file manager support](docs/support.md).
The repository’s Yazi and ranger scripts are acceptance-test fixtures; they
are not installed end-user wrappers.

## Select the portal backend

Configure your desktop portal preferences so `termfilechooser-rs` is preferred
for the FileChooser interface. For example, a `portals.conf` can contain:

```ini
[preferred]
org.freedesktop.impl.portal.FileChooser=termfilechooser-rs;gtk
```

The order is the fallback order: this selects `termfilechooser-rs` first and
`gtk` if it is unavailable. Place the file in the `xdg-desktop-portal`
configuration directory used by your desktop (commonly
`~/.config/xdg-desktop-portal/portals.conf`). The installation includes a
matching example at
`<prefix>/share/termfilechooser-rs/portals.conf.example`.

After editing the user configuration and portal preferences, restart the
`xdg-desktop-portal` service using the method provided by your desktop session
or log out and back in. The D-Bus activation service starts
`termfilechooser-daemon` when the portal selects this backend.

## Validate and inspect

Check the configuration file directly before restarting the portal service:

```sh
termfilechooser-daemon --check-config \
  "${XDG_CONFIG_HOME:-$HOME/.config}/termfilechooser-rs/config.toml"
```

Other supported daemon options are:

```sh
termfilechooser-daemon --version
termfilechooser-daemon --help
```

Configuration errors include the file path and a description of the invalid
setting. A missing file or a file without at least one `[[managers]]` entry
cannot start the backend.

## Supported behavior and limits

- Open requests can return a single file, multiple files, one directory, or
  multiple directories when the selected manager supports that operation.
- A save request selects a directory, proposes a name from the portal request
  when available, and otherwise prompts for one. Existing regular files
  require overwrite confirmation. No file is created or truncated.
- The terminal UI displays the request title and application ID. It does not
  attach to the portal's parent window; `modal` and `accept_label` do not
  change terminal behavior.
- OpenFile requests return the requested writable value in the successful
  backend response. Writable access does not change the manager operation or
  the selected file's filesystem permissions.
- The manager command runs as the user with inherited terminal streams. It is
  started without a shell, but the manager protocol is not a sandbox.

See [design and request lifecycle](docs/design.md) for the architecture and
validation details.

## Documentation

- [Configuration reference](docs/config.md)
- [File manager support and wrapper protocol](docs/support.md)
- [Design and request lifecycle](docs/design.md)
- [Tests and verification](docs/tests.md)
- [`termfilechooser-rs(7)` manual](man/termfilechooser-rs.7)
- [`termfilechooser-daemon(1)` manual](man/termfilechooser-daemon.1)
- [License](LICENSE)
