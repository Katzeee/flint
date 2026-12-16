use crate::application::{
    self, Application, ExecuteRequest, ExecutionStatus, ExecutionView, ExportTarget, Failure, FailureCode, HostKind,
    Result, StartWorkflowRequest,
};
use clap::{Args, Parser, Subcommand, builder::TypedValueParser};
use serde::Serialize;
use std::{io::Read, path::PathBuf};
use strum::IntoEnumIterator;

#[derive(Parser)]
#[command(name = "flint", version, about = "Application execution bridge")]
struct Cli {
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Option<Command>,
}
#[derive(Subcommand)]
enum Command {
    Start,
    Status,
    Stop,
    Serve,
    Gui,
    /// List host applications: connected instances and processes on available nodes.
    ///
    /// Process operations (attach, info, focus) take an application's pid (and optional --node); exec takes its instance_id.
    Apps {
        #[arg(long, help = "Only list applications of this host kind")]
        host: Option<String>,
        #[arg(long, help = "Only list applications on this node (e.g. local or a peer_id)")]
        node: Option<String>,
        #[command(subcommand)]
        command: Option<AppCommand>,
    },
    Workflow {
        #[arg(long)]
        name: String,
        #[arg(long, default_value = "")]
        description: String,
    },
    /// Execute code in a connected instance and wait for completion.
    Exec(Execute),
    Execution {
        #[arg(long)]
        workflow_id: String,
        #[arg(long)]
        execution_id: String,
        #[arg(long, default_value="summary", value_parser=["summary", "full"])]
        view: String,
    },
    Bridge {
        #[command(subcommand)]
        command: BridgeCommand,
    },
    /// List available nodes: local workstation and connected remote peers.
    Nodes,
    /// Manage peer-to-peer LAN remote assistance sessions.
    Remote {
        #[command(subcommand)]
        command: RemoteCommand,
    },
    /// Inject the Bridge into a running host process and confirm it connects.
    Attach(Attach),
}
#[derive(Args)]
struct Attach {
    #[arg(long)]
    pid: u32,
    #[arg(long, help = "Target node ID (defaults to local)")]
    node: Option<String>,
    #[arg(
        long,
        value_parser = host_kind_parser(),
        help = "Override the detected host kind"
    )]
    host_kind: Option<HostKind>,
    #[arg(long, help = "Instance name for the injected Bridge; defaults to the host kind")]
    name: Option<String>,
}
fn host_kind_parser() -> impl TypedValueParser<Value = HostKind> {
    clap::builder::PossibleValuesParser::new(HostKind::iter().map(<&'static str>::from))
        .map(|value| value.parse().expect("validated host kind"))
}

#[derive(Subcommand)]
enum AppCommand {
    /// Inspect a host process and its window without changing window state.
    Info {
        #[arg(long)]
        pid: u32,
        #[arg(long, help = "Target node ID (defaults to local)")]
        node: Option<String>,
        #[arg(
            long,
            help = "Capture and include a base64 PNG; unavailable captures include a reason"
        )]
        preview: bool,
    },
    /// Restore and focus an application's window.
    Focus {
        #[arg(long)]
        pid: u32,
        #[arg(long, help = "Target node ID (defaults to local)")]
        node: Option<String>,
    },
}

#[derive(Subcommand)]
enum RemoteCommand {
    /// Create a one-time LAN invite URI (with pinned TLS 1.3 public-key fingerprint).
    Invite {
        #[arg(long, default_value = "", help = "Display name shown to the helper during preflight")]
        name: String,
        #[arg(
            long,
            value_parser = parse_positive_duration_ms,
            help = "Optional invite TTL (e.g. 30m, 600s; capped at 30m)"
        )]
        ttl: Option<u64>,
    },
    /// Wait until an invited remote peer reaches Connected (or terminates).
    Wait {
        #[arg(long)]
        peer_id: String,
        #[arg(
            long,
            value_parser = parse_positive_duration_ms,
            help = "Optional wait timeout (e.g. 5m, 30s)"
        )]
        timeout: Option<u64>,
    },
    /// List active/pending outbound peers, any active inbound assistance session, and recent ended sessions.
    List,
    /// Cancel a pending invite or disconnect and revoke an outbound peer immediately.
    Revoke {
        #[arg(long)]
        peer_id: String,
    },
    /// Inspect an invite over pinned TLS 1.3 without consuming it.
    Inspect(InviteInput),
    /// Authorize and join an initiator's remote assistance session over pinned TLS 1.3.
    Join {
        #[command(flatten)]
        input: InviteInput,
        #[arg(long, default_value = "", help = "Node name reported to the initiator")]
        name: String,
        #[arg(long, help = "Skip interactive confirmation prompt")]
        yes: bool,
    },
    /// Pause the active inbound remote assistance session (blocks new RPCs and terminates remote shell jobs).
    Pause,
    /// Resume a paused inbound remote assistance session.
    Resume,
    /// End the active inbound remote assistance session immediately and revoke its credential.
    Leave,
    /// View the in-memory activity audit log of the active/recent inbound assistance session.
    Activity {
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
}

