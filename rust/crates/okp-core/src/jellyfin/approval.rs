//! One device lets another one in: who is signed in here approves the code of Quick Connect that the
//! other shows. Both then have a sign-in of their own, and neither a password nor a token goes between
//! them. Jellyfin takes the code for the account that approves it and for no other.
use super::remote::RemoteFailure;
use super::{Failure, Jellyfin, Scope, Session, credential};
use serde_json::{Value, json};
use uuid::Uuid;

/// The account that is signed in, and where.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Account {
    /// The same for every sign-in of this account.
    pub(crate) id: String,
    pub(crate) server: String,
}

/// A sign-in that waits for somebody to approve its code.
pub(crate) struct Visitor(Jellyfin);

/// Who came in with a code.
pub(crate) struct Arrival {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) server: String,
    /// For the secure store of the shell only.
    pub(crate) credential: String,
}

impl Jellyfin {
    pub(crate) fn account(&self) -> Option<Account> {
        if !matches!(self.session, Session::Ready(_)) {
            return None;
        }
        self.credential
            .as_ref()
            .map(credential::Credential::account)
    }

    /// Sign the device that shows `code` in as the account of this one.
    pub(crate) fn approve(&mut self, code: &str) -> Result<(), RemoteFailure> {
        let Session::Ready(server) = &self.session else {
            return Err(RemoteFailure::SignedOut);
        };
        if matches!(self.scope, Scope::Closed) || server.stopped() {
            return Err(RemoteFailure::SignedOut);
        }
        approve_on(server, code).map_err(RemoteFailure::from)
    }
}

pub(super) fn approve_on(server: &super::Server, code: &str) -> Result<(), Failure> {
    if !(4..=12).contains(&code.len()) || !code.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Failure::InvalidRequest);
    }
    match server.post(&format!("/QuickConnect/Authorize?code={code}"), None) {
        Ok(Value::Bool(true)) => Ok(()),
        // The server knows no such code any more.
        Ok(_) | Err(Failure::InvalidReply) => Err(Failure::CodeExpired),
        Err(error) => Err(error),
    }
}

impl Visitor {
    /// Ask the server of `account` for a code.
    pub(crate) fn ask(account: &Account) -> Result<(Self, String), String> {
        let mut client = Jellyfin::default();
        let reply = answer(
            &mut client,
            &json!({"action":"connect","server":account.server}),
        )?;
        let code = reply["code"].as_str().unwrap_or_default().to_owned();
        Ok((Self(client), code))
    }

    /// Nobody while the code is not approved.
    pub(crate) fn arrive(&mut self) -> Result<Option<Arrival>, String> {
        let reply = answer(&mut self.0, &json!({"action":"poll"}))?;
        let Some(name) = reply["user"].as_str() else {
            return Ok(None);
        };
        let unsaved = || "This sign-in could not be kept.".to_owned();
        // It opens no library here, so no content policy comes first, as the request would want.
        let credential = self.0.credential.as_ref().ok_or_else(unsaved)?;
        let (account, grant) = (credential.account(), credential.export());
        let grant = grant.map_err(|_| unsaved())?;
        Ok(Some(Arrival {
            id: account.id,
            name: name.to_owned(),
            server: account.server,
            credential: grant["credential"].as_str().ok_or_else(unsaved)?.to_owned(),
        }))
    }
}

/// The reply, or the sentence that says what is wrong.
fn answer(client: &mut Jellyfin, request: &Value) -> Result<Value, String> {
    let reply = client.request(request.to_string().as_bytes());
    match reply["error"].as_str() {
        Some(error) => Err(error.to_owned()),
        None => Ok(reply),
    }
}

pub(super) fn account_id(server: Uuid, user: Uuid) -> String {
    format!("{server} {user}").to_uppercase()
}
