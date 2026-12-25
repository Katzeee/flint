# flint

flint connects running applications to a shared code-execution service, with a desktop window, system tray, and CLI in one executable.

To build Flint from source, follow [Development environment and first build](docs/development.md). To change its implementation or tests, follow the [contribution guide](docs/contributing.md).

## Run flint

On Windows, install WebView2 and the Microsoft Visual C++ x64 runtime. Put flint.exe on PATH or invoke its full path.

Opening flint without arguments starts or reuses the backend and opens the desktop window. The desktop and backend run in separate processes. Closing the window hides it in the tray; stopping the backend leaves the desktop open. Settings provides backend startup and shutdown. Quitting the desktop leaves the backend running.

```text
flint
flint status --json
flint stop --json
```

All terminals and agent sessions for the same user share one local backend. Commands that need the backend start it automatically, and so does opening the desktop, including launching flint while the desktop already runs. `flint status` and the desktop's status display only observe it, so a stopped backend stays stopped until the next such command or launch. Stop refuses while executions are active and leaves host applications running. Submitted code is not automatically replayed after a communication failure.

Use `flint --help` or `flint <command> --help` for options. Commands find the local backend automatically; no endpoint selection is required.

Workflow records, runtime locks, logs, and the Bridge token every Bridge registration must present live in flint's local application-data directory. Completed records survive a backend restart.

### Backend ports

Flint listens on TCP port `26321` for Bridges and remote assistance, and falls back to an available OS-assigned port if `26321` is unavailable. Local control uses an ephemeral loopback port published inside Flint's runtime directory.

The desktop, CLI, `flint attach`, remote assistance invites, and local Bridges with no explicit port discover the running backend's active port automatically. **Settings → Remote Bridges** and `flint status` show the running backend's Bridge port for remote connections.

## Connect an application

Load the appropriate Bridge in the application you want to control. Follow the [Bridge guides](bridges/README.md) for host installation and connection instructions.

```text
flint apps --json
```

apps lists host applications in one place: instances connected to the backend and supported processes discovered on this machine. An entry has a `registration` while its Bridge is connected, exposing `execution_ready` (true when the execution channel is connected and the execution session is `ready` or `busy`), `session_state` (`starting`, `ready`, `busy`, `lost`, or `closed`), and `session_reason` when lost. It also has a `candidate` when discovery recognizes its process on this machine, whose `attachable` says whether attach can connect a Bridge. Discovery alone does not establish a connection. Process operations such as attach take an entry's `pid`; execution and detach take its `instance_id`.

Alternatively, on Windows, attach starts a Bridge (by in-process injection or a supervised Companion) and ensures a usable execution session:

```text
flint attach --pid <pid>
flint attach --pid <pid> --force
flint detach --instance-id <instance-id>
```

attach ensures the target process has a usable execution session and prints its apps entry. A host process runs at most one Bridge. When a Bridge is already attached, attach restarts a `lost` or `closed` session, applies updated settings when `ready`, or returns immediately without changing settings when `busy`. Pass `--force` to detach any existing Bridge/session first (including while `busy` or stuck). `flint detach` ends the execution session and disconnects or reclaims the Bridge without killing the host application (abandoning any in-flight execution and succeeding idempotently when already detached). Use the ID returned by attach for subsequent requests; it remains stable for the host process's lifetime. Pass `--host-kind` for a process discovery does not classify (such as a plain Python interpreter), and `--name` to label the instance. For supported hosts, in-host loading, and host-specific behavior, follow the Bridge guides above.

### Connect from another machine

The backend accepts Bridges from other machines on its Bridge port. Only this machine controls it. On first launch, Windows may ask whether to allow flint through the firewall. Allow it on networks where remote Bridges should connect. Every registration must present this user's Bridge token, which a Bridge on this machine reads automatically. Settings in the desktop lists this machine's network addresses and the port and copies the token. In the CLI, `flint status` lists the addresses and port. To print the token separately, run

```text
flint bridge token --json
```

In the remote application's Bridge connection settings, enter one of those addresses, the port, and the token. Remote applications appear in apps with their instance name, host kind, and PID; previews, focus, and attach act only on this machine's processes.

The desktop and the CLI share the backend's application discovery, inspection, and window switching. Use `flint apps info --help` and `flint apps focus --help` to inspect or focus a local application by PID. Information queries return process identity and window metadata without capturing an image. Request a preview explicitly when visual context is needed; image capture failure leaves the process information available and includes the reason. Minimized and headless processes remain discoverable. Inspection does not restore windows; window switching is an explicit action. Unity subprocesses (such as asset import workers) are internal editor processes and are excluded from discovery.

## Execute and inspect

Find a ready application with `flint apps`, create a workflow, and use the returned identifiers to submit code:

```text
flint workflows create --name "My task" --json
flint exec --instance-id <instance-id> --workflow-id <workflow-id> --code "print(1 + 1)" --json
flint exec get --workflow-id <workflow-id> --execution-id 0001 --view full --json
flint workflows --json
flint workflows get --workflow-id <workflow-id> --json
```

Submit code understood by the selected instance; the example above uses Python. For input selection and PowerShell multiline examples, see `flint exec --help`.

Reuse a workflow ID to group related executions. Omitting `--workflow-id` on `flint exec` appends to the built-in `default` (`Quick Run`) workflow, which is created lazily on first use and shared with desktop Quick Run.

`exec` waits for completion by default and includes `stdout` and `stderr` in its response once finished (including when finishing within `--timeout`). With `-d` / `--detach`, it returns `RUNNING` after submission; exit code 0 means the backend accepted the task. With `--timeout <duration>` (mutually exclusive with `-d`, must be `> 0`), it bounds only how long the client waits, returning `RUNNING` with `"timed_out": true` and exit code `124` without interrupting host execution. Flint does not promise interrupting host main-thread scripts; to recover from a stuck execution or lost host loop, use `flint detach --instance-id <id>` or `flint attach --pid <pid> --force`. Query an execution with `flint exec get` (`--workflow-id` defaults to `default`) to inspect async or timed-out runs, or pass `--view full` to include source code.

## Built-in Node shell & LAN remote assistance

Every running backend exposes its own machine as the `local` node with a built-in `shell` host (`flint apps --host shell`) so workflows can run workstation commands even when no DCC is open, sharing the exact same `flint exec` and workflow contract.

Two equal Flint backends on a private LAN can establish a temporary peer remote assistance session over pinned TLS 1.3 on the initiator's Bridge port. The helper connects outbound and opens no inbound ports.

```text
# Initiator (A)
flint remote invite --name "Alice" --json
flint remote wait --peer-id <peer-id> --json
flint nodes --json
flint apps --node <peer-id> --json
flint attach --node <peer-id> --pid <pid> --json
flint remote revoke --peer-id <peer-id> --json

# Helper (B) — pass invite via --stdin to keep secrets out of shell history
echo "<invite>" | flint remote inspect --stdin --json
echo "<invite>" | flint remote join --stdin --yes --json
flint remote pause --json
flint remote resume --json
flint remote activity --json
flint remote leave --json
```

All remote peer invites and credentials stay strictly in memory and are cleared when a backend stops or restarts.
