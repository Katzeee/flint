# Flint glossary

## Language

**Host application**:
A running application process whose own language runtime executes code submitted through Flint, such as Maya, 3ds Max, or a Python process.
_Avoid_: Host for a network address; use endpoint address.

**Host plugin**:
A host integration declared by a `host.toml` manifest and its adapter files, loaded by `HostRegistry` in `flint-hosts` from either the embedded built-in set or `<state_dir>/plugins/hosts/`. An application integration owns its process matching, runtime selection, and attach/install declarations; a standalone integration identifies a fixed source language. Recognizing a host does not imply that Flint can discover or attach it on the current platform. Bridge registration identifiers remain open strings, so independently loaded Bridges can identify hosts outside the registry.
_Avoid_: Language or runtime kind for this integration identity.

**Host identifier**:
The open string naming a host application's integration: a host kind for built-in integrations, or the identifier an independently loaded Bridge registers.
_Avoid_: Instance type, host type.

**App**:
A host application as listed by Flint: its registration, its discovered process, or both, joined by instance ID. It is the short product name for a host application in commands and the desktop.
_Avoid_: Instance for the listed application; an instance is its identity.

**Host runtime**:
The interpreter or managed runtime inside a host application that executes submitted code (such as CPython, Mono, or Lua). Its version is reported by a connected instance; a host adapter declares it on `ExecutionSession` when it differs from the Bridge's own platform runtime.
_Avoid_: Runtime without qualification.

**Companion environment**:
The managed runtime environment (declared by `env` under `[attach]` when `mode = "companion"`, such as `env = "python"`) that runs an out-of-process Companion Bridge subprocess and prepares its packages. It is orthogonal to the host runtime that executes submitted code: a Python Companion can execute Python itself or forward another language to the target host.
_Avoid_: Host runtime for the Companion process's own environment.

**Host candidate**:
A discovered host application process that may support a Bridge but has not necessarily connected to the backend.
_Avoid_: Connected instance for a merely discovered process.

**Window preview**:
A reduced image of a host candidate's own main window, captured on request. It never contains other windows or screen content, and an unavailable preview has a stated reason.
_Avoid_: Screenshot, thumbnail.

**Bridge**:
The host-side connector that registers an application with the backend and carries execution requests and results. It runs either inside the host process (in-process Bridge) or in a supervised Companion process bound to the target host's PID and instance ID.
_Avoid_: Host application, instance.

**Host settings**:
The backend address (IP or domain name), optional port, instance name, and optional Bridge token applied to a Bridge. Creation, reconfiguration, and attach share these settings; a host owns how its settings are persisted. Leaving the port unset uses this machine's Bridge port, and leaving the token empty uses this machine's Bridge token. Connection and disconnection are operations, not persisted settings.

**Bridge token**:
The per-user secret that every Bridge registration must present; the backend rejects a registration without the exact token, whatever address it comes from. It lives in the user's local data directory and is shared by every backend of that user, including isolated test runtimes. A Bridge whose host settings carry no token presents this machine's token, so only a Bridge on another machine needs it configured.

**Bridge core**:
The shared native component of a Bridge that owns its connection, registration, heartbeat, framing, reconnection, and execution session state. It orchestrates each execution's preparation, invocation, cancellation, abandonment, and result through the host's execution binding; the host runtime executes the code. It holds a process-wide claim so a host process runs at most one Bridge.

**Execution session**:
The live binding through which a Bridge accepts and runs user code in a host instance, orthogonal to both the OS process (*Instance*) and the transport connection (*Bridge session*). Its state machine is `Starting -> Ready <-> Busy`, with `Ready` or `Busy` able to enter `Lost(reason)` and explicit teardown entering `Closed`. `Busy` means `Ready` with one in-flight execution, so `execution_ready` is true when the execution channel is connected and the execution session is `Ready` or `Busy`, and false for `Starting`, `Lost`, and `Closed`. Reconnecting a Bridge never auto-recovers a `Lost` session; recovery requires explicit `restart_session` (via `flint attach`) or `detach`. In platform libraries (`ExecutionSession`), it bundles `runtime_version`, `state`, `prepare`/`submit`, `on_lost`, and `close()` (plus optional `cancel` only for interruptible executors); in-process hosts and Wwise use the default Bridge-scoped implementation.
_Avoid_: Bridge session or Instance for this execution-readiness lifetime.

