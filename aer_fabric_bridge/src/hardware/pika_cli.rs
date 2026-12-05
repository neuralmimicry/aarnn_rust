// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The Pi.Ka through the `pika` tool (crates/aarnn-an231), kept out of
//! process so this crate keeps building on its own.
//!
//! `pika serve` owns the board for its whole life (it holds the board lock,
//! so `pika status`/`pika program` fail with "busy" while it runs) and
//! answers one JSON request per line on TCP. Requests go to it first; the
//! `pika` CLI is only used when nothing listens at the serve address.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use serde_json::{Value, json};
use tokio::process::Command;

/// Default `pika serve` listen address (its `--listen` default).
pub const DEFAULT_SERVE_ADDR: &str = "127.0.0.1:7979";
const SERVE_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const SERVE_STATUS_TIMEOUT: Duration = Duration::from_secs(2);
/// Primary configuration resets and reprograms all four chips and waits for
/// ACTIVATE; the service may also be finishing a heal when we connect.
const SERVE_PROGRAM_TIMEOUT: Duration = Duration::from_secs(10);

/// Status pins as reported by `pika status` (and `pika serve`'s `pins`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
pub struct PikaStatus {
    pub cfgflg_b: bool,
    pub activate: bool,
    pub err_b: bool,
    pub reset_b: bool,
}

impl PikaStatus {
    /// Out of reset, clocked (ERR_B high) and configured (ACTIVATE high).
    pub fn ready(&self) -> bool {
        self.reset_b && self.err_b && self.activate
    }
}

/// Which path answered a board request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    Serve,
    Cli,
}

/// Board status from `pika serve` or `pika status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardStatus {
    pub pins: PikaStatus,
    pub ready: bool,
    /// Fingerprint of the primary stream serve last programmed (serve only).
    pub primary: Option<String>,
    pub via: Via,
}

/// `pika serve`'s `status` result.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct ServeStatus {
    pub pins: PikaStatus,
    pub ready: bool,
    #[serde(default)]
    pub updates_applied: Option<u64>,
    #[serde(default)]
    pub primary: Option<String>,
}

/// Why a `pika serve` request did not succeed.
#[derive(Debug)]
pub enum ServeError {
    /// Nothing accepted the connection (refused, timed out, no route): the
    /// service is not running, so the `pika` CLI may own the board instead.
    Unreachable(std::io::Error),
    /// The service took the connection but the request failed (its error
    /// reply, a timeout or a malformed answer). Serve owns the board, so
    /// the CLI would only get "busy": never fall back on this.
    Failed(anyhow::Error),
}

impl ServeError {
    /// Only an unreachable service lets the CLI try instead.
    pub fn falls_back_to_cli(&self) -> bool {
        matches!(self, ServeError::Unreachable(_))
    }
}

impl std::fmt::Display for ServeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServeError::Unreachable(e) => write!(f, "pika serve not reachable: {e}"),
            ServeError::Failed(e) => write!(f, "{e:#}"),
        }
    }
}

/// `pika serve` address from configuration: `None` for "off" (or empty).
pub fn parse_serve_addr(raw: &str) -> anyhow::Result<Option<SocketAddr>> {
    let raw = raw.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("off") {
        return Ok(None);
    }
    raw.parse::<SocketAddr>()
        .map(Some)
        .with_context(|| format!("invalid pika serve address '{raw}' (ip:port or \"off\")"))
}

/// One serve reply line: `{"ok":true,"result":..}` or `{"ok":false,"error":".."}`.
pub fn parse_serve_reply(line: &str) -> anyhow::Result<Value> {
    let line = line.trim();
    if line.is_empty() {
        anyhow::bail!("pika serve closed the connection without a reply");
    }
    let reply: Value = serde_json::from_str(line)
        .with_context(|| format!("pika serve sent a malformed reply: {line}"))?;
    match reply.get("ok").and_then(Value::as_bool) {
        Some(true) => Ok(reply.get("result").cloned().unwrap_or(Value::Null)),
        Some(false) => anyhow::bail!(
            "pika serve: {}",
            reply
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("request failed without an error message")
        ),
        None => anyhow::bail!("pika serve reply has no \"ok\" field: {line}"),
    }
}

