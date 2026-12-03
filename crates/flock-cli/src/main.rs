use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use flock_core::{
    flock_addr, flock_base_url, flock_home, lock_path, pid_path, HarnessTarget,
    RegisterAntigravityEnvRequest, SendMessageRequest, SessionStrategy, TargetRoute,
};
use flock_store::FlockStore;
use serde_json::{json, Value};
use std::fs::OpenOptions;
use std::io::Write;
use std::time::Duration;
use tokio::net::TcpListener;

#[derive(Parser)]
#[command(name = "flock", version, about = "Flock multi-harness communication hub CLI")]
struct Cli {
    /// Override flockd HTTP base URL (defaults to http://$FLOCK_ADDR or http://127.0.0.1:47200)
    #[arg(long, global = true)]
    url: Option<String>,

    /// Output JSON instead of human-readable text
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Clone, Copy, ValueEnum)]
enum CliTarget {
    All,
    Antigravity,
    DshDesktop,
    Dsh,
}

impl From<CliTarget> for HarnessTarget {
    fn from(value: CliTarget) -> Self {
        match value {
            CliTarget::All => HarnessTarget::All,
            CliTarget::Antigravity => HarnessTarget::Antigravity,
            CliTarget::DshDesktop | CliTarget::Dsh => HarnessTarget::DshDesktop,
        }
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Run the flockd HTTP/WebSocket/MCP daemon
    Daemon {
        /// Bind address (defaults to $FLOCK_ADDR or 127.0.0.1:47200)
        #[arg(long)]
        addr: Option<String>,
    },
    /// Query live flockd daemon status
    Status,
    /// Detect installed harnesses and Flock integration status
    Detect,
    /// Install/apply Flock adapter wiring for harnesses (Zero-Interference guarded)
    Apply {
        #[arg(value_enum, default_value_t = CliTarget::All)]
        target: CliTarget,
        #[arg(long)]
        dry_run: bool,
    },
    /// Roll back Flock adapter wiring from backups
    Rollback {
        #[arg(value_enum, default_value_t = CliTarget::All)]
        target: CliTarget,
        #[arg(long)]
        dry_run: bool,
    },
    /// Run installation, backup, and Zero-Interference diagnostics
    Doctor,
    /// List registered Flock peers
    Peers,
    /// List rooms or inspect room message history
    Rooms {
        #[command(subcommand)]
        action: Option<RoomsAction>,
    },
    /// Send a message to one or more Flock peers
    Send(SendArgs),
    /// Activate global Kill Switch (pauses all outbound deliveries)
    Pause,
    /// Deactivate global Kill Switch (resumes deliveries)
    Resume,
    /// Antigravity adapter helpers
    Agy {
        #[command(subcommand)]
        action: AgyAction,
    },
    /// Long-poll wait for incoming batched Flock messages for an Antigravity session
    WaitInbox {
        #[arg(long, default_value = "antigravity")]
        peer: String,
        #[arg(long, env = "ANTIGRAVITY_CONVERSATION_ID")]
        session: String,
        #[arg(long, default_value_t = 300)]
        timeout: u64,
    },
}

#[derive(Subcommand)]
enum RoomsAction {
    List,
    History {
        room_id: String,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
}

#[derive(Args)]
struct SendArgs {
    /// Target peer ID (repeatable)
    #[arg(long = "to", required = true)]
    targets: Vec<String>,
    /// Sender peer ID (defaults to "human")
    #[arg(long)]
    from: Option<String>,
    /// Sender session/conversation ID
    #[arg(long)]
    from_session: Option<String>,
    /// Room ID to post into
    #[arg(long)]
    room: Option<String>,
    /// Existing target session ID (sets Existing session strategy)
    #[arg(long)]
    session: Option<String>,
    /// Create a new target session (sets New session strategy)
    #[arg(long)]
    new_session: bool,
    /// Title when --new-session is used
    #[arg(long)]
    title: Option<String>,
    /// Working directory when --new-session is used
    #[arg(long)]
    cwd: Option<String>,
    /// Reply-to message ID
    #[arg(long)]
    reply_to: Option<String>,
    /// Message content
    #[arg(long)]
    content: Option<String>,
    /// Positional message content if --content is omitted
    #[arg(trailing_var_arg = true)]
    message: Vec<String>,
}

#[derive(Subcommand)]
enum AgyAction {
    /// Register current Antigravity conversation LS endpoint & CSRF token in flockd memory
    RegisterEnv {
        #[arg(long, env = "ANTIGRAVITY_CONVERSATION_ID")]
        conversation_id: String,
        #[arg(long, env = "ANTIGRAVITY_LS_ADDRESS")]
        ls_address: String,
        #[arg(long, env = "ANTIGRAVITY_CSRF_TOKEN")]
        csrf_token: String,
        #[arg(long, env = "ANTIGRAVITY_PROJECT_ID")]
        project_id: Option<String>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| "flock=info,flock_hub=info".to_string());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();

