//! The phone for tests in other languages: a JSON object in, a JSON object out.
use super::{Answer, Ask, Channel, Failure, Phone, Signature, parse_fingerprint};
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

#[derive(Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Status {},
    At {
        port: u16,
        host: Option<IpAddr>,
    },
    Pair {
        name: Option<String>,
    },
    Login {
        code: String,
    },
    Finish {
        pairing_id: Option<String>,
        ke3: Option<String>,
    },
    /// `login` and `finish`.
    Code {
        code: String,
    },
    Cancel {},
    Settle {},
    Request {
        target: String,
        body: Option<Value>,
        channel: Option<Channel>,
        signature: Option<Signature>,
        fingerprint: Option<String>,
        client_id: Option<String>,
        #[serde(default)]
        wrong_key: bool,
        #[serde(default)]
        ahead: i64,
        #[serde(default)]
        repeat: bool,
    },
    Hold {
        count: usize,
        channel: Channel,
        #[serde(default)]
        handshake: bool,
    },
    Release {},
    UseToken {
        token: String,
        client_id: Option<String>,
    },
    Forget {},
    Cheat {
        trust_any: Option<bool>,
        insist: Option<bool>,
    },
}

pub struct Driver {
    pub phone: Phone,
    /// Of the last pairing, for a KE3 that comes again.
    pairing_id: Option<String>,
}

impl Driver {
    pub fn new(phone: Phone) -> Self {
        Self {
            phone,
            pairing_id: None,
        }
    }

    /// The answer to one line.
    pub fn run(&mut self, line: &str) -> Value {
        let command = match serde_json::from_str(line) {
            Ok(command) => command,
            Err(error) => {
                return json!({"ok":false,"error":"bad_command","detail":error.to_string()});
            }
        };
        self.command(command).unwrap_or_else(|failure| {
            let mut answer = match &failure {
                Failure::Refused(refusal) => told(refusal),
                Failure::Certificate(seen) => json!({"fingerprint":seen.to_string()}),
                Failure::WrongCode { last } => json!({"last":last}),
                Failure::OutOfOrder(what) => json!({"detail":what}),
                Failure::Unreachable(error)
                | Failure::Handshake(error)
                | Failure::NoReply(error)
                | Failure::NotSaved(error) => json!({"detail":error.to_string()}),
                Failure::BadReply | Failure::WrongPlayer => json!({}),
            };
            answer["ok"] = false.into();
            answer["error"] = failure.name().into();
            answer
        })
    }

    fn command(&mut self, command: Command) -> Result<Value, Failure> {
        let phone = &mut self.phone;
        Ok(match command {
            Command::Status {} => json!({
                "ok": true, "client_id": phone.client_id(), "version": phone.version(),
                "pending": phone.is_pending(),
                "fingerprint": phone.fingerprint().map(|seen| seen.to_string()),
            }),
            Command::At { port, host } => {
                let host = host.unwrap_or(Ipv4Addr::LOCALHOST.into());
                phone.move_to(SocketAddr::new(host, port));
                json!({"ok":true})
            }
            Command::Pair { name } => {
                let answer = phone.pair(name.as_deref().unwrap_or("Phone"))?;
                self.pairing_id = answer.json["pairing_id"].as_str().map(str::to_owned);
                let mut told = told(&answer);
                let seen = phone.pairing_fingerprint();
                told["fingerprint"] = seen.map(|seen| seen.to_string()).into();
                told
            }
            Command::Login { code } => {
                let answer = phone.login(&code)?;
                let mut told = told(&answer);
                told["ke3"] = phone.ke3().into();
                told
            }
            Command::Finish {
                pairing_id: None,
                ke3: None,
            } => told(&phone.finish()?),
            Command::Finish { pairing_id, ke3 } => {
                let id = pairing_id.or_else(|| self.pairing_id.clone());
                let ke3 = ke3.or_else(|| phone.ke3());
                let missing = Failure::OutOfOrder("no pairing or no KE3 to send");
                let (Some(id), Some(ke3)) = (id, ke3) else {
                    return Err(missing);
                };
                told(&phone.send_ke3(&id, &ke3, None)?)
            }
            Command::Code { code } => {
                phone.login(&code)?;
                told(&phone.finish()?)
            }
            Command::Cancel {} => told(&phone.cancel()?),
            Command::Settle {} => json!({"ok":true,"paired":phone.settle()?}),
            Command::Request {
                target,
                body,
                channel,
                signature,
                fingerprint,
                client_id,
                wrong_key,
                ahead,
                repeat,
            } => {
                let fingerprint = match fingerprint.as_deref().map(parse_fingerprint) {
                    Some(None) => return Err(Failure::OutOfOrder("not a fingerprint")),
                    known => known.flatten(),
                };
                let mut answer = phone.ask(&Ask {
                    target: &target,
                    body: body.as_ref(),
                    channel,
                    signature,
                    fingerprint,
                    client_id: client_id.as_deref(),
                    wrong_key,
                    ahead,
                    repeat,
                })?;
                // Version 1 hands out its secret. The phone takes it, and nobody
                // prints it.
                if let Some(Value::String(token)) = answer.json.get_mut("token").map(Value::take) {
                    phone.use_token(&token).map_err(Failure::NotSaved)?;
                }
                told(&answer)
            }
            Command::Hold {
                count,
                channel,
                handshake,
            } => {
                phone.hold(count, channel, handshake)?;
                json!({"ok":true})
            }
            Command::Release {} => json!({"ok":true,"open":phone.release()}),
            Command::UseToken { token, client_id } => {
                if let Some(id) = client_id {
                    phone.set_client_id(&id);
                }
                phone.use_token(&token).map_err(Failure::NotSaved)?;
                json!({"ok":true})
            }
            Command::Forget {} => {
                phone.forget().map_err(Failure::NotSaved)?;
                json!({"ok":true})
            }
            Command::Cheat { trust_any, insist } => {
                phone.trust_any = trust_any.unwrap_or(phone.trust_any);
                phone.insist = insist.unwrap_or(phone.insist);
                json!({"ok":true})
            }
        })
    }
}

fn told(answer: &Answer) -> Value {
    let mut told = json!({"ok":true,"status":answer.status,"body":answer.json});
    if answer.json.is_null() {
        told["bytes"] = answer.body.len().into();
    }
    told
}