**Execution coordinator**:
The part of the Bridge core that coordinates scheduling, preparation, invocation, cancellation, and completion of an execution through its execution binding.
_Avoid_: Host for this core component.

**Execution binding**:
The host-supplied ABI structure containing the context and functions the Bridge core uses to schedule, prepare, run, and discard work, and to release the binding.
_Avoid_: Host, callbacks for the binding as a whole.

**Execution adapter**:
The platform component that connects an execution binding to the host's `ExecutionSession`, translating language values, asynchronous completions, session state/loss reports, and object lifetimes.

**Prepared result**:
The host-runtime value produced by preparing an execution request and supplied to its run step. It carries the code or resources the executor needs to run that request.

**Bridge manager**:
The platform component that creates, reuses, configures, restarts sessions on, detaches, and releases a host's Bridge using the host's `ExecutionSession` factory. It manages Bridge and session resources; connection and execution-state policy belong to the Bridge core.

**Attach**:
Ensuring a running host process has a Bridge with a usable execution session, either by injecting the Bridge into the host process (`inject`) or by launching a backend-supervised Companion Bridge process bound to the target host PID (`companion`). If the instance has no Bridge, attach creates one; if its session is `Lost` or `Closed`, attach restarts the session; if `Ready`, attach applies the requested settings in place; if `Busy`, attach succeeds without altering settings. Passing `--force` detaches any existing Bridge/session before attaching (including while `Busy`). In a host whose scripting domain reloads, such as the Unity Editor, an attached Bridge returns after each reload until it is explicitly disconnected or detached.
_Avoid_: Inject for the whole operation; injection is only one attach strategy.

**Detach**:
Explicitly ending an instance's execution session and disconnecting or reclaiming its Bridge (reclaiming a Companion subprocess, or instructing an in-process Bridge to abandon in-flight work, close its session, stop, and release its process claim) without terminating the host application process. Any in-flight execution is abandoned and late host callbacks are discarded. Detaching an instance with no Bridge or session succeeds idempotently.

**Host layout**:
A host's declaration of which embedded Bridge files it needs and where each goes, for one use: installing the Bridge by the host's own mechanism, or attaching it. The installed form is a Bridge package in the host's native format, such as a Maya module or a UPM package.
_Avoid_: Package for the declaration; a package is what an install layout produces.

**Platform**:
A language platform that host integrations build their Bridges on, such as Python or .NET, represented by `Platform` in `flint-hosts`. It supplies the library, Bridge manager, and attach entry its hosts share; a host chooses one platform and supplies its own adapter. A platform is not the host runtime that executes code: the .NET platform runs on Mono inside Unity.
_Avoid_: Language or runtime for this layer.

**Runtime plan**:
The startup instructions for one host runtime that the injected bootstrap executes to start a Bridge. A host names its entry into its platform; the platform turns that entry into the runtime plan; the bootstrap translates its typed data into the call to Flint's platform entry inside the host process. For a runtime whose domains reload, it also states when the bootstrap re-enters that entry. It does not select host integrations.
_Avoid_: Attach plan.

**Process claim**:
The host process's exclusive right to run one Bridge, held by its Bridge core through an operating-system lock keyed by the process. It prevents a second Bridge, whatever runtime or Bridge version attempts it, and releases when that Bridge is destroyed or the process exits.

**Connection obstacle**:
Why a Bridge is retrying its connection: the Bridge endpoint is unreachable, the backend did not complete registration, or a registered session was lost. It belongs to the Bridge's connection state and ends with that state, so a successful or reset connection carries none.
_Avoid_: Last error, for an obstacle or for any failure in general.

