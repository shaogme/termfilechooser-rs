# Tests and verification

This document describes the automated checks in the repository, what each
layer exercises, and what it does not establish. The checks range from local
Rust tests to NixOS virtual-machine tests that call the portal over D-Bus.
The component boundaries follow the architecture in [Design](design.md),
and manager fixture behavior follows the contract in
[File manager support](support.md).

## Quick commands

Run the Rust unit and integration tests on a Linux development machine with
Rust and Cargo 1.89 or newer:

```sh
cargo test --workspace --all-targets --all-features
```

Run the repository's local formatting, lint, test, and Rust policy checks:

```sh
make verify
```

`make verify` also runs `cargo cop --all-targets --all-features --workspace`;
install `cargo-cop` first if it is not available. The project agent
instructions recommend `cargo binstall cargo-cop` when `cargo-binstall` is
available, otherwise use `cargo install cargo-cop`.

Run the full acceptance sequence, including wrapper, staged deployment, and
NixOS VM checks:

```sh
make acceptance
```

The NixOS checks need `nix-build` and `npins`. The checked-in acceptance shell
can provide the Rust and helper tools when entered through Nix, but the VM
checks still need a working Nix installation capable of running the tests.

## Rust unit and integration tests

The workspace tests use temporary files, directories, fake commands, and Unix
sockets. They do not need a running desktop portal, a graphical session, or a
real terminal file manager. Run the suite from the repository root with the
quick command above. To focus on one crate, use, for example:

```sh
cargo test -p termfilechooser-domain
cargo test -p termfilechooser-config
cargo test -p termfilechooser-routing-protocol
cargo test -p termfilechooser-session-channel
cargo test -p termfilechooser-execution-location
cargo test -p termfilechooser-manager
cargo test -p termfilechooser-terminal-ui
cargo test -p termfilechooser-backend
```

The crate-level tests cover these boundaries:

| Area | Source location | Coverage |
| --- | --- | --- |
| Request and result rules | `crates/domain/src/request.rs`, `result.rs` | Valid and invalid open/save request shapes, including multiple-directory opens; absolute, NUL-free request paths; filter and choice IDs and references; file versus directory results; result count and duplicate handling; save targets that may not exist yet; returned filter and choice validation; exact writable values for open results and omitted writable values for save results; and response codes that only expose results on success. |
| Unix paths and URI conversion | `crates/domain/src/path.rs` | Preservation of non-UTF-8 path bytes, rejection of NUL bytes, and percent encoding of URI delimiters and non-UTF-8 bytes. |
| Configuration | `crates/config/src/config.rs` | Parsing the checked-in example, executor ordering, supported schema version, exact route tables, unknown executor and location rejection, old schema rejection, unique IDs and sort orders, placeholder validation, and invalid display names. |
| Logging | `crates/logging/src/lib.rs`, `crates/daemon/tests/logging_output.rs`, `crates/config/src/config.rs` | Validation of all five log levels, default `info`, dynamic logger level updates, stderr routing, ANSI-free target and request span fields, and help output remaining on stdout. |
| Request routing | `crates/routing-protocol/src/lib.rs` | Exact operation matching, ordered candidates, and explicit route misses without fallback to a related operation. |
| Session channel | `crates/session-channel/src/lib.rs`, `app_instance.rs` | Typed helper Attach, ExecuteTask, and ExecutionResult messages; private bootstrap permissions; same-UID peers; one-time helper credentials; log-level validation; dual helper IDs; message order; CBOR limits; end-to-end helper exchange; app registration identity and capabilities; per-request credentials and response replay binding; request/instance ID checks; non-UTF-8 request and result paths; grant failure; deadline timeout and cancellation; and cleanup on shutdown. |
| Execution location | `crates/execution-location/src/lib.rs` | Placement lookup and host launcher rejection of unsupported placeholders. |
| Manager process and result contract | `crates/manager/src/adapter.rs` | Operation argument expansion and byte paths; single and multiple NUL-delimited results; exit-status/cancellation agreement; malformed, absent, stale, non-regular, and oversized result files; path count and byte-length limits; and command-start errors. |
| Terminal UI and prompts | `crates/terminal-ui/src/chooser.rs`, `run.rs`, `prompt.rs` | Public chooser driver and interaction API; complete filter and choice values; writable result semantics; Yazi-driver boundary; app-side grant verifier ordering; save-name traversal checks and overwrite handling; exact operation normalization; manager selection and cancellation. |
| Backend request handling | `crates/backend/src/options.rs`, `response.rs`, `service.rs`, `managed.rs`, `runtime.rs` | Portal option decoding and response encoding; cancellation and empty errors; duplicate handles and concurrency limits; host versus granted result validation; request-bound grant checks; app ID allowlisting; duplicate provider rejection; and no host fallback for missing or offline managed providers. |
| Daemon pipeline factory | `crates/daemon/src/runtime.rs` | The factory is called once after host runtime construction; a wrapper can delegate ordinary requests to the host and return a grant-bound managed result; the identity factory preserves the default CLI host pipeline. Backend tests cover missing/offline provider failures without host fallback and common validation for host and granted results. |

