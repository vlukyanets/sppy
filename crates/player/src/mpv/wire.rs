//! mpv JSON IPC line format (pure).

use serde_json::{Value, json};

/// One line received from mpv.
#[derive(Debug, Clone, PartialEq)]
pub enum MpvIncoming {
    Reply {
        request_id: u64,
        error: String,
        data: Value,
    },
    Event {
        event: String,
        name: Option<String>,
        data: Option<Value>,
        reason: Option<String>,
        /// The playlist entry of `start-file` and `end-file`; each file loaded gets a new,
        /// higher number.
        entry: Option<u64>,
    },
    /// A line of mpv's log (after `request_log_messages`), e.g. from the ytdl_hook script.
    Log {
        prefix: String,
        text: String,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum WireError {
    #[error("invalid JSON from mpv: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unrecognized mpv message: {0}")]
    Unknown(String),
}

pub fn parse_line(line: &str) -> Result<MpvIncoming, WireError> {
    let v: Value = serde_json::from_str(line)?;
    let str_field = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    if let Some(event) = str_field("event") {
        if event == "log-message" {
            return Ok(MpvIncoming::Log {
                prefix: str_field("prefix").unwrap_or_default(),
                text: str_field("text").unwrap_or_default(),
            });
        }
        return Ok(MpvIncoming::Event {
            event,
            name: str_field("name"),
            data: v.get("data").cloned(),
            reason: str_field("reason"),
            entry: v.get("playlist_entry_id").and_then(Value::as_u64),
        });
    }
    if let (Some(request_id), Some(error)) =
        (v.get("request_id").and_then(Value::as_u64), str_field("error"))
    {
        return Ok(MpvIncoming::Reply {
            request_id,
            error,
            data: v.get("data").cloned().unwrap_or(Value::Null),
        });
    }
    Err(WireError::Unknown(line.to_owned()))
}

/// Serialize one command, newline-terminated. mpv takes the next command only once it is done
/// with this one, unless this one runs in the `background`.
pub fn command_line(request_id: u64, args: &[Value], background: bool) -> String {
    let mut command = json!({ "command": args, "request_id": request_id });
    if background {
        command["async"] = json!(true);
    }
    let mut s = command.to_string();
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn each_kind_of_line_is_parsed() {
        let reply = |request_id, error: &str, data| MpvIncoming::Reply {
            request_id,
            error: error.into(),
            data,
        };
        let event =
            |event: &str, name: Option<&str>, data, reason: Option<&str>| MpvIncoming::Event {
                event: event.into(),
                name: name.map(Into::into),
                data,
                reason: reason.map(Into::into),
                entry: (event == "end-file").then_some(1),
            };
        for (line, parsed) in [
            (r#"{"request_id":3,"error":"success","data":1.5}"#, reply(3, "success", json!(1.5))),
            (
                r#"{"request_id":4,"error":"property unavailable"}"#,
                reply(4, "property unavailable", json!(null)),
            ),
            (
                r#"{"event":"property-change","id":1,"name":"pause","data":true}"#,
                event("property-change", Some("pause"), Some(json!(true)), None),
            ),
            (
                r#"{"event":"end-file","reason":"eof","playlist_entry_id":1}"#,
                event("end-file", None, None, Some("eof")),
            ),
            (
                r#"{"event":"log-message","prefix":"ytdl_hook","level":"error","text":"youtube-dl failed: x\n"}"#,
                MpvIncoming::Log {
                    prefix: "ytdl_hook".into(),
                    text: "youtube-dl failed: x\n".into(),
                },
            ),
        ] {
            assert_eq!(parse_line(line).unwrap(), parsed, "{line}");
        }
    }

    #[test]
    fn parse_garbage_fails() {
        assert!(parse_line("nope").is_err());
        assert!(parse_line(r#"{"foo":1}"#).is_err());
    }

    #[test]
    fn command_line_format() {
        assert_eq!(
            command_line(7, &[json!("seek"), json!(12.5), json!("absolute+exact")], false),
            "{\"command\":[\"seek\",12.5,\"absolute+exact\"],\"request_id\":7}\n"
        );
        assert_eq!(
            command_line(8, &[json!("stop")], true),
            "{\"async\":true,\"command\":[\"stop\"],\"request_id\":8}\n"
        );
    }
}
