# Logging

The daemon and `termfilechooser-ui` use the shared `termfilechooser-logging`
crate. Project events are formatted with a timestamp, severity, target, span
fields, and message, then written to standard error without ANSI color.

The daemon initializes the logger at `error` before parsing startup options.
After loading a valid configuration, it applies `[general].log_level`.
`--help`, `--version`, and successful `--check-config` output stay on standard
output. The helper also starts at `error`; after attaching to a session, it
applies the level stored in that request's private bootstrap document.
Invalid and missing bootstrap levels are rejected.

## Levels

| Level | Events |
| --- | --- |
| `error` | Internal failures that stop a request or process. |
| `warn` | No route, invalid portal input, overloaded requests, and rejected manager results. |
| `info` | Daemon startup, configuration load, bus registration, and shutdown. |
| `debug` | Request routing, manager selection, helper launch, and request completion. |
| `trace` | Session attachment and message phases. |

The default is `info`. The configuration is the only level source; the logger
does not read `RUST_LOG`. Daemon and helper request spans carry the same portal
request ID and normalized operation so their events can be correlated across
processes.

## Privacy and output boundaries

Project events may include request IDs, normalized operations, phase names,
counts, elapsed time, error categories, and operating-system error kinds.
They do not include portal titles, application IDs, selected paths, raw
options, manager argument vectors, bootstrap paths, session credentials,
frame payloads, or result-file bytes.

The UI's menu, prompts, title, and confirmation text remain standard-output
interaction. Configured manager processes continue to inherit terminal input,
output, and error streams. Their output is not formatted or filtered by the
project logger.