#[derive(Args)]
#[command(group(clap::ArgGroup::new("invite_source").required(true).args(["invite", "stdin"])))]
struct InviteInput {
    #[arg(help = "Invite URI (prefer --stdin to avoid recording secrets in shell history or process args)")]
    invite: Option<String>,
    #[arg(long, help = "Read the invite URI from standard input")]
    stdin: bool,
}

#[derive(Subcommand)]
enum BridgeCommand {
    /// Write a host's install package or a platform library.
    Export {
        #[arg(value_parser = export_target_parser())]
        target: ExportTarget,
        #[arg(long, help = "Defaults to flint-<target>.<format> in the current directory")]
        output: Option<PathBuf>,
    },
    /// Print the token a Bridge on another machine enters to register with this backend.
    Token,
}
fn export_target_parser() -> impl TypedValueParser<Value = ExportTarget> {
    clap::builder::PossibleValuesParser::new(Application::export_targets().into_iter().map(ExportTarget::name))
        .map(|value| value.parse().expect("validated export target"))
}

/// A command that needs the backend is an explicit request to use it.
async fn running_application() -> Result<Application> {
    let application = Application::load()?;
    application.start_backend().await?;
    Ok(application)
}
#[derive(Args)]
#[command(
    group(clap::ArgGroup::new("source").required(true).args(["code", "stdin", "file"])),
    after_long_help = r#"PowerShell examples (Python instance):
  Set $instanceId and $workflowId to the identifiers returned by Flint.

  flint exec --instance-id $instanceId --workflow-id $workflowId --code 'print(1 + 1)' --json

@'
message = "Hello from Flint"
print(message)
'@ | flint exec --instance-id $instanceId --workflow-id $workflowId --stdin --json

  In Windows PowerShell, set $OutputEncoding = [System.Text.UTF8Encoding]::new($false)
  before piping Unicode code."#
)]
struct Execute {
    #[arg(long, allow_hyphen_values = true)]
    instance_id: String,
    #[arg(
        long,
        default_value = "",
        help = "Optional workflow ID; defaults to the built-in Quick Run workflow"
    )]
    workflow_id: String,
    #[arg(long, default_value = "")]
    name: String,
    #[arg(
        long,
        help = "Optional node ID to disambiguate when the same instance is reachable via multiple routes"
    )]
    node: Option<String>,
    #[arg(
        short = 'd',
        long,
        conflicts_with = "timeout",
        help = "Return after submission without waiting for completion"
    )]
    detach: bool,
    #[arg(
        long,
        value_parser = parse_positive_duration_ms,
        conflicts_with = "detach",
        help = "Wait at most this long (e.g. 30, 30s, 2m, 500ms); returns RUNNING with exit code 124 on timeout without killing the task"
    )]
    timeout: Option<u64>,
    #[arg(long, help = "Pass code inline, e.g. a short snippet")]
    code: Option<String>,
    #[arg(long, help = "Read code from standard input, e.g. multiline code or a pipeline")]
    stdin: bool,
    #[arg(long, help = "Read code from a script file and include its filename")]
    file: Option<PathBuf>,
}

fn parse_positive_duration_ms(raw: &str) -> std::result::Result<u64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("duration must not be empty".into());
    }
    let (digits, multiplier) = if let Some(s) = trimmed.strip_suffix("ms") {
        (s, 1u64)
    } else if let Some(s) = trimmed.strip_suffix('s') {
        (s, 1_000u64)
    } else if let Some(s) = trimmed.strip_suffix('m') {
        (s, 60_000u64)
    } else if let Some(s) = trimmed.strip_suffix('h') {
        (s, 3_600_000u64)
    } else {
        (trimmed, 1_000u64)
    };
    let value: u64 = digits
        .parse()
        .map_err(|_| format!("invalid duration {raw:?}; expected e.g. 30, 30s, 2m, or 500ms"))?;
    let ms = value
        .checked_mul(multiplier)
        .ok_or_else(|| format!("duration {raw:?} overflows"))?;
    if ms == 0 {
        return Err(
            "duration must be greater than 0; use -d/--detach for async submit, or omit --timeout to wait indefinitely"
                .into(),
        );
    }
    Ok(ms)
}
#[derive(Serialize)]
#[serde(untagged)]
enum Output {
    Status(Option<application::PingResponse>),
    Stopped(application::BackendStopped),
    Apps {
        apps: Vec<application::App>,
    },
    App(application::App),
    Workflow(application::StartWorkflowResponse),
    Executed(application::ExecuteResponse),
    Execution(application::Execution),
    Exported(application::ExportResult),
    Token {
        token: String,
    },
    AppInfo(application::GetAppInfoResponse),
    Focused {
        pid: u32,
        focused: bool,
    },
    Nodes {
        nodes: Vec<application::NodeInfo>,
    },
    RemoteInvite(application::CreateRemoteInviteResponse),
    RemotePeers(application::ListPeersResponse),
    RemoteSession(application::PeerSessionInfo),
    RemoteInspect(application::InspectRemoteInviteResponse),
    RemoteActivity {
        entries: Vec<application::RemoteActivityEntry>,
    },
}
impl Output {
    fn print(self, json: bool) -> Result<i32> {
        let exit_code = match &self {
            Self::Executed(result) if result.timed_out => 124,
            Self::Executed(result) if result.status() == ExecutionStatus::Failed => 1,
            Self::Execution(result) if result.status() == ExecutionStatus::Failed => 1,
            _ => 0,
        };
        let text = if json {
            serde_json::to_string(&self)
        } else {
            serde_json::to_string_pretty(&self)
        }
        .map_err(|error| Failure::caused_by(FailureCode::CommandFailed, &error))?;
        println!("{text}");
        Ok(exit_code)
    }
}