    let cli = Cli::parse();
    let base_url = cli
        .url
        .as_deref()
        .map(|u| u.trim_end_matches('/').to_string())
        .unwrap_or_else(flock_base_url);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(360))
        .build()?;

    match cli.command {
        Commands::Daemon { addr } => run_daemon(addr).await,
        Commands::Status => {
            let v: Value = get_json(&client, &format!("{base_url}/api/v1/status")).await?;
            print_output(&v, cli.json, |val| {
                println!(
                    "paused: {} | uptime: {}s | peers_online: {} | queued_deliveries: {}",
                    val["paused"],
                    val["uptime_secs"],
                    val["peers_online"],
                    val["queued_deliveries"]
                );
                if let Some(peers) = val["peers"].as_array() {
                    for p in peers {
                        println!(
                            "  - {} ({}) online={} active_sessions={} queued={}",
                            p["id"].as_str().unwrap_or(""),
                            p["display_name"].as_str().unwrap_or(""),
                            p["online"],
                            p["active_sessions"],
                            p["queued_deliveries"]
                        );
                    }
                }
            });
            Ok(())
        }
        Commands::Detect => {
            let detections = flock_installer::detect()?;
            let v = serde_json::to_value(&detections)?;
            print_output(&v, cli.json, |_| {
                for d in &detections {
                    println!(
                        "{:<14} installed={:<5} applied={:<5} running={:<5} phase2={:<5} | {}",
                        d.id, d.installed, d.applied, d.running, d.phase2, d.details
                    );
                }
            });
            Ok(())
        }
        Commands::Apply { target, dry_run } => {
            let res = flock_installer::apply(target.into(), dry_run)?;
            let v = serde_json::to_value(&res)?;
            print_output(&v, cli.json, |_| {
                println!(
                    "apply target={} dry_run={} changed={} needs_restart={}",
                    res.target, res.dry_run, res.changed, res.needs_restart
                );
                println!("{}", res.message);
                if let Some(ref bp) = res.backup_path {
                    println!("backup: {bp}");
                }
                if !res.diff_preview.is_empty() {
                    println!("\n{}", res.diff_preview);
                }
            });
            Ok(())
        }
        Commands::Rollback { target, dry_run } => {
            let res = flock_installer::rollback(target.into(), dry_run)?;
            let v = serde_json::to_value(&res)?;
            print_output(&v, cli.json, |_| {
                println!(
                    "rollback target={} dry_run={} changed={} needs_restart={}",
                    res.target, res.dry_run, res.changed, res.needs_restart
                );
                println!("{}", res.message);
                if !res.diff_preview.is_empty() {
                    println!("\n{}", res.diff_preview);
                }
            });
            Ok(())
        }
        Commands::Doctor => {
            let report = flock_installer::doctor()?;
            let daemon_ok = client
                .get(format!("{base_url}/healthz"))
                .timeout(Duration::from_secs(2))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success());
            let v = json!({
                "daemon_reachable": daemon_ok,
                "checks": report.checks,
            });
            print_output(&v, cli.json, |_| {
                println!("daemon_reachable: {daemon_ok}");
                for c in &report.checks {
                    let badge = if c.ok { "OK  " } else { "FAIL" };
                    println!("[{badge}] {}: {}", c.name, c.message);
                }
            });
            Ok(())
        }
        Commands::Peers => {
            let v: Value = get_json(&client, &format!("{base_url}/api/v1/peers")).await?;
            print_output(&v, cli.json, |val| {
                if let Some(arr) = val.as_array() {
                    for p in arr {
                        println!(
                            "{} ({}) [{}] online={} caps={}",
                            p["id"].as_str().unwrap_or(""),
                            p["display_name"].as_str().unwrap_or(""),
                            p["harness_kind"].as_str().unwrap_or(""),
                            p["online"],
                            p["capabilities"]
                        );
                    }
                }
            });
            Ok(())
        }
        Commands::Rooms { action } => match action.unwrap_or(RoomsAction::List) {
            RoomsAction::List => {
                let v: Value = get_json(&client, &format!("{base_url}/api/v1/rooms")).await?;
                print_output(&v, cli.json, |val| {
                    if let Some(arr) = val.as_array() {
                        for r in arr {
                            println!(
                                "{}  {}",
                                r["id"].as_str().unwrap_or(""),
                                r["title"].as_str().unwrap_or("")
                            );
                        }
                    }
                });
                Ok(())
            }
            RoomsAction::History { room_id, limit } => {
                let v: Value = get_json(
                    &client,
                    &format!("{base_url}/api/v1/rooms/{room_id}/messages?limit={limit}"),
                )
                .await?;
                print_output(&v, cli.json, |val| {
                    println!(
                        "Room: {} ({})",
                        val["room"]["title"].as_str().unwrap_or(""),
                        val["room"]["id"].as_str().unwrap_or("")
                    );
                    if let Some(msgs) = val["messages"].as_array() {
                        for m in msgs {
                            println!(
                                "[{}] {}: {}",
                                m["id"].as_str().unwrap_or(""),
                                m["from_peer"].as_str().unwrap_or(""),
                                m["content"].as_str().unwrap_or("")
                            );
                        }
                    }
                });
                Ok(())
            }
        },
        Commands::Send(args) => {
            let content = args
                .content
                .unwrap_or_else(|| args.message.join(" "))
                .trim()
                .to_string();
            anyhow::ensure!(!content.is_empty(), "provide --content or message text");

            let strategy = if let Some(sid) = args.session {
                SessionStrategy::Existing { session_id: sid }
            } else if args.new_session {
                SessionStrategy::New {
                    title: args.title,
                    cwd: args.cwd,
                }
            } else {
                SessionStrategy::Auto
            };

            let targets = args
                .targets
                .into_iter()
                .map(|peer_id| TargetRoute {
                    peer_id,
                    session_strategy: strategy.clone(),
                })
                .collect();

            let req = SendMessageRequest {
                from_peer: args.from,
                from_session: args.from_session,
                room_id: args.room,
                targets,
                content,
                reply_to: args.reply_to,
                attachments: None,
            };
            let v: Value = post_json(&client, &format!("{base_url}/api/v1/messages"), &req).await?;
            print_output(&v, cli.json, |val| {
                println!(
                    "sent message_id={} room_id={} deliveries={}",
                    val["message_id"].as_str().unwrap_or(""),
                    val["room_id"].as_str().unwrap_or(""),
                    val["deliveries"].as_array().map_or(0, |a| a.len())
                );
            });
            Ok(())
        }
        Commands::Pause => {
            let v: Value =
                post_json(&client, &format!("{base_url}/api/v1/control/pause"), &json!({})).await?;
            print_output(&v, cli.json, |_| println!("Flock global pause ACTIVATED"));
            Ok(())
        }
        Commands::Resume => {
            let v: Value =
                post_json(&client, &format!("{base_url}/api/v1/control/resume"), &json!({}))
                    .await?;
            print_output(&v, cli.json, |_| println!("Flock global pause RESUMED"));
            Ok(())
        }
        Commands::Agy { action } => match action {
            AgyAction::RegisterEnv {
                conversation_id,
                ls_address,
                csrf_token,
                project_id,
            } => {
                let req = RegisterAntigravityEnvRequest {
                    conversation_id,
                    ls_address,
                    csrf_token,
                    project_id,
                };
                let v: Value = post_json(
                    &client,
                    &format!("{base_url}/api/v1/adapters/antigravity/register-env"),
                    &req,
                )
                .await?;
                print_output(&v, cli.json, |val| {
                    println!(
                        "registered Antigravity env in flockd memory for conversation {}",
                        val["conversation_id"].as_str().unwrap_or("")
                    );
                });
                Ok(())
            }
        },
        Commands::WaitInbox {
            peer: _,
            session,
            timeout,
        } => {
            let url = format!(
                "{base_url}/api/v1/adapters/antigravity/wait-inbox?session={}&timeout_secs={timeout}",
                urlencoding_simple(&session)
            );
            let v: Value = get_json(&client, &url).await?;
            print_output(&v, cli.json, |val| {
                let msgs = val["messages"].as_array().cloned().unwrap_or_default();
                if msgs.is_empty() {
                    println!("No messages received (timed_out={})", val["timed_out"]);
                } else {
                    for m in msgs {
                        println!(
                            "[room:{}] @{} ({}): {}",
                            m["room_id"].as_str().unwrap_or(""),
                            m["from_peer"].as_str().unwrap_or(""),
                            m["id"].as_str().unwrap_or(""),
                            m["content"].as_str().unwrap_or("")
                        );
                    }
                }
            });
            Ok(())
        }
    }
}