The session-channel crate includes end-to-end Unix transport tests. They run
a helper client and daemon channel through Attach, ExecuteTask, and
ExecutionResult using a private bootstrap file, and verify that the IPC
timeout does not cap an interaction when its timeout is disabled. The other
Rust tests are unit tests in their respective source files.

The Rust suite checks components and their local contracts. The separate
deployment checks below exercise D-Bus activation, portal selection, and
installed artifacts at process boundaries.

The app-instance tests use a local Unix socket to exercise registration,
authenticated request exchange, app-visible non-UTF-8 result paths, grant
failure, deadline cancellation, and request/instance ID binding. Backend tests
exercise managed routing directly and confirm that an offline or missing app
instance never invokes the host pipeline. The app-side chooser tests cover
SaveFile target naming without creating the target.

## Formatting, linting, and policy checks

The commands run by `make verify` are:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features --workspace -- -D warnings
cargo test --workspace --all-targets --all-features
cargo cop --all-targets --all-features --workspace
```

Formatting checks rustfmt output without changing files. Clippy treats
warnings as errors. `cargo cop` applies the repository's configured Rust
policy checks from `cargo-cop.toml`. These checks do not replace the D-Bus or
VM acceptance layers.

## Manager wrapper contract checks

Run the wrapper tests independently with:

```sh
scripts/manager-vm/test-wrappers.sh
```

This is a local shell test. It supplies a fake manager executable to the
Yazi and ranger adapter scripts and exercises
[`native-to-nul.py`](../scripts/manager-vm/native-to-nul.py). It does not launch
the installed Yazi or ranger applications. It checks:

- Conversion of single-file, multiple-file, single-directory,
  multiple-directory, and save-directory selections into absolute,
  NUL-terminated `nul-paths-v1` results, including paths with spaces, `#`, and
  `$` characters.
- The wrapper cancellation status and removal of stale output.
- Rejection of empty output, manager failure, relative and missing paths,
  wrong file or directory types, excess path count, and overlong paths. The
  multiple-directory converter checks that every result is a directory.
- Rejection of a path containing a newline when the manager's native output
  is newline-delimited. That output cannot represent such a path
  unambiguously, so the fixture confirms rejection instead of claiming
  newline-path support.

The Yazi and ranger scripts under `scripts/manager-vm` are acceptance-test
fixtures. They demonstrate manager CLI adaptation and are not installed as
end-user wrappers. The manager protocol and its requirements are documented
in [File manager support](support.md).

## Staged deployment and D-Bus smoke check

Run the staged install check with:

```sh
make check-deployment
```

The script builds release binaries, checks the example configuration, stages
an installation under a temporary prefix, and checks the portal descriptor,
D-Bus service file, manual, and installed documentation. In a private
session bus it asks D-Bus to activate the service, checks the owner and
process ID, then calls `OpenFile` and `SaveFile` directly on the backend.
Those two calls are expected to return error responses with empty result
maps: the staged configuration uses a deliberately unavailable probe
manager. This is an activation and packaging smoke test, not a successful
interactive selection test.