fn print_failure(failure: &Failure, json: bool) {
    #[derive(Serialize)]
    struct ErrorOutput<'a> {
        error: &'a Failure,
    }
    if json {
        println!(
            "{}",
            serde_json::to_string(&ErrorOutput { error: failure }).expect("failure is serializable")
        );
    } else {
        eprintln!("{failure}");
    }
}

pub fn run() -> i32 {
    let json = std::env::args().any(|a| a == "--json");
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            let code = e.exit_code();
            if code == 0 || !json {
                let _ = e.print();
            } else {
                print_failure(
                    &Failure::with_message(FailureCode::InvalidArguments, e.to_string()),
                    true,
                );
            }
            return code;
        }
    };
    let json = cli.json;
    let result = run_command(cli.command.unwrap_or(Command::Gui))
        .and_then(|output| output.map_or(Ok(0), |output| output.print(json)));
    match result {
        Ok(code) => code,
        Err(failure) => {
            print_failure(&failure, json);
            if failure.is(FailureCode::Interrupted) { 130 } else { 1 }
        }
    }
}

fn run_command(command: Command) -> Result<Option<Output>> {
    if matches!(&command, Command::Gui) {
        #[cfg(windows)]
        unsafe {
            #[link(name = "kernel32")]
            extern "system" {
                fn FreeConsole() -> i32;
            }
            // The desktop leaves the console; CLI commands retain their terminal and standard streams.
            FreeConsole();
        }
        crate::desktop::run(Application::load()?)
            .map_err(|error| Failure::caused_by(FailureCode::CommandFailed, error.as_ref()))?;
        return Ok(None);
    }
    // File and terminal input belong to the CLI, before any product operation.
    let mut invite_text: Option<String> = None;
    let read_invite_input = |input: &InviteInput| -> Result<String> {
        if input.stdin {
            let mut raw = String::new();
            std::io::stdin()
                .read_to_string(&mut raw)
                .map_err(|error| Failure::caused_by(FailureCode::CommandFailed, &error))?;
            Ok(raw.trim().to_string())
        } else {
            Ok(input.invite.clone().unwrap_or_default().trim().to_string())
        }
    };
    if let Command::Remote {
        command: RemoteCommand::Inspect(ref input) | RemoteCommand::Join { ref input, .. },
    } = command
    {
        invite_text = Some(read_invite_input(input)?);
    }
    let execute = if let Command::Exec(ref e) = command {
        let (code, filename) = if let Some(path) = &e.file {
            let path = path
                .canonicalize()
                .map_err(|error| Failure::caused_by(FailureCode::CommandFailed, &error))?;
            (
                std::fs::read_to_string(&path)
                    .map_err(|error| Failure::caused_by(FailureCode::CommandFailed, &error))?,
                Some(path.display().to_string()),
            )
        } else if e.stdin {
            let mut code = String::new();
            std::io::stdin()
                .read_to_string(&mut code)
                .map_err(|error| Failure::caused_by(FailureCode::CommandFailed, &error))?;
            (code, None)
        } else {
            (e.code.clone().unwrap(), None)
        };
        Some(ExecuteRequest {
            instance_id: e.instance_id.clone(),
            workflow_id: e.workflow_id.clone(),
            name: e.name.clone(),
            code,
            filename,
            detach: e.detach,
            timeout_ms: e.timeout,
            node_id: e.node.clone(),
        })
    } else {
        None
    };
    let runtime =
        tokio::runtime::Runtime::new().map_err(|error| Failure::caused_by(FailureCode::CommandFailed, &error))?;
    let result = runtime.block_on(async {
        if matches!(&command, Command::Serve) {
            Application::load()?.serve().await?;
            return Ok(None);
        }
        tokio::select! {
            _ = tokio::signal::ctrl_c() => Err(Failure::new(FailureCode::Interrupted)),
            result = dispatch(command, execute, invite_text) => result.map(Some),
        }
    });
    // A native operation that times out must not hold the CLI process open.
    runtime.shutdown_background();
    result
}

