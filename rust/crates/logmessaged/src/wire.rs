use openpilot_cereal::log_capnp::event;

#[derive(Clone, Copy)]
pub enum Topic {
    Log,
    Error,
}
impl Topic {
    pub fn name(self) -> &'static str {
        match self {
            Self::Log => "logMessage",
            Self::Error => "errorLogMessage",
        }
    }
}

pub fn packet(record: &str, topic: Topic, monotonic_ns: u64) -> Vec<u8> {
    let mut message = capnp::message::Builder::new_default();
    let mut event = message.init_root::<event::Builder>();
    event.set_valid(true);
    event.set_log_mono_time(monotonic_ns);
    match topic {
        Topic::Log => event.set_log_message(record),
        Topic::Error => event.set_error_log_message(record),
    }
    capnp::serialize::write_message_to_words(&message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topic_names_match_cereal_services() {
        assert_eq!(Topic::Log.name(), "logMessage");
        assert_eq!(Topic::Error.name(), "errorLogMessage");
    }

    #[test]
    fn packet_roundtrips_log_and_error_events() {
        for (topic, record, mono) in [
            (Topic::Log, "hello", 123_u64),
            (Topic::Error, "boom", 456_u64),
        ] {
            let bytes = packet(record, topic, mono);
            let message =
                capnp::serialize::read_message(bytes.as_slice(), capnp::message::ReaderOptions::new())
                    .unwrap();
            let root = message.get_root::<event::Reader>().unwrap();
            assert!(root.get_valid());
            assert_eq!(root.get_log_mono_time(), mono);
            match (topic, root.which().unwrap()) {
                (Topic::Log, event::Which::LogMessage(Ok(text))) => {
                    assert_eq!(text.to_str().unwrap(), record);
                }
                (Topic::Error, event::Which::ErrorLogMessage(Ok(text))) => {
                    assert_eq!(text.to_str().unwrap(), record);
                }
                _ => panic!("unexpected event variant"),
            }
        }
    }
}
