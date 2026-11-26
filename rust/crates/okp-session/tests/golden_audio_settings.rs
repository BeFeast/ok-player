use okp_session::protocol::{
    AudioSettingsAction, Command, CommandEnvelope, Event, EventBatch, Query, QueryEnvelope,
    QueryReply, QueryResult,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

fn round_trip<T: Serialize + DeserializeOwned>(raw: &str) -> T {
    let value: Value = serde_json::from_str(raw).unwrap();
    let decoded = serde_json::from_value(&value).unwrap();
    assert_eq!(serde_json::to_value(&decoded).unwrap(), value);
    decoded
}

#[test]
fn audio_settings_documents_keep_the_shared_wire_shape() {
    let command: CommandEnvelope = round_trip(include_str!(
        "../fixtures/audio_settings/command-delay.json"
    ));
    assert_eq!(
        command.command,
        Command::AudioSettings {
            action: AudioSettingsAction::SetDelay { seconds: -0.125 }
        }
    );
    let query: QueryEnvelope = round_trip(include_str!("../fixtures/audio_settings/query.json"));
    assert_eq!(query.query, Query::AudioSettings {});
    let reply: QueryReply = round_trip(include_str!("../fixtures/audio_settings/reply.json"));
    let QueryResult::AudioSettings { audio } = reply.result else {
        panic!("expected audio settings reply");
    };
    assert_eq!(audio.selected_device.as_deref(), Some("auto"));
    assert_eq!(audio.tracks[0].id, Some(2));
    let event: EventBatch = round_trip(include_str!("../fixtures/audio_settings/event.json"));
    assert_eq!(event.events, vec![Event::AudioSettingsChanged {}]);
}