async fn dispatch(command: Command, execute: Option<ExecuteRequest>, invite_text: Option<String>) -> Result<Output> {
    Ok(match command {
        Command::Start => Output::Status(Some(Application::load()?.start_backend().await?)),
        Command::Status => Output::Status(Application::load()?.backend_status().await?),
        Command::Stop => Output::Stopped(Application::load()?.stop_backend().await?),
        Command::Apps {
            host,
            node,
            command: None,
        } => Output::Apps {
            apps: running_application().await?.apps(host, node).await?,
        },
        Command::Apps {
            command: Some(AppCommand::Info { pid, node, preview }),
            ..
        } => Output::AppInfo(running_application().await?.app_info(pid, preview, node).await?),
        Command::Apps {
            command: Some(AppCommand::Focus { pid, node }),
            ..
        } => {
            running_application().await?.focus_app(pid, node).await?;
            Output::Focused { pid, focused: true }
        }
        Command::Workflow { name, description } => Output::Workflow(
            running_application()
                .await?
                .create_workflow(StartWorkflowRequest { name, description })
                .await?,
        ),
        Command::Exec(_) => {
            let request = execute.expect("exec input is read before dispatch");
            Output::Executed(running_application().await?.execute(request).await?)
        }
        Command::Execution {
            workflow_id,
            execution_id,
            view,
        } => {
            let view = if view == "full" {
                ExecutionView::Full
            } else {
                ExecutionView::Summary
            };
            Output::Execution(
                running_application()
                    .await?
                    .execution(workflow_id, execution_id, view)
                    .await?,
            )
        }
        Command::Nodes => Output::Nodes {
            nodes: running_application().await?.nodes().await?,
        },
        Command::Remote { command } => match command {
            RemoteCommand::Invite { name, ttl } => {
                Output::RemoteInvite(running_application().await?.create_remote_invite(name, ttl).await?)
            }
            RemoteCommand::Wait { peer_id, timeout } => {
                Output::RemoteSession(running_application().await?.wait_for_peer(peer_id, timeout).await?)
            }
            RemoteCommand::List => Output::RemotePeers(running_application().await?.list_peers().await?),
            RemoteCommand::Revoke { peer_id } => {
                Output::RemoteSession(running_application().await?.revoke_peer(peer_id).await?)
            }
            RemoteCommand::Inspect(_) => {
                let invite = invite_text.expect("invite is read before dispatch");
                Output::RemoteInspect(running_application().await?.inspect_remote_invite(invite).await?)
            }
            RemoteCommand::Join { name, yes, .. } => {
                let invite = invite_text.expect("invite is read before dispatch");
                let app = running_application().await?;
                let inspected = app.inspect_remote_invite(invite.clone()).await?;
                if !yes {
                    return Err(Failure::with_message(
                        FailureCode::InvalidArguments,
                        format!(
                            "review initiator {:?} ({}, expires {}, capabilities {:?}) and re-run with --yes to authorize",
                            inspected.initiator_name,
                            inspected.selected_address,
                            inspected.expires_at,
                            inspected.capabilities
                        ),
                    ));
                }
                Output::RemoteSession(
                    app.join_remote_session(invite, name, Some(inspected.peer_id), inspected.capabilities)
                        .await?,
                )
            }
            RemoteCommand::Pause => {
                Output::RemoteSession(running_application().await?.set_inbound_assist_paused(true).await?)
            }
            RemoteCommand::Resume => {
                Output::RemoteSession(running_application().await?.set_inbound_assist_paused(false).await?)
            }
            RemoteCommand::Leave => Output::RemoteSession(running_application().await?.leave_inbound_assist().await?),
            RemoteCommand::Activity { limit } => Output::RemoteActivity {
                entries: running_application().await?.inbound_activity(limit).await?,
            },
        },
        Command::Attach(a) => Output::App(
            running_application()
                .await?
                .attach(a.pid, a.host_kind, a.name, a.node)
                .await?,
        ),
        Command::Bridge {
            command: BridgeCommand::Export { target, output },
        } => Output::Exported(Application::export_bridge(target, output).await?),
        Command::Bridge {
            command: BridgeCommand::Token,
        } => Output::Token {
            token: running_application().await?.bridge_token().await?,
        },
        Command::Serve | Command::Gui => unreachable!("handled before dispatch"),
    })
}
