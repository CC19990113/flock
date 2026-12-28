use flock_core::{fs_util::atomic_write_bytes, parse_iroh_url, IrohRelayMode};
use futures_util::StreamExt;
use iroh::endpoint::{presets, QuicTransportConfig};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMap, RelayMode, RelayUrl, SecretKey};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

const ALPN_FEDERATION: &[u8] = b"flock/federation/1";
const ALPN_PAIRING: &[u8] = b"flock/pair/1";

const MAX_CTRL_FRAME_BYTES: usize = 64 * 1024;
const IROH_CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
const IROH_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(6);
const IROH_QUIC_KEEPALIVE: Duration = Duration::from_secs(10);
const IROH_QUIC_IDLE_TIMEOUT: Duration = Duration::from_secs(25);

struct CliArgs {
    key_path: PathBuf,
    relay_mode: IrohRelayMode,
    custom_relay_url: Option<String>,
    inbound_port: u16,
}

#[derive(Debug, Deserialize)]
struct OutboundDialCommand {
    token: String,
    conn_id: String,
    target_url: String,
    alpn: String,
}

#[derive(Debug, Serialize)]
struct OutboundDialReply {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    transport_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rtt_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    remote_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct InboundBridgeHeader {
    token: String,
    conn_id: String,
    alpn: String,
    remote_id: String,
    transport_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    rtt_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum StdoutEvent {
    Ready {
        control_port: u16,
        endpoint_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        home_relay: Option<String>,
        direct_addrs: Vec<String>,
    },
    Status {
        #[serde(skip_serializing_if = "Option::is_none")]
        home_relay: Option<String>,
        direct_addrs: Vec<String>,
    },
    PathUpdate {
        conn_id: String,
        transport_kind: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        rtt_ms: Option<u64>,
    },
}

fn parse_args() -> Result<CliArgs, String> {
    let mut args = std::env::args().skip(1);
    let mut key_path: Option<PathBuf> = None;
    let mut relay_mode = IrohRelayMode::Default;
    let mut custom_relay_url: Option<String> = None;
    let mut inbound_port: u16 = 0;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--version" | "-V" => {
                println!("flock-iroh-gateway {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "--help" | "-h" => {
                println!(
                    "flock-iroh-gateway {} — On-demand Iroh P2P QUIC NAT traversal sidecar for Flock",
                    env!("CARGO_PKG_VERSION")
                );
                println!("Usage: flock-iroh-gateway --key-path <PATH> --inbound-port <PORT> [--relay-mode default|custom|disabled] [--custom-relay-url <URL>]");
                std::process::exit(0);
            }
            "--key-path" => {
                let v = args.next().ok_or("--key-path requires a value")?;
                key_path = Some(PathBuf::from(v));
            }
            "--relay-mode" => {
                let v = args.next().ok_or("--relay-mode requires a value")?;
                relay_mode = IrohRelayMode::parse_str(&v)
                    .ok_or_else(|| format!("invalid --relay-mode '{v}'"))?;
            }
            "--custom-relay-url" => {
                let v = args.next().ok_or("--custom-relay-url requires a value")?;
                if !v.trim().is_empty() {
                    custom_relay_url = Some(v.trim().to_string());
                }
            }
            "--inbound-port" => {
                let v = args.next().ok_or("--inbound-port requires a value")?;
                inbound_port = v
                    .parse::<u16>()
                    .map_err(|e| format!("invalid --inbound-port '{v}': {e}"))?;
            }
            other => return Err(format!("unknown argument '{other}'")),
        }
    }

    let key_path = key_path.ok_or("--key-path is required")?;
    if inbound_port == 0 {
        return Err("--inbound-port must be non-zero".to_string());
    }
    Ok(CliArgs {
        key_path,
        relay_mode,
        custom_relay_url,
        inbound_port,
    })
}

