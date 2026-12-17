//! One JSON object per line.

use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use envctl_egress::{Ended, Outcome, Transfer};
use serde_json::{Map, Value, json};

/// Unix milliseconds now.
pub fn now_ms() -> u64 {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);
    u64::try_from(since_epoch.as_millis()).unwrap_or(u64::MAX)
}

fn line(value: Value) -> String {
    value.to_string()
}

pub fn start_line(time_ms: u64, listen: SocketAddr, rules: usize) -> String {
    line(json!({
        "event": "start",
        "time_ms": time_ms,
        "listen": listen.to_string(),
        "rules": rules,
    }))
}

pub fn reload_line(time_ms: u64, rules: usize) -> String {
    line(json!({"event": "reload", "time_ms": time_ms, "rules": rules}))
}

pub fn reload_failed_line(time_ms: u64, error: &str) -> String {
    line(json!({"event": "reload_failed", "time_ms": time_ms, "error": error}))
}

pub fn accept_error_line(time_ms: u64, error: &str) -> String {
    line(json!({"event": "accept_error", "time_ms": time_ms, "error": error}))
}

fn transfer_fields(map: &mut Map<String, Value>, t: &Transfer) {
    map.insert(
        "target".into(),
        json!(format!("{}:{}", t.target.host, t.target.port)),
    );
    map.insert("address".into(), json!(t.address.to_string()));
    map.insert("to_upstream".into(), json!(t.to_upstream));
    map.insert("to_client".into(), json!(t.to_client));
    let ended = match t.ended {
        Ended::Closed => "closed",
        Ended::Idle => "idle",
    };
    map.insert("ended".into(), json!(ended));
}

/// The line for a connection that has ended. Fields that do not apply to the
/// outcome are left out.
pub fn connection_line(
    time_ms: u64,
    client: SocketAddr,
    outcome: &Outcome,
    duration: Duration,
) -> String {
    let mut map = Map::new();
    map.insert("event".into(), json!("connection"));
    map.insert("time_ms".into(), json!(time_ms));
    map.insert("client".into(), json!(client.to_string()));
    match outcome {
        Outcome::Refused {
            method,
            target,
            status,
            reason,
        } => {
            map.insert("outcome".into(), json!("refused"));
            map.insert("method".into(), json!(method));
            map.insert("target".into(), json!(target));
            map.insert("status".into(), json!(status));
            map.insert("reason".into(), json!(reason));
        }
        Outcome::Tunnelled(t) => {
            map.insert("outcome".into(), json!("tunnelled"));
            transfer_fields(&mut map, t);
        }
        Outcome::Forwarded(t) => {
            map.insert("outcome".into(), json!("forwarded"));
            transfer_fields(&mut map, t);
        }
        Outcome::ClientError { reason } => {
            map.insert("outcome".into(), json!("client_error"));
            map.insert("reason".into(), json!(reason));
        }
    }
    map.insert(
        "duration_ms".into(),
        json!(u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)),
    );
    line(Value::Object(map))
}
