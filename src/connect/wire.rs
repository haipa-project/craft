use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::game::{score_result, MatchJob, MatchResult};
use crate::platform::Platform;
use crate::protocol::ResponseError;

pub const METHOD_PROBE: &str = "probe";
pub const METHOD_HELLO: &str = "hello";
pub const METHOD_WORK: &str = "work";
pub const METHOD_SUBMIT: &str = "submit";

pub const ERROR_INVALID_JSON: &str = "invalid_json";
pub const ERROR_INVALID_REQUEST: &str = "invalid_request";
pub const ERROR_HANDSHAKE_REQUIRED: &str = "handshake_required";
pub const ERROR_UNSUPPORTED_VERSION: &str = "unsupported_version";
pub const ERROR_PLATFORM_MISMATCH: &str = "platform_mismatch";
pub const ERROR_FINGERPRINT_MISMATCH: &str = "fingerprint_mismatch";
pub const ERROR_INVALID_STATE: &str = "invalid_state";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeReply {
    pub version: u32,
    pub platform: Platform,
    pub fingerprint: String,
    pub stopped: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloParams {
    pub version: u32,
    pub workers: usize,
    pub platform: Platform,
    pub fingerprint: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmptyParams {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkParams {
    pub count: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WireJob {
    pub id: u64,
    #[serde(flatten)]
    pub job: MatchJob,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkReply {
    pub stop: bool,
    pub wait: bool,
    pub jobs: Vec<WireJob>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireOutcome {
    pub id: u64,
    #[serde(default)]
    pub local: bool,
    #[serde(default)]
    pub result: Option<MatchResult>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitParams {
    pub outcome: WireOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ack {
    pub stop: bool,
}

#[derive(Clone, Debug)]
pub struct Outcome {
    pub id: u64,
    pub local: bool,
    pub result: Option<MatchResult>,
    pub error: Option<String>,
}

impl Outcome {
    pub fn from_wire(wire: WireOutcome) -> Result<Self, String> {
        match (wire.result, wire.error) {
            (Some(result), None) => Ok(Self {
                id: wire.id,
                local: wire.local,
                result: Some(result),
                error: None,
            }),
            (None, Some(error)) => Ok(Self {
                id: wire.id,
                local: wire.local,
                result: None,
                error: Some(error),
            }),
            (Some(_), Some(_)) => {
                Err("outcome must have exactly one of result or error".to_string())
            }
            (None, None) => Err("outcome must have exactly one of result or error".to_string()),
        }
    }

    pub fn to_wire(&self) -> WireOutcome {
        WireOutcome {
            id: self.id,
            local: self.local,
            result: self.result.clone(),
            error: self.error.clone(),
        }
    }

    pub fn summary(&self) -> String {
        outcome_summary(self.result.as_ref(), self.error.as_deref())
    }
}

pub fn outcome_summary(result: Option<&MatchResult>, error: Option<&str>) -> String {
    if let Some(error) = error {
        return format!("error: {error}");
    }
    match result {
        Some(result) => format!(
            "score {:.2}, attack {}/{}, pieces {}/{}",
            score_result(result),
            result.first.attack,
            result.second.attack,
            result.first.moves,
            result.second.moves
        ),
        None => "error: missing outcome".to_string(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RpcError {
    Io(String),
    Remote { code: String, message: String },
    Protocol(String),
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RpcError::Io(message) => write!(f, "{message}"),
            RpcError::Remote { code, message } => write!(f, "host error [{code}]: {message}"),
            RpcError::Protocol(message) => write!(f, "invalid host response: {message}"),
        }
    }
}

impl std::error::Error for RpcError {}

pub struct RpcClient {
    writer: TcpStream,
    reader: BufReader<TcpStream>,
    next_id: u64,
}

impl RpcClient {
    pub fn new(stream: TcpStream) -> Result<Self, RpcError> {
        let reader_stream = stream
            .try_clone()
            .map_err(|error| RpcError::Io(format!("cannot clone host connection: {error}")))?;
        Ok(Self {
            writer: stream,
            reader: BufReader::new(reader_stream),
            next_id: 1,
        })
    }

    pub fn into_stream(self) -> TcpStream {
        self.writer
    }

    pub fn call<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: &impl Serialize,
    ) -> Result<T, RpcError> {
        let id = self.next_id;
        self.next_id += 1;
        let frame = serde_json::json!({"id": id, "method": method, "params": params});
        let line = serde_json::to_string(&frame)
            .map_err(|error| RpcError::Protocol(format!("cannot encode host request: {error}")))?;
        self.writer
            .write_all(line.as_bytes())
            .map_err(|error| RpcError::Io(format!("cannot write host request: {error}")))?;
        self.writer
            .write_all(b"\n")
            .map_err(|error| RpcError::Io(format!("cannot write host request: {error}")))?;
        self.writer
            .flush()
            .map_err(|error| RpcError::Io(format!("cannot flush host request: {error}")))?;
        let mut response = String::new();
        let read = self
            .reader
            .read_line(&mut response)
            .map_err(|error| RpcError::Io(format!("cannot read host response: {error}")))?;
        if read == 0 {
            return Err(RpcError::Io("host closed the connection".to_string()));
        }
        let frame: Value = serde_json::from_str(response.trim_end())
            .map_err(|error| RpcError::Protocol(format!("host sent invalid JSON: {error}")))?;
        let response_id = frame.get("id").and_then(Value::as_u64);
        if response_id != Some(id) {
            return Err(RpcError::Protocol(format!(
                "host response id {response_id:?} does not match request id {id}"
            )));
        }
        if let Some(error) = frame.get("error") {
            let error: ResponseError = serde_json::from_value(error.clone()).map_err(|error| {
                RpcError::Protocol(format!("invalid host error frame: {error}"))
            })?;
            return Err(RpcError::Remote {
                code: error.code,
                message: error.message,
            });
        }
        let result = frame
            .get("result")
            .cloned()
            .ok_or_else(|| RpcError::Protocol("host response has no result".to_string()))?;
        serde_json::from_value(result).map_err(|error| {
            RpcError::Protocol(format!("invalid result for host method {method}: {error}"))
        })
    }
}

pub struct RequestFrame {
    pub id: Value,
    pub method: String,
    pub params: Value,
}

#[derive(Debug)]
pub enum EnvelopeError {
    InvalidJson(String),
    InvalidRequest { id: Value, message: String },
}

pub fn parse_request(line: &str) -> Result<RequestFrame, EnvelopeError> {
    let value: Value = serde_json::from_str(line)
        .map_err(|error| EnvelopeError::InvalidJson(error.to_string()))?;
    let object = value
        .as_object()
        .ok_or_else(|| EnvelopeError::InvalidRequest {
            id: Value::Null,
            message: "request must be a JSON object".to_string(),
        })?;
    let id = object.get("id").cloned().unwrap_or(Value::Null);
    let method = object
        .get("method")
        .and_then(Value::as_str)
        .ok_or_else(|| EnvelopeError::InvalidRequest {
            id: id.clone(),
            message: "request has no method".to_string(),
        })?;
    let params = object
        .get("params")
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    Ok(RequestFrame {
        id,
        method: method.to_string(),
        params,
    })
}

pub fn success_frame(id: Value, result: &impl Serialize) -> Value {
    serde_json::json!({"id": id, "result": result})
}

pub fn error_frame(id: Value, code: &str, message: &str) -> Value {
    serde_json::json!({"id": id, "error": {"code": code, "message": message}})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::{MatchOptions, PlayerResult};

    fn sample_result() -> MatchResult {
        MatchResult {
            first: PlayerResult {
                attack: 10,
                raw_attack: 12,
                clear: 2,
                moves: 5,
                dead: false,
            },
            second: PlayerResult {
                attack: 0,
                raw_attack: 0,
                clear: 0,
                moves: 3,
                dead: true,
            },
        }
    }

    #[test]
    fn probe_reply_json_shape() {
        let reply = ProbeReply {
            version: 1,
            platform: Platform::Toj,
            fingerprint: "0123456789abcdef".to_string(),
            stopped: false,
        };
        let value = serde_json::to_value(&reply).unwrap();
        assert_eq!(value["version"], 1);
        assert_eq!(value["platform"], "toj");
        assert_eq!(value["fingerprint"], "0123456789abcdef");
        assert_eq!(value["stopped"], false);
        assert_eq!(serde_json::from_value::<ProbeReply>(value).unwrap(), reply);
    }

    #[test]
    fn hello_and_work_params_round_trip() {
        let hello = HelloParams {
            version: 1,
            workers: 4,
            platform: Platform::Botris,
            fingerprint: "fedcba9876543210".to_string(),
        };
        let value = serde_json::to_value(&hello).unwrap();
        assert_eq!(value["workers"], 4);
        assert_eq!(value["platform"], "botris");
        assert_eq!(serde_json::from_value::<HelloParams>(value).unwrap(), hello);
        let work = WorkParams { count: 16 };
        assert_eq!(serde_json::to_value(&work).unwrap()["count"], 16);
    }

    #[test]
    fn wire_job_flattens_id_and_job_fields() {
        let job = MatchJob {
            platform: Platform::Io,
            theta_first: vec![1.0, 2.0],
            theta_second: vec![3.0, 4.0],
            seed_first: 11,
            seed_second: 12,
            options: MatchOptions {
                moves: 20,
                budget: 30,
                maxdepth: 4,
                sigma_first: Some(4.5),
                tt_bits_second: Some(15),
                ..MatchOptions::default()
            },
            label: "probe".to_string(),
            ..MatchJob::default()
        };
        let wire = WireJob {
            id: 7,
            job: job.clone(),
        };
        let value = serde_json::to_value(&wire).unwrap();
        assert_eq!(value["id"], 7);
        assert_eq!(value["platform"], "io");
        assert_eq!(value["theta_first"], serde_json::json!([1.0, 2.0]));
        assert_eq!(value["seed_first"], 11);
        assert_eq!(value["options"]["moves"], 20);
        assert_eq!(value["options"]["budget"], 30);
        assert_eq!(value["options"]["maxdepth"], 4);
        assert_eq!(value["options"]["sigma_first"], 4.5);
        assert_eq!(value["options"]["tt_bits_second"], 15);
        assert_eq!(value["label"], "probe");
        assert!(value["options"].get("sigma_second").is_none());
        let decoded: WireJob = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, wire);
        let unlabeled = WireJob {
            id: 8,
            job: MatchJob {
                label: String::new(),
                ..job
            },
        };
        assert!(serde_json::to_value(&unlabeled)
            .unwrap()
            .get("label")
            .is_none());
    }

    #[test]
    fn work_reply_and_ack_round_trip() {
        let reply = WorkReply {
            stop: false,
            wait: true,
            jobs: Vec::new(),
        };
        let value = serde_json::to_value(&reply).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"stop": false, "wait": true, "jobs": []})
        );
        assert_eq!(serde_json::from_value::<WorkReply>(value).unwrap(), reply);
        let ack = Ack { stop: true };
        assert_eq!(serde_json::to_value(&ack).unwrap()["stop"], true);
    }

    #[test]
    fn wire_outcome_validates_exactly_one_payload() {
        let result = sample_result();
        let ok = WireOutcome {
            id: 3,
            local: false,
            result: Some(result.clone()),
            error: None,
        };
        let value = serde_json::to_value(&ok).unwrap();
        assert_eq!(value["result"]["first"]["attack"], 10);
        assert_eq!(value["result"]["first"]["raw_attack"], 12);
        assert_eq!(value["result"]["first"]["clear"], 2);
        assert_eq!(value["result"]["first"]["moves"], 5);
        assert_eq!(value["result"]["first"]["dead"], false);
        assert!(value["error"].is_null());
        let parsed = Outcome::from_wire(serde_json::from_value(value).unwrap()).unwrap();
        assert!(!parsed.local);
        assert_eq!(parsed.result, Some(result));
        let err = WireOutcome {
            id: 4,
            local: false,
            result: None,
            error: Some("boom".to_string()),
        };
        let parsed = Outcome::from_wire(err).unwrap();
        assert_eq!(parsed.error.as_deref(), Some("boom"));
        let both = WireOutcome {
            id: 1,
            local: false,
            result: Some(sample_result()),
            error: Some("boom".to_string()),
        };
        assert!(Outcome::from_wire(both).is_err());
        let neither = WireOutcome {
            id: 1,
            local: false,
            result: None,
            error: None,
        };
        assert!(Outcome::from_wire(neither).is_err());
        let summary = Outcome {
            id: 9,
            local: false,
            result: Some(sample_result()),
            error: None,
        }
        .summary();
        assert!(summary.starts_with("score 1.00, attack 10/0, pieces 5/3"));
        let error_summary = Outcome {
            id: 9,
            local: false,
            result: None,
            error: Some("bad".to_string()),
        }
        .summary();
        assert_eq!(error_summary, "error: bad");
    }

    #[test]
    fn request_parsing_handles_envelopes_and_errors() {
        let frame = parse_request(r#"{"id":4,"method":"probe","params":{},"extra":1}"#).unwrap();
        assert_eq!(frame.id, serde_json::json!(4));
        assert_eq!(frame.method, "probe");
        assert_eq!(frame.params, serde_json::json!({}));
        match parse_request("not json") {
            Err(EnvelopeError::InvalidJson(message)) => assert!(!message.is_empty()),
            _ => panic!("invalid JSON accepted"),
        }
        match parse_request(r#"{"id":5}"#) {
            Err(EnvelopeError::InvalidRequest { id, message }) => {
                assert_eq!(id, serde_json::json!(5));
                assert!(message.contains("method"));
            }
            _ => panic!("missing method accepted"),
        }
        let success = success_frame(serde_json::json!(7), &Ack { stop: false });
        assert_eq!(
            success,
            serde_json::json!({"id": 7, "result": {"stop": false}})
        );
        let error = error_frame(Value::Null, ERROR_INVALID_JSON, "bad");
        assert_eq!(error["id"], Value::Null);
        assert_eq!(error["error"]["code"], "invalid_json");
        assert_eq!(error["error"]["message"], "bad");
    }

    #[test]
    fn rpc_client_round_trips_and_reports_errors() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(line.trim_end()).unwrap();
            let id = request["id"].clone();
            assert_eq!(request["method"], "probe");
            let response = serde_json::json!({"id": id, "result": {"version": 1, "platform": "toj", "fingerprint": "abc", "stopped": false}});
            writer
                .write_all(serde_json::to_string(&response).unwrap().as_bytes())
                .unwrap();
            writer.write_all(b"\n").unwrap();
            writer.flush().unwrap();
            line.clear();
            reader.read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(line.trim_end()).unwrap();
            let response = serde_json::json!({"id": request["id"], "error": {"code": "fingerprint_mismatch", "message": "nope"}});
            writer
                .write_all(serde_json::to_string(&response).unwrap().as_bytes())
                .unwrap();
            writer.write_all(b"\n").unwrap();
            writer.flush().unwrap();
        });
        let stream = TcpStream::connect(addr).unwrap();
        let mut client = RpcClient::new(stream).unwrap();
        let reply: ProbeReply = client.call(METHOD_PROBE, &EmptyParams {}).unwrap();
        assert_eq!(reply.version, 1);
        assert_eq!(reply.platform, Platform::Toj);
        let error = client
            .call::<Ack>(METHOD_HELLO, &EmptyParams {})
            .unwrap_err();
        match error {
            RpcError::Remote { code, message } => {
                assert_eq!(code, "fingerprint_mismatch");
                assert_eq!(message, "nope");
            }
            other => panic!("unexpected rpc error: {other:?}"),
        }
        server.join().unwrap();
    }
}