fn emit_event(stdout_lock: &StdMutex<std::io::Stdout>, event: &StdoutEvent) {
    if let Ok(line) = serde_json::to_string(event)
        && let Ok(mut out) = stdout_lock.lock()
    {
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn write_prefixed_json<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let len = (bytes.len() as u32).to_be_bytes();
    writer.write_all(&len).await?;
    writer.write_all(&bytes).await?;
    writer.flush().await
}

async fn read_prefixed_json<R: AsyncRead + Unpin, T: DeserializeOwned>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<T> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid control frame length {len}"),
        ));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    serde_json::from_slice(&buf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

fn decode_hex_32(raw: &str) -> Option<[u8; 32]> {
    let s = raw.trim();
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (idx, chunk) in s.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let hi = (chunk[0] as char).to_digit(16)?;
        let lo = (chunk[1] as char).to_digit(16)?;
        out[idx] = ((hi << 4) | lo) as u8;
    }
    Some(out)
}

fn encode_hex_32(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn existing_identity(raw: std::io::Result<String>) -> Result<Option<SecretKey>, String> {
    match raw {
        Ok(raw) => decode_hex_32(&raw)
            .map(|bytes| Some(SecretKey::from_bytes(&bytes)))
            .ok_or_else(|| "invalid Iroh identity file".to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("read Iroh identity failed: {e}")),
    }
}

fn load_or_create_secret_key(key_path: &Path) -> Result<SecretKey, String> {
    if let Some(key) = existing_identity(std::fs::read_to_string(key_path))? {
        return Ok(key);
    }
    let key = SecretKey::generate();
    let hex = format!("{}\n", encode_hex_32(&key.to_bytes()));
    atomic_write_bytes(key_path, hex.as_bytes(), None, true)
        .map_err(|e| format!("persist iroh key failed: {e}"))?;
    Ok(key)
}

fn build_endpoint_addr(raw_url: &str) -> Result<EndpointAddr, String> {
    let parsed = parse_iroh_url(raw_url).map_err(|e| e.to_string())?;
    let eid: EndpointId = parsed
        .endpoint_id
        .parse()
        .map_err(|e| format!("invalid EndpointId '{}': {e}", parsed.endpoint_id))?;
    let mut addr = EndpointAddr::new(eid);
    for relay in parsed.relay_urls {
        let relay_url: RelayUrl = relay
            .parse()
            .map_err(|e| format!("invalid relay URL: {e}"))?;
        addr = addr.with_relay_url(relay_url);
    }
    for sock in parsed.direct_addrs {
        addr = addr.with_ip_addr(sock);
    }
    Ok(addr)
}

fn inspect_connection_path(conn: &iroh::endpoint::Connection) -> (&'static str, Option<u64>) {
    let paths = conn.paths();
    let selected = paths
        .iter()
        .find(|p| p.is_selected())
        .or_else(|| paths.iter().find(|p| p.is_ip()))
        .or_else(|| paths.iter().next());
    match selected {
        Some(path) => {
            let kind = if path.is_ip() {
                "iroh_direct"
            } else {
                "iroh_relay"
            };
            let rtt_ms = path.rtt().as_millis() as u64;
            (kind, (rtt_ms < 60_000).then_some(rtt_ms))
        }
        None => ("iroh_relay", None),
    }
}

fn spawn_path_watcher(
    conn: iroh::endpoint::Connection,
    conn_id: String,
    stdout_lock: Arc<StdMutex<std::io::Stdout>>,
) -> tokio::task::AbortHandle {
    let jh = tokio::spawn(async move {
        let mut stream = conn.paths_stream();
        let mut last_kind: Option<&'static str> = None;
        let mut last_rtt: Option<u64> = None;
        while let Some(paths) = stream.next().await {
            let selected = paths
                .iter()
                .find(|p| p.is_selected())
                .or_else(|| paths.iter().find(|p| p.is_ip()))
                .or_else(|| paths.iter().next());
            let Some(path) = selected else { continue };
            let kind = if path.is_ip() {
                "iroh_direct"
            } else {
                "iroh_relay"
            };
            let rtt_raw = path.rtt().as_millis() as u64;
            let rtt = (rtt_raw < 60_000).then_some(rtt_raw);
            let rtt_changed = match (last_rtt, rtt) {
                (Some(a), Some(b)) => a.abs_diff(b) >= 20,
                (None, Some(_)) => true,
                _ => false,
            };
            if last_kind != Some(kind) || rtt_changed {
                last_kind = Some(kind);
                last_rtt = rtt;
                emit_event(
                    &stdout_lock,
                    &StdoutEvent::PathUpdate {
                        conn_id: conn_id.clone(),
                        transport_kind: kind.to_string(),
                        rtt_ms: rtt,
                    },
                );
            }
        }
    });
    jh.abort_handle()
}

fn drain_timeout(pairing: bool, default_secs: u64) -> Duration {
    // Older clients half-close after the request. Preserve the Hub's 12 s
    // response window plus a small margin on either side of the bridge.
    Duration::from_secs(if pairing { 14 } else { default_secs })
}

/// Full-duplex relay between a local loopback TCP stream and an Iroh QUIC bi-directional stream,
/// preserving half-close semantics on both ends while bounding drain time on stalled links.
async fn pump_tcp_and_quic(
    tcp: TcpStream,
    mut quic_send: iroh::endpoint::SendStream,
    mut quic_recv: iroh::endpoint::RecvStream,
    pairing: bool,
) {
    let (mut tcp_read, mut tcp_write) = tcp.into_split();
    let c2q = async {
        let _ = tokio::io::copy(&mut tcp_read, &mut quic_send).await;
        let _ = quic_send.finish();
    };
    let q2c = async {
        let _ = tokio::io::copy(&mut quic_recv, &mut tcp_write).await;
        let _ = tcp_write.shutdown().await;
    };
    tokio::pin!(c2q);
    tokio::pin!(q2c);
    tokio::select! {
        _ = &mut c2q => {
            // Local TCP closed first: allow brief half-close drain for pairing/auth replies.
            let _ = tokio::time::timeout(drain_timeout(pairing, 5), &mut q2c).await;
        }
        _ = &mut q2c => {
            // Remote QUIC closed first: allow brief flush for any final outbound bytes.
            let _ = tokio::time::timeout(drain_timeout(pairing, 2), &mut c2q).await;
        }
    }
}

fn snapshot_endpoint_addrs(ep: &Endpoint) -> (Option<String>, Vec<String>) {
    let addr = ep.addr();
    let home_relay = addr
        .relay_urls()
        .next()
        .map(|u| u.to_string().trim_end_matches('/').to_string());
    let direct_addrs = addr.ip_addrs().map(|a| a.to_string()).collect();
    (home_relay, direct_addrs)
}

async fn accept_with_retry<T, F: Future<Output = std::io::Result<T>>>(
    mut accept: impl FnMut() -> F,
) -> T {
    loop {
        match accept().await {
            Ok(connection) => return connection,
            Err(e) => {
                eprintln!("flock-iroh-gateway: control accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

#[tokio::main]
async fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("flock-iroh-gateway: {e}");
            std::process::exit(2);
        }
    };
    let bridge_token = match std::env::var("FLOCK_IROH_BRIDGE_TOKEN") {
        Ok(t) if !t.trim().is_empty() => t.trim().to_string(),
        _ => {
            eprintln!("flock-iroh-gateway: FLOCK_IROH_BRIDGE_TOKEN env var is required");
            std::process::exit(2);
        }
    };

    let secret_key = match load_or_create_secret_key(&args.key_path) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("flock-iroh-gateway: {e}");
            std::process::exit(1);
        }
    };

    let mut quic_builder = QuicTransportConfig::builder().keep_alive_interval(IROH_QUIC_KEEPALIVE);
    if let Ok(idle) = IROH_QUIC_IDLE_TIMEOUT.try_into() {
        quic_builder = quic_builder.max_idle_timeout(Some(idle));
    }
    let quic_cfg = quic_builder.build();

    let ep_builder = match args.relay_mode {
        IrohRelayMode::Default => Endpoint::builder(presets::N0).relay_mode(RelayMode::Default),
        IrohRelayMode::Custom => {
            let Some(ref raw) = args.custom_relay_url else {
                eprintln!(
                    "flock-iroh-gateway: --custom-relay-url is required when --relay-mode custom"
                );
                std::process::exit(1);
            };
            let relay_url: RelayUrl = match raw.parse() {
                Ok(u) => u,
                Err(e) => {
                    eprintln!("flock-iroh-gateway: invalid custom relay URL: {e}");
                    std::process::exit(1);
                }
            };
            Endpoint::builder(presets::N0)
                .relay_mode(RelayMode::Custom(RelayMap::from_iter([relay_url])))
        }
        IrohRelayMode::Disabled => {
            Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled)
        }
    };

    let endpoint = match ep_builder
        .secret_key(secret_key)
        .alpns(vec![ALPN_FEDERATION.to_vec(), ALPN_PAIRING.to_vec()])
        .transport_config(quic_cfg)
        .bind()
        .await
    {
        Ok(ep) => ep,
        Err(e) => {
            eprintln!("flock-iroh-gateway: bind iroh endpoint failed: {e}");
            std::process::exit(1);
        }
    };

    let ctrl_listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("flock-iroh-gateway: bind loopback control listener failed: {e}");
            endpoint.close().await;
            std::process::exit(1);
        }
    };
    let control_port = ctrl_listener.local_addr().unwrap().port();
    let stdout_lock = Arc::new(StdMutex::new(std::io::stdout()));

    let (home_relay, direct_addrs) = snapshot_endpoint_addrs(&endpoint);
    emit_event(
        &stdout_lock,
        &StdoutEvent::Ready {
            control_port,
            endpoint_id: endpoint.id().to_string(),
            home_relay: home_relay.clone(),
            direct_addrs: direct_addrs.clone(),
        },
    );

    // Watch stdin EOF so the sidecar terminates automatically if parent flockd exits or crashes.
    let ep_stdin = endpoint.clone();
    tokio::spawn(async move {
        let mut stdin = tokio::io::stdin();
        let mut buf = [0u8; 64];
        loop {
            match stdin.read(&mut buf).await {
                Ok(0) | Err(_) => {
                    ep_stdin.close().await;
                    std::process::exit(0);
                }
                Ok(_) => {}
            }
        }
    });

    // Periodic endpoint status reporter (captures home_relay discovery after bind).
    let ep_status = endpoint.clone();
    let stdout_status = Arc::clone(&stdout_lock);
    tokio::spawn(async move {
        let mut last = (home_relay, direct_addrs);
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let cur = snapshot_endpoint_addrs(&ep_status);
            if cur != last {
                last = cur.clone();
                emit_event(
                    &stdout_status,
                    &StdoutEvent::Status {
                        home_relay: cur.0,
                        direct_addrs: cur.1,
                    },
                );
            }
        }
    });

    // Outbound dial bridge: accept loopback TCP connections from flockd and connect over Iroh QUIC.
    let ep_out = endpoint.clone();
    let tok_out = bridge_token.clone();
    let stdout_out = Arc::clone(&stdout_lock);
    tokio::spawn(async move {
        loop {
            let (mut tcp, _) = accept_with_retry(|| ctrl_listener.accept()).await;
            let _ = tcp.set_nodelay(true);
            let ep = ep_out.clone();
            let expected_tok = tok_out.clone();
            let stdout_c = Arc::clone(&stdout_out);
            tokio::spawn(async move {
                let cmd: OutboundDialCommand = match tokio::time::timeout(
                    IROH_HANDSHAKE_TIMEOUT,
                    read_prefixed_json(&mut tcp, MAX_CTRL_FRAME_BYTES),
                )
                .await
                {
                    Ok(Ok(c)) => c,
                    _ => return,
                };
                if !constant_time_eq(&cmd.token, &expected_tok) {
                    let _ = write_prefixed_json(
                        &mut tcp,
                        &OutboundDialReply {
                            ok: false,
                            transport_kind: None,
                            rtt_ms: None,
                            remote_id: None,
                            error: Some("unauthorized bridge token".to_string()),
                        },
                    )
                    .await;
                    return;
                }
                let addr = match build_endpoint_addr(&cmd.target_url) {
                    Ok(a) => a,
                    Err(e) => {
                        let _ = write_prefixed_json(
                            &mut tcp,
                            &OutboundDialReply {
                                ok: false,
                                transport_kind: None,
                                rtt_ms: None,
                                remote_id: None,
                                error: Some(e),
                            },
                        )
                        .await;
                        return;
                    }
                };
                let alpn_bytes = cmd.alpn.as_bytes();
                let conn = match tokio::time::timeout(
                    IROH_CONNECT_TIMEOUT,
                    ep.connect(addr, alpn_bytes),
                )
                .await
                {
                    Ok(Ok(c)) => c,
                    Ok(Err(e)) => {
                        let _ = write_prefixed_json(
                            &mut tcp,
                            &OutboundDialReply {
                                ok: false,
                                transport_kind: None,
                                rtt_ms: None,
                                remote_id: None,
                                error: Some(format!("iroh connect failed: {e}")),
                            },
                        )
                        .await;
                        return;
                    }
                    Err(_) => {
                        let _ = write_prefixed_json(
                            &mut tcp,
                            &OutboundDialReply {
                                ok: false,
                                transport_kind: None,
                                rtt_ms: None,
                                remote_id: None,
                                error: Some("iroh connect timeout".to_string()),
                            },
                        )
                        .await;
                        return;
                    }
                };

                let (quic_send, quic_recv) =
                    match tokio::time::timeout(IROH_HANDSHAKE_TIMEOUT, conn.open_bi()).await {
                        Ok(Ok(pair)) => pair,
                        Ok(Err(e)) => {
                            conn.close(1u32.into(), b"open_bi_failed");
                            let _ = write_prefixed_json(
                                &mut tcp,
                                &OutboundDialReply {
                                    ok: false,
                                    transport_kind: None,
                                    rtt_ms: None,
                                    remote_id: None,
                                    error: Some(format!("iroh open_bi failed: {e}")),
                                },
                            )
                            .await;
                            return;
                        }
                        Err(_) => {
                            conn.close(1u32.into(), b"open_bi_timeout");
                            let _ = write_prefixed_json(
                                &mut tcp,
                                &OutboundDialReply {
                                    ok: false,
                                    transport_kind: None,
                                    rtt_ms: None,
                                    remote_id: None,
                                    error: Some("iroh open_bi timeout".to_string()),
                                },
                            )
                            .await;
                            return;
                        }
                    };

                let (kind, rtt) = inspect_connection_path(&conn);
                let remote_id = conn.remote_id().to_string();
                if write_prefixed_json(
                    &mut tcp,
                    &OutboundDialReply {
                        ok: true,
                        transport_kind: Some(kind.to_string()),
                        rtt_ms: rtt,
                        remote_id: Some(remote_id),
                        error: None,
                    },
                )
                .await
                .is_err()
                {
                    conn.close(0u32.into(), b"bridge_closed");
                    return;
                }

                let pw = if alpn_bytes == ALPN_FEDERATION {
                    Some(spawn_path_watcher(conn.clone(), cmd.conn_id, stdout_c))
                } else {
                    None
                };

                pump_tcp_and_quic(tcp, quic_send, quic_recv, alpn_bytes == ALPN_PAIRING).await;

                if let Some(h) = pw {
                    h.abort();
                }
                let _ = tokio::time::timeout(Duration::from_millis(250), conn.closed()).await;
                conn.close(0u32.into(), b"done");
            });
        }
    });

    // Inbound QUIC accept loop: bridge incoming ALPN streams to flockd's local inbound_port.
    while let Some(incoming) = endpoint.accept().await {
        let inbound_port = args.inbound_port;
        let tok_in = bridge_token.clone();
        let stdout_in = Arc::clone(&stdout_lock);
        tokio::spawn(async move {
            let conn = match incoming.await {
                Ok(c) => c,
                Err(_) => return,
            };
            let alpn = conn.alpn().to_vec();
            if alpn.as_slice() != ALPN_FEDERATION && alpn.as_slice() != ALPN_PAIRING {
                conn.close(3u32.into(), b"unknown_alpn");
                return;
            }
            let (quic_send, quic_recv) =
                match tokio::time::timeout(IROH_HANDSHAKE_TIMEOUT, conn.accept_bi()).await {
                    Ok(Ok(pair)) => pair,
                    _ => {
                        conn.close(1u32.into(), b"no_bi_stream");
                        return;
                    }
                };

            let mut tcp = match tokio::time::timeout(
                Duration::from_secs(5),
                TcpStream::connect(("127.0.0.1", inbound_port)),
            )
            .await
            {
                Ok(Ok(s)) => s,
                _ => {
                    conn.close(2u32.into(), b"hub_bridge_unavailable");
                    return;
                }
            };
            let _ = tcp.set_nodelay(true);

            let conn_id = Uuid::new_v4().to_string();
            let (kind, rtt) = inspect_connection_path(&conn);
            let header = InboundBridgeHeader {
                token: tok_in,
                conn_id: conn_id.clone(),
                alpn: String::from_utf8_lossy(&alpn).to_string(),
                remote_id: conn.remote_id().to_string(),
                transport_kind: kind.to_string(),
                rtt_ms: rtt,
            };
            if write_prefixed_json(&mut tcp, &header).await.is_err() {
                conn.close(2u32.into(), b"hub_bridge_header_failed");
                return;
            }

            let pw = if alpn.as_slice() == ALPN_FEDERATION {
                Some(spawn_path_watcher(conn.clone(), conn_id, stdout_in))
            } else {
                None
            };

            pump_tcp_and_quic(tcp, quic_send, quic_recv, alpn.as_slice() == ALPN_PAIRING).await;

            if let Some(h) = pw {
                h.abort();
            }
            let _ = tokio::time::timeout(Duration::from_millis(500), conn.closed()).await;
            conn.close(0u32.into(), b"done");
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;

    #[tokio::test]
    async fn accept_backs_off_and_recovers() {
        let mut attempts = 0;
        let accept = accept_with_retry(|| {
            attempts += 1;
            std::future::ready(if attempts == 1 {
                Err(std::io::ErrorKind::ConnectionAborted.into())
            } else {
                Ok(attempts)
            })
        });
        tokio::pin!(accept);
        tokio::select! {
            biased;
            _ = &mut accept => panic!("retried without waiting"),
            _ = std::future::ready(()) => {}
        }
        assert_eq!(accept.await, 2);
    }

    #[test]
    fn dial_stages_leave_two_seconds_for_the_hub() {
        // Keep this budget in sync with the Hub's IROH_DIAL_TIMEOUT.
        let hub_timeout = Duration::from_secs(20);
        let stages = IROH_CONNECT_TIMEOUT + IROH_HANDSHAKE_TIMEOUT;
        assert!(stages + Duration::from_secs(2) <= hub_timeout);
    }

    #[test]
    fn pairing_half_close_allows_the_full_response_window() {
        for previous in [2, 5] {
            assert!(drain_timeout(true, previous) > Duration::from_secs(12));
            assert_eq!(
                drain_timeout(false, previous),
                Duration::from_secs(previous)
            );
        }
    }

    #[test]
    fn only_missing_identity_allows_creation() {
        assert!(matches!(
            existing_identity(Err(ErrorKind::NotFound.into())),
            Ok(None)
        ));
        for kind in [
            ErrorKind::PermissionDenied,
            ErrorKind::Other,
            ErrorKind::InvalidData,
        ] {
            assert!(existing_identity(Err(kind.into())).is_err());
        }
        assert!(existing_identity(Ok(String::new())).is_err());
    }
}
