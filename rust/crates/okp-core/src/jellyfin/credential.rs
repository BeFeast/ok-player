//! A single-account grant for the shell's secure store. The encoded value is
//! a bearer credential, not ciphertext. It never belongs in the profile JSON.
use super::{Failure, Server, Uuid, Value, field, lan};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::json;

const LIMIT: usize = 16 * 1024;

// Do not derive Debug. Keep this allowlist independent of the server's
// authentication DTO, which can also contain user and playback metadata.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Credential {
    version: u8,
    server: String,
    server_id: Uuid,
    user_id: Uuid,
    device_id: Uuid,
    token: String,
}

fn id(value: &Value) -> Option<Uuid> {
    Uuid::parse_str(value.as_str()?)
        .ok()
        .filter(|v| !v.is_nil())
}

fn secure_origin(url: &str) -> bool {
    // Unit tests route the HTTP fixture through an ephemeral loopback port.
    // All library consumers, including debug builds, require HTTPS. The feature is for a
    // synthetic server in a check and is in no shipped build.
    url.starts_with("https://")
        || (cfg!(any(test, feature = "loopback-fixtures")) && url.starts_with("http://127.0.0.1:"))
}

impl Credential {
    pub(super) fn from_login(server: &Server, login: &Value) -> Option<Self> {
        if !secure_origin(server.origin()) {
            return None;
        }
        let server_id = id(&login["ServerId"])?;
        let user = &login["User"];
        if !user["ServerId"].is_null() && id(&user["ServerId"]) != Some(server_id) {
            return None;
        }
        Some(Self {
            version: 1,
            server: server.origin().to_owned(),
            server_id,
            user_id: id(&user["Id"])?,
            device_id: server.device_id(),
            token: field(login, "AccessToken").ok()?.to_owned(),
        })
    }

    pub(super) fn account(&self) -> super::approval::Account {
        super::approval::Account {
            id: super::approval::account_id(self.server_id, self.user_id),
            server: self.server.clone(),
        }
    }

    pub(super) fn export(&self) -> Result<Value, Failure> {
        let record = serde_json::to_vec(self).map_err(|_| Failure::InvalidReply)?;
        let encoded = STANDARD.encode(record);
        if encoded.len() > LIMIT {
            return Err(Failure::InvalidReply);
        }
        Ok(json!({"credential":encoded,"server":self.server}))
    }

    fn decode(encoded: &str) -> Option<Self> {
        if encoded.len() > LIMIT {
            return None;
        }
        let bytes = STANDARD.decode(encoded).ok()?;
        let record: Self = serde_json::from_slice(&bytes).ok()?;
        (record.version == 1
            && !record.server_id.is_nil()
            && !record.user_id.is_nil()
            && !record.device_id.is_nil()
            && secure_origin(&record.server))
        .then_some(record)
    }

    pub(super) fn restore(
        address: &str,
        encoded: &str,
        route: Option<lan::PreferredRoute>,
        hint: Option<&str>,
    ) -> Result<(Server, Self, Value), Failure> {
        let record = Self::decode(encoded).ok_or(Failure::Expired)?;
        let server = Server::new(address)?;
        if server.origin() != record.server {
            return Err(Failure::SavedServerChanged);
        }

        // Check the server UUID at the exact original HTTPS base, including
        // its port and reverse-proxy path, before installing any bearer token.
        let mut server = server.with_route(route);
        server.lan.restore(hint);
        let public = server.public_info()?;
        if id(&public["Id"]).ok_or(Failure::InvalidReply)? != record.server_id {
            return Err(Failure::SavedServerChanged);
        }
        server.resume_authorization(record.device_id, &record.token)?;
        // Only a 401 (or disabled/mismatched user payload) proves token revocation.
        // A 403 can come from a reverse proxy, WAF, or gateway and keeps the grant retryable.
        let user = server.get("/Users/Me", &[])?;
        if id(&user["Id"]) != Some(record.user_id)
            || (!user["ServerId"].is_null() && id(&user["ServerId"]) != Some(record.server_id))
            || user["Policy"]["IsDisabled"] == true
        {
            return Err(Failure::Expired);
        }
        let login = json!({"User":user,"ServerId":record.server_id});
        Ok((server, record, login))
    }
}
