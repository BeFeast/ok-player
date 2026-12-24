//! How the player behaves. Every field can change while it runs. Without a
//! change it does what the design asks of a real one.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    /// 1 is a player from before TLS: it has no `secure`, pairs with six digits and
    /// takes a TLS connection for a request that never ends.
    pub version: u8,
    /// What a connection that starts TLS meets.
    pub tls: Manner,
    /// What any other connection meets.
    pub plain: Manner,
    /// Shows a second certificate under the same `id`.
    pub another_certificate: bool,
    /// Shows it once this path has been answered, for example `/v2/pair`.
    pub change_certificate_after: Option<String>,
    /// Offers to resume a session, which would hide the certificate.
    pub tickets: bool,
    /// The hint in the plain `info`: null for the truth, false to leave it out, or
    /// a value to send as it is.
    pub secure: Value,
    /// Another player altogether.
    pub id: Option<String>,
    pub name: Option<String>,
    /// A lie in the `info` over TLS. The certificate stays.
    pub fingerprint: Option<String>,
    /// Always this code: letters for version 2, digits for version 1.
    pub code: Option<String>,
    /// False for a player that expects another code than the one on the screen.
    pub knows_code: bool,
    /// How many logins one pairing really allows.
    pub attempts: u32,
    /// What the player says about it, if that is a lie.
    pub attempts_left: Option<u32>,
    pub pairing_seconds: u64,
    /// `name`, `player_id` and `pairing_id` to send in the reply to `/v2/pair`,
    /// while the player goes on with the true ones.
    pub pair_reply: BTreeMap<String, String>,
    /// Does what this path asks, then closes the connection without a reply.
    pub lose_reply_to: Option<String>,
    /// Refuses a path with `{"status":…,"code":…,"message":…}` and more fields.
    pub refuse: BTreeMap<String, Map<String, Value>>,
    /// `host:port` of a player that gets every request instead of this one, in a
    /// TLS connection of its own.
    pub relay: Option<String>,
    /// Seconds until a chosen video plays.
    pub opening: f64,
    /// `none`, `signed_out` or `signed_in`.
    pub youtube: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Manner {
    Ok,
    /// 503 in plain text, also to a phone that starts TLS.
    Busy,
    /// Accepts and says nothing.
    Silent,
    /// Answers with bytes that are neither TLS nor HTTP.
    Garbage,
    /// Closes when the phone has said something.
    Closed,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: 2,
            tls: Manner::Ok,
            plain: Manner::Ok,
            another_certificate: false,
            change_certificate_after: None,
            tickets: false,
            secure: Value::Null,
            id: None,
            name: None,
            fingerprint: None,
            code: None,
            knows_code: true,
            attempts: 5,
            attempts_left: None,
            pairing_seconds: 60,
            pair_reply: BTreeMap::new(),
            lose_reply_to: None,
            refuse: BTreeMap::new(),
            relay: None,
            opening: 0.6,
            youtube: "signed_in".into(),
        }
    }
}

impl Settings {
    /// Only the fields in `changes` change. Refuses a name or a value it does not
    /// know, so that a misspelt test cannot pass against an honest player.
    pub fn change(&mut self, changes: &Map<String, Value>) -> Result<(), String> {
        let Ok(Value::Object(mut all)) = serde_json::to_value(&*self) else {
            unreachable!("settings are an object")
        };
        all.extend(changes.clone());
        let new: Self = serde_json::from_value(all.into()).map_err(|error| error.to_string())?;
        let reply = ["name", "player_id", "pairing_id"];
        if !(1..=2).contains(&new.version)
            || !["none", "signed_out", "signed_in"].contains(&new.youtube.as_str())
            || !(0.0..=3600.0).contains(&new.opening)
            || new
                .pair_reply
                .keys()
                .any(|key| !reply.contains(&key.as_str()))
        {
            return Err("a value the player does not know".into());
        }
        *self = new;
        Ok(())
    }
}