pub fn parse_serve_status(result: Value) -> anyhow::Result<ServeStatus> {
    serde_json::from_value(result).context("parsing pika serve status result")
}

/// One request/reply exchange (blocking).
fn serve_exchange(
    addr: SocketAddr,
    request: &Value,
    read_timeout: Duration,
) -> Result<Value, ServeError> {
    let stream = TcpStream::connect_timeout(&addr, SERVE_CONNECT_TIMEOUT)
        .map_err(ServeError::Unreachable)?;
    let failed = |e: std::io::Error, what: &str| {
        ServeError::Failed(anyhow::Error::new(e).context(format!("pika serve at {addr}: {what}")))
    };
    stream
        .set_read_timeout(Some(read_timeout))
        .map_err(|e| failed(e, "setting the read timeout"))?;
    stream
        .set_write_timeout(Some(SERVE_STATUS_TIMEOUT))
        .map_err(|e| failed(e, "setting the write timeout"))?;
    (&stream)
        .write_all(format!("{request}\n").as_bytes())
        .map_err(|e| failed(e, "sending the request"))?;
    let mut line = String::new();
    BufReader::new(&stream)
        .read_line(&mut line)
        .map_err(|e| failed(e, "reading the reply"))?;
    parse_serve_reply(&line).map_err(ServeError::Failed)
}

async fn serve_request(
    addr: SocketAddr,
    request: Value,
    read_timeout: Duration,
) -> Result<Value, ServeError> {
    tokio::task::spawn_blocking(move || serve_exchange(addr, &request, read_timeout))
        .await
        .map_err(|e| ServeError::Failed(anyhow::anyhow!("pika serve request task: {e}")))?
}

/// `{"op":"status"}` to `pika serve`.
pub async fn serve_status(addr: SocketAddr) -> Result<ServeStatus, ServeError> {
    let result = serve_request(addr, json!({"op": "status"}), SERVE_STATUS_TIMEOUT).await?;
    parse_serve_status(result).map_err(ServeError::Failed)
}

/// `{"op":"program","file":..}` to `pika serve`: the service reads the file
/// itself (and may only accept files inside its state directory), so the
/// path is sent absolute and its error text is passed through.
pub async fn serve_program(addr: SocketAddr, ahf: &Path) -> Result<Value, ServeError> {
    let file = std::path::absolute(ahf)
        .with_context(|| format!("resolving {}", ahf.display()))
        .map_err(ServeError::Failed)?;
    let file = file
        .to_str()
        .with_context(|| format!("{} is not valid UTF-8", file.display()))
        .map_err(ServeError::Failed)?
        .to_string();
    serve_request(
        addr,
        json!({"op": "program", "file": file}),
        SERVE_PROGRAM_TIMEOUT,
    )
    .await
}

/// Board status from `pika serve` at `serve`, else (only when nothing
/// listens there) from `cli status`. `Ok(None)` when neither is available.
pub async fn board_status(
    serve: Option<SocketAddr>,
    cli: Option<&str>,
) -> anyhow::Result<Option<BoardStatus>> {
    if let Some(addr) = serve {
        match serve_status(addr).await {
            Ok(s) => {
                return Ok(Some(BoardStatus {
                    pins: s.pins,
                    ready: s.ready,
                    primary: s.primary,
                    via: Via::Serve,
                }));
            }
            Err(ServeError::Unreachable(e)) => {
                tracing::debug!(addr = %addr, error = %e, "pika serve not reachable");
            }
            Err(ServeError::Failed(e)) => anyhow::bail!("pika serve at {addr} status: {e:#}"),
        }
    }
    let Some(cli) = cli else {
        return Ok(None);
    };
    let pins = status(cli).await?;
    Ok(Some(BoardStatus {
        pins,
        ready: pins.ready(),
        primary: None,
        via: Via::Cli,
    }))
}