async fn run_daemon(addr_override: Option<String>) -> Result<()> {
    let home = flock_home();
    std::fs::create_dir_all(&home)?;

    let pid_file = pid_path();
    let lock_file = lock_path();
    if let Ok(mut lf) = OpenOptions::new().create(true).write(true).truncate(true).open(&lock_file) {
        let _ = writeln!(lf, "{}", std::process::id());
    }
    std::fs::write(&pid_file, format!("{}\n", std::process::id()))?;

    let store = FlockStore::open(&home).context("failed to open flock SQLite store")?;
    let state = flock_hub::HubState::new(store);
    let addr = addr_override.unwrap_or_else(flock_addr);
    let listener = TcpListener::bind(&addr)
        .await
        .with_context(|| format!("failed to bind flockd on {addr}"))?;

    tracing::info!(addr = %listener.local_addr()?, home = %home.display(), "flockd listening");

    let serve_fut = flock_hub::serve(listener, state);
    tokio::select! {
        res = serve_fut => {
            let _ = std::fs::remove_file(&pid_file);
            let _ = std::fs::remove_file(&lock_file);
            res?;
        }
        _ = tokio::signal::ctrl_c() => {
            tracing::info!("shutting down flockd");
            let _ = std::fs::remove_file(&pid_file);
            let _ = std::fs::remove_file(&lock_file);
        }
    }
    Ok(())
}

async fn get_json(client: &reqwest::Client, url: &str) -> Result<Value> {
    let resp = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("request failed: GET {url}"))?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let err_msg = body["error"].as_str().unwrap_or("request failed");
        anyhow::bail!("HTTP {status}: {err_msg}");
    }
    Ok(body)
}

async fn post_json<T: serde::Serialize>(
    client: &reqwest::Client,
    url: &str,
    payload: &T,
) -> Result<Value> {
    let resp = client
        .post(url)
        .json(payload)
        .send()
        .await
        .with_context(|| format!("request failed: POST {url}"))?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let err_msg = body["error"].as_str().unwrap_or("request failed");
        anyhow::bail!("HTTP {status}: {err_msg}");
    }
    Ok(body)
}

fn print_output<F: FnOnce(&Value)>(val: &Value, as_json: bool, text_printer: F) {
    if as_json {
        println!("{}", serde_json::to_string_pretty(val).unwrap_or_default());
    } else {
        text_printer(val);
    }
}

fn urlencoding_simple(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
