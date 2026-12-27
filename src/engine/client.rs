use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use anyhow::{bail, Context, Result};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::platform::Platform;
use crate::progress::LogSink;
use crate::protocol::{
    ConfigureParams, ConfigureResult, HandshakeParams, HandshakeResult, Move, MoveParams,
    MoveResponse, PlatformInfo, ResponseError, COMMAND_CONFIGURE, COMMAND_HANDSHAKE, COMMAND_MOVE,
    PROTOCOL_NAME, PROTOCOL_VERSION,
};
use crate::theta::validate_theta;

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

const STDERR_TAIL_LINES: usize = 8;

pub struct EngineClient {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    binary: PathBuf,
    handshake: HandshakeResult,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_thread: Option<JoinHandle<()>>,
}

impl EngineClient {
    pub fn spawn(binary: &Path) -> Result<Self> {
        Self::spawn_with_log(binary, None)
    }

    pub fn spawn_with_log(binary: &Path, log: Option<LogSink>) -> Result<Self> {
        let mut child = Command::new(binary)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| {
                format!(
                    "cannot start engine service {}; check the configured engine path (--engine/--engine-first/--engine-second, HAIPA_ENGINE, or the TUI engine selector)",
                    binary.display()
                )
            })?;
        let stdin = child.stdin.take().context("engine stdin was not piped")?;
        let stdout = child.stdout.take().context("engine stdout was not piped")?;
        let stderr = child.stderr.take().context("engine stderr was not piped")?;
        let stderr_tail = Arc::new(Mutex::new(VecDeque::new()));
        let tail = Arc::clone(&stderr_tail);
        let binary_label = binary.display().to_string();
        let stderr_thread = thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if trimmed.is_empty() {
                    continue;
                }
                {
                    let mut tail = tail.lock().expect("engine stderr tail poisoned");
                    if tail.len() == STDERR_TAIL_LINES {
                        tail.pop_front();
                    }
                    tail.push_back(trimmed.to_string());
                }
                if let Some(log) = &log {
                    log(&format!("engine {binary_label}: {trimmed}"));
                }
            }
        });
        let mut client = Self {
            child,
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
            binary: binary.to_path_buf(),
            stderr_tail,
            stderr_thread: Some(stderr_thread),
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
            COMMAND_HANDSHAKE,
            &HandshakeParams {
                protocol: PROTOCOL_NAME.to_string(),
                version: PROTOCOL_VERSION,
            },
        )?;
        if result.protocol != PROTOCOL_NAME || result.version != PROTOCOL_VERSION {
            bail!(
                "engine {} handshake is {} version {}, expected {} version {}",
                binary.display(),
                result.protocol,
                result.version,
                PROTOCOL_NAME,
                PROTOCOL_VERSION
            );
        }
        if result.platforms.len() != Platform::ALL.len()
            || result
                .platforms
                .iter()
                .zip(Platform::ALL)
                .any(|(info, expected)| info.name != expected)
        {
            bail!(
                "engine {} handshake must report platforms toj, botris, io in order",
                binary.display()
            );
        }
        for platform in Platform::ALL {
            let info = result
                .platform(platform)
                .map_err(|message| anyhow::anyhow!("engine {}: {message}", binary.display()))?;
            if info.theta_dim != info.default_theta.len() || info.theta_dim == 0 {
                bail!(
                    "engine {} platform {platform} reports an inconsistent theta dimension",
                    binary.display()
                );
            }
            if !info.default_theta.iter().all(|value| value.is_finite()) {
                bail!(
                    "engine {} platform {platform} default theta contains non-finite values",
                    binary.display()
                );
            }
            if info.board_width != crate::protocol::BOARD_WIDTH {
                bail!(
                    "engine {} platform {platform} reports board width {}, expected {}",
                    binary.display(),
                    info.board_width,
                    crate::protocol::BOARD_WIDTH
                );
            }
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

    pub fn configure(&mut self, params: &ConfigureParams) -> Result<()> {
        let info = self.platform_info(params.platform)?;
        validate_theta(&params.theta, info.theta_dim)?;
        params.validate().map_err(anyhow::Error::msg)?;
        let _: ConfigureResult = self.call(COMMAND_CONFIGURE, params)?;
        Ok(())
    }

    pub fn move_piece(&mut self, params: &MoveParams) -> Result<MoveResponse> {
        params.validate().map_err(anyhow::Error::msg)?;
        let value: Value = self.call(COMMAND_MOVE, params)?;
        let object = value
            .as_object()
            .context("engine move response must be an object")?;
        if let Some(stall_value) = object.get("stall") {
            let stall = stall_value
                .as_bool()
                .context("engine stall field must be a boolean")?;
            if stall {
                if !params.allow_stall {
                    bail!("engine returned stall=true while allow_stall=false");
                }
                if object.contains_key("move") {
                    bail!("engine move response contains both move and stall");
                }
                let reason = match object.get("reason") {
                    None | Some(Value::Null) => None,
                    Some(value) => Some(
                        value
                            .as_str()
                            .context("engine stall reason must be a string")?
                            .to_string(),
                    ),
                };
                let confidence = match object.get("confidence") {
                    None | Some(Value::Null) => None,
                    Some(value) => {
                        let confidence = value
                            .as_f64()
                            .context("engine stall confidence must be a number")?;
                        if !confidence.is_finite() || !(0.0..=1.0).contains(&confidence) {
                            bail!("engine stall confidence must be between 0 and 1");
                        }
                        Some(confidence)
                    }
                };
                return Ok(MoveResponse::Stall { reason, confidence });
            }
        }
        let move_value = object
            .get("move")
            .context("engine move response is missing move")?;
        let movement = if move_value.is_null() {
            None
        } else {
            Some(
                serde_json::from_value::<Move>(move_value.clone())
                    .context("engine move response has an invalid move")?,
            )
        };
        let burst = match object.get("burst") {
            None | Some(Value::Null) => 1,
            Some(value) => value
                .as_u64()
                .and_then(|value| u8::try_from(value).ok())
                .filter(|burst| (1..=3).contains(burst))
                .context("engine burst must be an integer between 1 and 3")?,
        };
        if let Some(movement) = &movement {
            if movement.hold && !params.can_hold {
                bail!("engine returned hold=true while can_hold=false");
            }
        }
        Ok(MoveResponse::Move { movement, burst })
    }

    fn call<T: DeserializeOwned>(&mut self, command: &str, data: &impl Serialize) -> Result<T> {
        self.call_raw(command, data)
            .map_err(|error| {
                let tail = self.stderr_tail();
                if tail.is_empty() {
                    error
                } else {
                    error.context(format!("engine stderr: {tail}"))
                }
            })
            .with_context(|| format!("engine {} command {command}", self.binary.display()))
    }

    fn stderr_tail(&self) -> String {
        let tail = self
            .stderr_tail
            .lock()
            .expect("engine stderr tail poisoned");
        tail.iter().cloned().collect::<Vec<_>>().join(" | ")
    }

    fn call_raw<T: DeserializeOwned>(&mut self, command: &str, data: &impl Serialize) -> Result<T> {
        let frame = serde_json::json!({"command": command, "data": data});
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
                Some(status) => bail!("engine service closed stdout before answering {command}; engine exited with {status}"),
                None => bail!("engine service closed stdout before answering {command}"),
            }
        }
        let frame: Value = serde_json::from_str(response.trim_end()).with_context(|| {
            format!(
                "engine sent invalid JSON while answering {command}: {}",
                response.trim_end()
            )
        })?;
        let object = frame
            .as_object()
            .context("engine response must be a JSON object")?;
        let data = object.get("data");
        let error = object.get("error");
        match (data, error) {
            (Some(_), Some(_)) => bail!("engine response contains both data and error"),
            (None, None) => bail!("engine response has neither data nor error"),
            (None, Some(error)) => {
                let error: ResponseError =
                    serde_json::from_value(error.clone()).context("invalid engine error frame")?;
                bail!("engine error [{}]: {}", error.code, error.message);
            }
            (Some(data), None) => serde_json::from_value(data.clone())
                .with_context(|| format!("invalid data for engine command {command}")),
        }
    }
}

