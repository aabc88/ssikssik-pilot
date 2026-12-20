#![forbid(unsafe_code)]
pub mod child;
pub mod decode;
mod integer;
mod value;

use openpilot_cereal::log_capnp::event;
use value::Value;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Json(#[from] decode::Error),
    #[error("journalctl JSON root must be an object")]
    Root,
    #[error("invalid journalctl field {0}")]
    Field(&'static str),
    #[error(transparent)]
    Format(#[from] std::fmt::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Debug)]
pub struct Entry {
    pub timestamp: u64,
    pub pid: i32,
    pub priority: u8,
    pub tag: Option<String>,
    pub message: String,
}

pub fn parse_line(line: &str) -> Result<Option<Entry>, Error> {
    let line = line.trim_matches(integer::whitespace);
    if line.is_empty() {
        return Ok(None);
    }
    let value = decode::decode(line)?;
    let Value::Object(fields) = &value else {
        return Err(Error::Root);
    };
    let field = |name: &'static str| -> Result<i128, Error> {
        fields.get(name.as_bytes()).map_or(Ok(0), |value| {
            integer::convert(value).ok_or(Error::Field(name))
        })
    };
    let timestamp = u64::try_from(field("__REALTIME_TIMESTAMP")?)
        .map_err(|_| Error::Field("__REALTIME_TIMESTAMP"))?;
    let message = value.to_json()?;
    let pid = i32::try_from(field("_PID")?).map_err(|_| Error::Field("_PID"))?;
    let priority = u8::try_from(field("PRIORITY")?).map_err(|_| Error::Field("PRIORITY"))?;
    let tag = match fields.get(b"SYSLOG_IDENTIFIER".as_slice()) {
        Some(Value::Text(bytes)) => {
            Some(String::from_utf8(bytes.clone()).map_err(|_| Error::Field("SYSLOG_IDENTIFIER"))?)
        }
        None => None,
        Some(
            Value::Null
            | Value::Bool(_)
            | Value::Integer(_)
            | Value::Float(_)
            | Value::Array(_)
            | Value::Object(_),
        ) => return Err(Error::Field("SYSLOG_IDENTIFIER")),
    };
    Ok(Some(Entry {
        timestamp,
        pid,
        priority,
        tag,
        message,
    }))
}

pub fn packet(entry: &Entry, monotonic_ns: u64) -> Vec<u8> {
    let mut message = capnp::message::Builder::new_default();
    let mut event = message.init_root::<event::Builder>();
    // messaging.new_message() defaults to false; journald never overrides it.
    event.set_valid(false);
    event.set_log_mono_time(monotonic_ns);
    let mut log = event.init_android_log();
    log.set_ts(entry.timestamp);
    log.set_pid(entry.pid);
    log.set_priority(entry.priority);
    if let Some(tag) = &entry.tag {
        log.set_tag(tag.as_str());
    }
    log.set_message(entry.message.as_str());
    capnp::serialize::write_message_to_words(&message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_line_handles_blank_valid_and_invalid_entries() {
        assert!(parse_line("  \t\u{1c}\n").unwrap().is_none());
        assert!(matches!(parse_line("[1, 2]"), Err(Error::Root)));
        assert!(matches!(
            parse_line(r#"{"SYSLOG_IDENTIFIER": 42}"#),
            Err(Error::Field("SYSLOG_IDENTIFIER"))
        ));
        assert!(matches!(
            parse_line(r#"{"__REALTIME_TIMESTAMP": "-1"}"#),
            Err(Error::Field("__REALTIME_TIMESTAMP"))
        ));

        let entry = parse_line(
            r#"{"__REALTIME_TIMESTAMP":"1700000000123456","_PID":"99","PRIORITY":"6","SYSLOG_IDENTIFIER":"systemd"}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(entry.timestamp, 1_700_000_000_123_456);
        assert_eq!(entry.pid, 99);
        assert_eq!(entry.priority, 6);
        assert_eq!(entry.tag.as_deref(), Some("systemd"));
        assert!(decode::decode(&entry.message).is_ok());

        let bytes = packet(&entry, 987);
        let msg = capnp::serialize::read_message(
            bytes.as_slice(),
            capnp::message::ReaderOptions::new(),
        )
        .unwrap();
        let root = msg.get_root::<event::Reader>().unwrap();
        assert!(!root.get_valid());
        assert_eq!(root.get_log_mono_time(), 987);
        let event::Which::AndroidLog(Ok(log)) = root.which().unwrap() else {
            panic!("expected androidLog");
        };
        assert_eq!(log.get_ts(), entry.timestamp);
        assert_eq!(log.get_pid(), 99);
        assert_eq!(log.get_priority(), 6);
        assert_eq!(log.get_tag().unwrap().to_str().unwrap(), "systemd");
        assert_eq!(log.get_message().unwrap().to_str().unwrap(), entry.message);
    }
}