The script needs Cargo, `make`, `install`, `rg`, `dbus-run-session`,
`dbus-send`, and `gdbus`. When a required helper is missing it attempts to
enter `nix/acceptance-shell.nix` through `nix-shell`.

## NixOS portal integration test

Run the generic portal integration test with:

```sh
make check-deployment-vm
```

This builds and runs [`nix/vm-test.nix`](../nix/vm-test.nix) as a NixOS VM.
It checks the packaged example configuration and installed manual and
support documentation, starts the portal backend in a session with
`xdg-desktop-portal`, and sends `OpenFile` and `SaveFile` requests through a
small GLib portal client. A test terminal launcher and chooser command return
file, save, and multiple-directory fixture paths. The client checks the
returned URIs, and the probe checks that request session directories are
removed and that SaveFile did not create the proposed target.

This test uses a generic fake chooser. It verifies the portal-to-backend-to-
helper path and packaging in a VM, not a particular manager's native command
line.

## Real-manager NixOS integration test

Run the real-manager test with:

```sh
make check-manager-vm
```

This builds and runs [`nix/manager-vm-test.nix`](../nix/manager-vm-test.nix)
as a NixOS VM with Yazi, ranger, a pseudo-terminal launcher, and the portal
client probe. Its scripted scenarios check:

| Scenario | Behavior checked |
| --- | --- |
| `yazi-single`, `ranger-single` | The manager menu appears for file-open requests supported by both adapters, the chosen manager runs, and the portal returns the expected URI. |
| `yazi-multiple`, `open-multiple-files` | Both adapters can return two file URIs for a multiple-file request, with the scripted manager choice selecting Yazi or ranger. |
| `open-directory` | The directory-capable ranger adapter is selected from the menu and returns the selected directory URI. |
| `open-multiple-directories` | A deterministic executor returns two directory URIs. The exact route names only that executor; ranger does not appear in a manager menu. |
| `save-file` | Ranger selects the destination directory, the UI proposes the requested name, and the backend returns the target URI without creating the file. |
| `cancel-menu`, `cancel-manager` | Cancelling before manager launch and cancelling inside a launched manager both return cancellation. |
| `writable-open` | The backend FileChooser D-Bus method launches Yazi with the same `open-file` operation as an ordinary open, completes selection, and returns the expected URI with `writable=true`. Unit tests verify explicit `writable=false` results for ordinary opens and omission for SaveFile. |

The probe also checks which manager marker was written, captures pseudo-
terminal transcripts, records the tested Nixpkgs/Yazi/ranger versions, and
checks request-session cleanup after each scenario. Fixtures include spaces
and shell metacharacters in paths. Newline-path rejection is covered by the
offline wrapper contract test above; the native manager format used here is
line-based and does not prove support for newline-containing path names.

## Full acceptance sequence

`make acceptance` runs the following checks in order:

1. `cargo fmt --all -- --check`.
2. Clippy for all workspace targets and features, with warnings denied.
3. The full Rust workspace test suite.
4. `cargo cop` when the `cargo-cop` executable is installed. This script
   skips this step if it is absent; `make verify` requires it.
5. The fake-manager wrapper contract checks.
6. The staged deployment and D-Bus smoke check.
7. The generic NixOS portal integration test.
8. The real-manager NixOS integration test.

Use the individual commands above when iterating on one layer. The complete
acceptance sequence can take substantially longer because it builds and runs
two virtual machines.

## Continuous integration

The GitHub Actions workflow in
[`ci.yml`](../.github/workflows/ci.yml) runs on pushes, pull requests, and
manual dispatches. It uses stable Rust on both x86_64 and aarch64 Ubuntu
runners, installs `cargo-cop`, then runs formatting, Clippy, the workspace
test suite, and `cargo cop`. It also builds the release archive and uploads
the archive and its SHA-256 file for each architecture.

The CI workflow does not run the NixOS VM acceptance checks. Use
`make acceptance` to run those checks as well.

## License scope

The repository's original source, documentation, and fixtures are subject to
the project terms in [LICENSE](../LICENSE); separately licensed third-party
material may have different terms. Running these tests verifies behavior and
packaging, not licensing status.