**Rejected operation**:
A request to a Bridge, or to start one, that was refused without changing any state, such as settings refused while host code executes or a Bridge that could not be created. Its reason returns to whoever made the request and never appears as a connection obstacle.

**Host adapter**:
The host-side code that supplies its application's `ExecutionSession`, along with its startup, settings storage, and teardown.

**Backend**:
The single local service for the current user that accepts control commands and Bridge connections, discovers, inspects, focuses, and attaches the host applications on its machine, coordinates executions, and owns workflow records. CLI sessions and the desktop reuse this service independently of their working directory. Bridges on other machines may register with it; only this machine controls it.
_Avoid_: Server or core when referring to this service as a whole.

**Backend lease**:
The serving backend's exclusive hold on its state directory, through an operating-system lock. At most one backend serves a state directory, and the lease releases when that backend ends.

**Lifecycle lock**:
The lock a control client holds while it starts or stops the backend, so those operations from the CLI and the desktop never interleave. Only its holder may probe whether a backend lease is held.

**Desktop**:
Flint's window and tray, running in a process separate from the backend. It controls the backend as a control client; quitting the desktop leaves the backend running, and stopping the backend leaves the desktop running.
_Avoid_: GUI backend, tray service.

**Instance**:
One lifetime of a host application process, identified by an instance ID that remains stable across Bridge recreation, reconnection, settings changes, backend restarts, and host runtime domain reloads. Starting a new process creates a new instance, even when its process ID is reused.
_Avoid_: Session for this process identity.

**Connected instance**:
An instance whose Bridge has a current registration with a backend. Its `execution_ready` flag is true when both its execution channel is connected and its execution session is in a usable state (`Ready` or `Busy`).

**Bridge session**:
A transient transport registration of an instance's Bridge with a backend, identified by a session ID and shared by its heartbeat and execution channels. Each registration creates a new Bridge session; a replacement registration for the same instance retires its previous Bridge session on that backend. A Bridge session is distinct from an *Execution session*: reconnecting a Bridge does not recover a `Lost` execution session.
_Avoid_: Instance or Execution session for a transport registration's lifetime.

**Control client**:
The component of the CLI and desktop that sends a command to the backend and receives its response. It is separate from the host-side Bridge.
_Avoid_: Client without qualification.

**Listen address**:
The local IP address and port on which the backend accepts connections. A wildcard listen address is not a connection target: a Bridge on this machine connects through loopback, and one on another machine through one of this machine's network addresses.

**Control endpoint**:
The loopback address and OS-assigned port on which the running backend accepts local control commands, published inside its runtime directory while the backend lease is held.

**Bridge endpoint**:
The backend address and port used by Bridges for registration, heartbeat, and execution traffic.
_Avoid_: Registry endpoint or host endpoint for this connection boundary.

**Workflow**:
A durable group of related executions with its own identifier, name, and description. Its records remain after a backend restart.

**Execution**:
One submitted code run associated with a workflow and an instance, together with its recorded status, output, and error information. Submission requires a connected instance ready to execute; a lost connection can leave the host outcome unknown.

**Wire protocol**:
The versioned messages and length-prefixed framing exchanged between the backend, control clients, Bridges, and remote Peer backends.
_Avoid_: Protobuf alone for the complete wire contract.

**Node**:
A workstation running a Flint backend. Each node provides a built-in system shell execution target (`shell`) alongside host discovery, window inspection/preview, focus, and attach. A backend's own machine is the `local` node; connected remote backends appear as peer nodes keyed by their session `peer_id`.

**Peer session**:
A temporary, memory-only LAN remote assistance session between two equal Flint backends over pinned TLS 1.3 on the initiator's Bridge port. The initiator issues a one-time invite carrying its ephemeral TLS SPKI fingerprint and secret. The helper verifies the fingerprint before pairing, authorizes once for the session, and proxies its own local node without reconfiguring local DCC Bridges. Sessions support pause/resume, credential-first revocation, idle/reconnect reclamation, and never survive a backend restart.
