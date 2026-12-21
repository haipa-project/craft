use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use anyhow::{bail, Context, Result};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::platform::Platform;
use crate::protocol::{
    ClientInfo, HandshakeParams, HandshakeResult, Move, MoveParams, MoveResult, PlatformInfo,
    ResponseError, SessionCloseParams, SessionOpenParams, SessionOpenResult, METHOD_HANDSHAKE,
    METHOD_MOVE, METHOD_SESSION_CLOSE, METHOD_SESSION_OPEN, PROTOCOL_NAME, PROTOCOL_VERSION,
};
use crate::theta::validate_theta;

pub const CLIENT_NAME: &str = "haipa-craft";
pub const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn engine_binary(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(path) = explicit {
        return path;
    }
    if let Ok(path) = std::env::var("HAIPA_ENGINE") {
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    PathBuf::from("haipa_engine")
}

pub fn probe_engine(binary: &Path) -> Result<HandshakeResult> {
    let client = EngineClient::spawn(binary)?;
    Ok(client.handshake().clone())
}

pub struct EngineClient {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    handshake: HandshakeResult,
}

impl EngineClient {
    pub fn spawn(binary: &Path) -> Result<Self> {
        let mut child = Command::new(binary)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| {
                format!(
                    "cannot start engine service {}; pass --engine <path> or set HAIPA_ENGINE",
                    binary.display()
                )
            })?;
        let stdin = child.stdin.take().context("engine stdin was not piped")?;
        let stdout = child.stdout.take().context("engine stdout was not piped")?;
        let mut client = Self {
            child,
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
            next_id: 1,
            handshake: HandshakeResult {
                protocol: String::new(),
                version: 0,
                engine: crate::protocol::EngineInfo {
                    name: String::new(),
                    version: String::new(),
                },
                platforms: Vec::new(),
            },
        };
        let result: HandshakeResult = client.call(
            METHOD_HANDSHAKE,
            &HandshakeParams {
                protocol: PROTOCOL_NAME.to_string(),
                version: PROTOCOL_VERSION,
                client: ClientInfo {
                    name: CLIENT_NAME.to_string(),
                    version: CLIENT_VERSION.to_string(),
                },
            },
        )?;
        if result.protocol != PROTOCOL_NAME || result.version != PROTOCOL_VERSION {
            bail!(
                "engine handshake is {} version {}, expected {} version {}",
                result.protocol,
                result.version,
                PROTOCOL_NAME,
                PROTOCOL_VERSION
            );
        }
        for platform in Platform::ALL {
            let info = result.platform(platform).map_err(anyhow::Error::msg)?;
            if info.theta_dim != info.default_theta.len() || info.theta_dim == 0 {
                bail!("engine platform {platform} reports an inconsistent theta dimension");
            }
            if !info.default_theta.iter().all(|value| value.is_finite()) {
                bail!("engine platform {platform} default theta contains non-finite values");
            }
            info.search_defaults.validate().map_err(|reason| {
                anyhow::anyhow!("engine platform {platform} search defaults are invalid: {reason}")
            })?;
        }
        client.handshake = result;
        Ok(client)
    }

    pub fn handshake(&self) -> &HandshakeResult {
        &self.handshake
    }

    pub fn platform_info(&self, platform: Platform) -> Result<&PlatformInfo> {
        self.handshake
            .platform(platform)
            .map_err(anyhow::Error::msg)
    }

    pub fn default_theta(&self, platform: Platform) -> Result<Vec<f64>> {
        Ok(self.platform_info(platform)?.default_theta.clone())
    }

    pub fn open_session(&mut self, params: &SessionOpenParams) -> Result<()> {
        let info = self.platform_info(params.platform)?;
        validate_theta(&params.theta, info.theta_dim)?;
        params.options.validate().map_err(anyhow::Error::msg)?;
        if params.session == 0 {
            bail!("session id must be nonzero");
        }
        let result: SessionOpenResult = self.call(METHOD_SESSION_OPEN, params)?;
        if result.session != params.session {
            bail!(
                "engine opened session {}, requested {}",
                result.session,
                params.session
            );
        }
        Ok(())
    }

    pub fn move_piece(&mut self, params: &MoveParams) -> Result<Option<Move>> {
        if params.board.len() != crate::protocol::BOARD_HEIGHT {
            bail!(
                "board needs {} rows, got {}",
                crate::protocol::BOARD_HEIGHT,
                params.board.len()
            );
        }
        let result: MoveResult = self.call(METHOD_MOVE, params)?;
        Ok(result.movement)
    }

    pub fn close_session(&mut self, session: u64) -> Result<()> {
        let result: SessionOpenResult =
            self.call(METHOD_SESSION_CLOSE, &SessionCloseParams { session })?;
        if result.session != session {
            bail!(
                "engine closed session {}, requested {}",
                result.session,
                session
            );
        }
        Ok(())
    }

    fn call<T: DeserializeOwned>(&mut self, method: &str, params: &impl Serialize) -> Result<T> {
        let id = self.next_id;
        self.next_id += 1;
        let frame = serde_json::json!({"id": id, "method": method, "params": params});
        let line = serde_json::to_string(&frame).context("cannot encode engine request")?;
        {
            let stdin = self.stdin.as_mut().context("engine stdin is closed")?;
            stdin
                .write_all(line.as_bytes())
                .context("cannot write engine request")?;
            stdin
                .write_all(b"\n")
                .context("cannot write engine request")?;
            stdin.flush().context("cannot flush engine request")?;
        }
        let mut response = String::new();
        let read = self
            .stdout
            .read_line(&mut response)
            .context("cannot read engine response")?;
        if read == 0 {
            let status = self.child.try_wait().ok().flatten();
            match status {
                Some(status) => bail!("engine service closed stdout before answering {method}; engine exited with {status}"),
                None => bail!("engine service closed stdout before answering {method}"),
            }
        }
        let frame: Value = serde_json::from_str(response.trim_end()).with_context(|| {
            format!(
                "engine sent invalid JSON while answering {method}: {}",
                response.trim_end()
            )
        })?;
        let response_id = frame.get("id").and_then(Value::as_u64);
        if response_id != Some(id) {
            bail!("engine response id {response_id:?} does not match request id {id}");
        }
        if let Some(error) = frame.get("error") {
            let error: ResponseError =
                serde_json::from_value(error.clone()).context("invalid engine error frame")?;
            bail!("engine error [{}]: {}", error.code, error.message);
        }
        let result = frame
            .get("result")
            .cloned()
            .context("engine response has no result")?;
        serde_json::from_value(result)
            .with_context(|| format!("invalid result for engine method {method}"))
    }
}

impl Drop for EngineClient {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