/// Primary-configure the board from one .ahf through `pika serve`, else
/// (only when nothing listens there) through `cli program`.
pub async fn board_program(
    serve: Option<SocketAddr>,
    cli: Option<&str>,
    ahf: &Path,
) -> anyhow::Result<(String, Via)> {
    let mut unreachable = None;
    if let Some(addr) = serve {
        match serve_program(addr, ahf).await {
            Ok(report) => return Ok((report.to_string(), Via::Serve)),
            Err(ServeError::Unreachable(e)) => {
                tracing::debug!(addr = %addr, error = %e, "pika serve not reachable");
                unreachable = Some((addr, e));
            }
            Err(ServeError::Failed(e)) => anyhow::bail!(
                "programming {} through pika serve at {addr}: {e:#}",
                ahf.display()
            ),
        }
    }
    let Some(cli) = cli else {
        match unreachable {
            Some((addr, e)) => anyhow::bail!(
                "configuring {}: pika serve at {addr} is not reachable ({e}) and hardware.pika_cli is not set",
                ahf.display()
            ),
            None => anyhow::bail!(
                "configuring {} needs pika serve (hardware.pika_serve_addr) or hardware.pika_cli (the pika tool from crates/aarnn-an231)",
                ahf.display()
            ),
        }
    };
    Ok((program(cli, ahf).await?, Via::Cli))
}

pub fn parse_status(json: &str) -> anyhow::Result<PikaStatus> {
    serde_json::from_str(json.trim()).context("parsing `pika status` output")
}