impl Drop for EngineClient {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(thread) = self.stderr_thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn script_engine(body: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fake_engine");
        fs::write(&path, format!("#!/bin/sh\nread line\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        (dir, path)
    }

    #[test]
    fn handshake_errors_report_binary_path_and_engine_error_code() {
        let (_dir, path) = script_engine(
            "printf '%s\\n' '{\"error\":{\"code\":\"unsupported_version\",\"message\":\"expected version 3, received 1\"}}'",
        );
        let error = EngineClient::spawn(&path).err().expect("spawn must fail");
        let rendered = format!("{error:#}");
        assert!(rendered.contains(&path.display().to_string()), "{rendered}");
        assert!(rendered.contains("unsupported_version"), "{rendered}");
        assert!(rendered.contains("command handshake"), "{rendered}");
    }

    #[test]
    fn handshake_rejects_mismatched_board_width() {
        let (_dir, path) = script_engine(
            "printf '%s\\n' '{\"data\":{\"protocol\":\"haipa-engine\",\"version\":3,\"engine\":{\"name\":\"haipa-engine\",\"version\":\"0.1.0\"},\"platforms\":[{\"name\":\"toj\",\"theta_dim\":1,\"default_theta\":[0.0],\"board_width\":9,\"topout_height\":20},{\"name\":\"botris\",\"theta_dim\":1,\"default_theta\":[0.0],\"board_width\":10,\"topout_height\":null},{\"name\":\"io\",\"theta_dim\":1,\"default_theta\":[0.0],\"board_width\":10,\"topout_height\":null}]}}'",
        );
        let error = EngineClient::spawn(&path).err().expect("spawn must fail");
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("reports board width 9, expected 10"),
            "{rendered}"
        );
    }

    #[test]
    fn response_with_both_data_and_error_is_rejected() {
        let (_dir, path) = script_engine(
            "printf '%s\\n' '{\"data\":{},\"error\":{\"code\":\"invalid_request\",\"message\":\"both\"}}'",
        );
        let error = EngineClient::spawn(&path).err().expect("spawn must fail");
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("contains both data and error"),
            "{rendered}"
        );
    }

    #[test]
    fn engine_stderr_is_forwarded_to_the_log_sink() {
        let (_dir, path) = script_engine(
            "echo 'engine diagnostic' >&2\nprintf '%s\\n' '{\"error\":{\"code\":\"internal_error\",\"message\":\"boom\"}}'",
        );
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink_lines = Arc::clone(&lines);
        let sink: LogSink = Arc::new(move |line| {
            sink_lines
                .lock()
                .expect("stderr sink poisoned")
                .push(line.to_string());
        });
        let error = EngineClient::spawn_with_log(&path, Some(sink))
            .err()
            .expect("spawn must fail");
        assert!(format!("{error:#}").contains("internal_error"));
        let lines = lines.lock().expect("stderr sink poisoned");
        assert!(
            lines.iter().any(|line| line.contains("engine diagnostic")),
            "{lines:?}"
        );
    }
}