pub async fn status(cli: &str) -> anyhow::Result<PikaStatus> {
    let out = Command::new(cli)
        .arg("status")
        .output()
        .await
        .with_context(|| format!("running {cli} status"))?;
    if !out.status.success() {
        anyhow::bail!(
            "{cli} status failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    parse_status(&String::from_utf8_lossy(&out.stdout))
}

/// Primary-configure every chip from one .ahf (`pika program`).
pub async fn program(cli: &str, ahf: &Path) -> anyhow::Result<String> {
    let out = Command::new(cli)
        .arg("program")
        .arg(ahf)
        .output()
        .await
        .with_context(|| format!("running {cli} program"))?;
    if !out.status.success() {
        anyhow::bail!(
            "{cli} program {} failed: {}",
            ahf.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const READY: &str = r#"{"ok":true,"result":{"pins":{"activate":true,"cfgflg_b":true,"err_b":true,"reset_b":true},"primary":"fnv1a64:9069df44571e5a0d:445","ready":true,"updates_applied":0}}"#;
    const NO_CLI: &str = "/nonexistent/aer-bridge-test/pika";

    /// A one-shot `pika serve`: answers one connection with `reply` and
    /// hands back the request line it received.
    fn fake_serve(reply: &'static str) -> (SocketAddr, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let mut out = &stream;
            writeln!(out, "{reply}").unwrap();
            line
        });
        (addr, handle)
    }

    /// An address nothing listens on (bound, then released).
    fn closed_addr() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    }

    #[test]
    fn ready_needs_reset_released_clock_and_configuration() {
        let s = parse_status(r#"{"cfgflg_b":true,"activate":true,"err_b":true,"reset_b":true}"#)
            .unwrap();
        assert!(s.ready());
        let held =
            parse_status(r#"{"cfgflg_b":true,"activate":false,"err_b":false,"reset_b":false}"#)
                .unwrap();
        assert!(!held.ready());
        assert!(parse_status("not json").is_err());
    }

    #[test]
    fn serve_replies_parse() {
        let status = parse_serve_status(parse_serve_reply(READY).unwrap()).unwrap();
        assert!(status.ready && status.pins.ready());
        assert_eq!(
            status.primary.as_deref(),
            Some("fnv1a64:9069df44571e5a0d:445")
        );
        assert_eq!(status.updates_applied, Some(0));
        let fresh = r#"{"ok":true,"result":{"pins":{"activate":false,"cfgflg_b":true,"err_b":true,"reset_b":true},"ready":false,"updates_applied":null,"primary":null}}"#;
        let fresh = parse_serve_status(parse_serve_reply(fresh).unwrap()).unwrap();
        assert!(!fresh.ready && fresh.primary.is_none());
        let err = parse_serve_reply(r#"{"ok":false,"error":"/tmp/x.ahf: outside /var/lib/pika"}"#)
            .unwrap_err()
            .to_string();
        assert!(err.contains("outside /var/lib/pika"), "{err}");
        assert!(parse_serve_reply("").is_err());
        assert!(parse_serve_reply("not json").is_err());
        assert!(parse_serve_reply(r#"{"result":{}}"#).is_err());
        assert!(parse_serve_status(json!({"ready": true})).is_err());
    }

    #[test]
    fn serve_addresses_parse() {
        assert_eq!(
            parse_serve_addr(DEFAULT_SERVE_ADDR).unwrap(),
            Some("127.0.0.1:7979".parse().unwrap())
        );
        assert_eq!(parse_serve_addr("off").unwrap(), None);
        assert_eq!(parse_serve_addr(" OFF ").unwrap(), None);
        assert_eq!(parse_serve_addr("").unwrap(), None);
        assert!(parse_serve_addr("localhost").is_err());
    }

    #[tokio::test]
    async fn status_comes_from_serve_when_it_answers() {
        let (addr, server) = fake_serve(READY);
        let status = board_status(Some(addr), Some(NO_CLI))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status.via, Via::Serve);
        assert!(status.ready);
        let request: Value = serde_json::from_str(&server.join().unwrap()).unwrap();
        assert_eq!(request, json!({"op": "status"}));
    }

    #[tokio::test]
    async fn serve_errors_do_not_fall_back_to_the_cli() {
        let (addr, server) = fake_serve(r#"{"ok":false,"error":"board not ready"}"#);
        let err = board_status(Some(addr), Some(NO_CLI))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("board not ready"), "{err}");
        assert!(!err.contains(NO_CLI), "{err}");
        server.join().unwrap();
    }

    #[tokio::test]
    async fn unreachable_serve_falls_back_to_the_cli() {
        let addr = closed_addr();
        let err = serve_status(addr).await.unwrap_err();
        assert!(err.falls_back_to_cli(), "{err}");
        // The CLI was tried (and is missing here).
        let err = board_status(Some(addr), Some(NO_CLI))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains(NO_CLI), "{err}");
        // Neither path available: the caller keeps its spidev probe.
        assert!(board_status(Some(addr), None).await.unwrap().is_none());
        assert!(board_status(None, None).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn program_goes_through_serve_with_an_absolute_path() {
        let (addr, server) = fake_serve(r#"{"ok":true,"result":{"bytes":445,"activate":true}}"#);
        let (report, via) = board_program(Some(addr), Some(NO_CLI), Path::new("design.ahf"))
            .await
            .unwrap();
        assert_eq!(via, Via::Serve);
        assert!(report.contains("445"), "{report}");
        let request: Value = serde_json::from_str(&server.join().unwrap()).unwrap();
        assert_eq!(request["op"], "program");
        let file = request["file"].as_str().unwrap();
        assert!(
            Path::new(file).is_absolute() && file.ends_with("design.ahf"),
            "{file}"
        );
    }

    #[tokio::test]
    async fn program_surfaces_serve_errors_without_falling_back() {
        let (addr, server) = fake_serve(
            r#"{"ok":false,"error":"/home/pi/x.ahf: not inside the state directory /var/lib/pika"}"#,
        );
        let err = board_program(Some(addr), Some(NO_CLI), Path::new("/home/pi/x.ahf"))
            .await
            .unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("not inside the state directory"), "{text}");
        assert!(!text.contains(NO_CLI), "{text}");
        server.join().unwrap();
    }

    #[tokio::test]
    async fn program_falls_back_to_the_cli_only_when_serve_is_unreachable() {
        let addr = closed_addr();
        let err = board_program(Some(addr), Some(NO_CLI), Path::new("/x.ahf"))
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains(NO_CLI), "{err:#}");
        let err = board_program(Some(addr), None, Path::new("/x.ahf"))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("not reachable") && err.contains("pika_cli"),
            "{err}"
        );
        let err = board_program(None, None, Path::new("/x.ahf"))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("pika_serve_addr"), "{err}");
    }
}
