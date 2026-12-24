//! The routes and the checks in front of them. The rules of version 2 apply to a
//! request that came over TLS, those of version 1 to any other.
use super::catalogue::{Known, Node, no_picture};
use super::http::{ApiError, Reply, Request};
use super::pairing::{ConfirmError, StartError, random_bytes};
use super::player::{current_picture, wait_for};
use super::server::Shared;
use super::signed::Signature;
use super::{
    Command, PROTOCOL_VERSION, PairingPrompt, PlayRequest, SECURE_PROTOCOL_VERSION, address_kind,
    net, pairing,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Cursor, Read};
use std::path::Path;
use uuid::Uuid;

/// Far longer than any item, and small enough for exact seconds.
const MAX_SECONDS: f64 = 1_000_000.0;
const MAX_PICTURE_FILE: u64 = 16 * 1024 * 1024;
const PICTURE_SIDE: u32 = 640;

/// The paired phone that sent this, if any. An error means a phone the player
/// knows, whose signature is not for now. Every other reason to refuse looks the
/// same from outside, or anyone could ask which phones are paired.
pub(super) fn phone(shared: &Shared, request: &Request) -> Result<Option<String>, ApiError> {
    let Some(header) = request.header("authorization") else {
        return Ok(None);
    };
    let Some(signature) = Signature::parse(header) else {
        return Ok(None);
    };
    let player = shared.profile.player_id();
    let certificate = &shared.profile.identity().fingerprint;
    let phone = shared
        .profile
        .verify(signature.phone, request.secure, |key| {
            signature.matches(key, &player, certificate, request)
        });
    if phone.is_some() {
        shared.session.accept(&signature, || shared.now())?;
    }
    Ok(phone)
}

pub(super) fn handle(
    shared: &Shared,
    request: &Request,
    phone: Result<Option<String>, ApiError>,
) -> Result<Reply, ApiError> {
    if request.header("origin").is_some() {
        return Err(ApiError::new(
            403,
            "origin",
            "Web pages cannot control this player.",
        ));
    }
    if !request.header("host").is_some_and(net::host_allowed) {
        return Err(ApiError::new(
            403,
            "host",
            "Use the address of the player itself.",
        ));
    }
    let post = request.method == "POST";
    if post && !is_json(request.header("content-type")) {
        return Err(ApiError::new(
            415,
            "content_type",
            "The player accepts only JSON.",
        ));
    }
    let phone = phone?;
    match request.path.as_str() {
        "/v1/info" => {
            only(request, "GET")?;
            return Ok(Reply::Json(200, info(shared, phone.is_some(), request.secure)));
        }
        "/v1/pair" | "/v1/pair/confirm" | "/v1/pair/cancel" if request.secure => {
            only(request, "POST")?;
            return Err(ApiError::new(
                403,
                "update_needed",
                "Update OK Player Remote on this phone, then pair again.",
            ));
        }
        "/v1/pair" => {
            only(request, "POST")?;
            return pair(shared, body(request)?);
        }
        "/v1/pair/confirm" => {
            only(request, "POST")?;
            return confirm(shared, &body(request)?);
        }
        "/v1/pair/cancel" => {
            only(request, "POST")?;
            let body: CancelBody = body(request)?;
            let now = shared.now();
            if shared.pairing().cancel(&body.pairing_id, now) {
                shared.host.hide_pairing(&body.pairing_id);
            }
            // Also for one that is already gone: the phone wanted it gone.
            return Ok(Reply::Json(200, json!({})));
        }
        path if path.starts_with("/v2/") => return Err(unknown()),
        _ => {}
    }
    let phone =
        phone.ok_or_else(|| ApiError::new(401, "unpaired", "Pair this phone with the player."))?;
    let host = shared.host.as_ref();
    let cursor = request.query("cursor");
    match request.path.as_str() {
        "/v1/unpair" => {
            only(request, "POST")?;
            // The phone is out at once, even if the disk refuses the list.
            shared.profile.remove(&phone).map_err(|_| {
                ApiError::new(
                    503,
                    "unavailable",
                    "The player could not save its list of phones.",
                )
            })?;
            Ok(Reply::Json(200, json!({})))
        }
        "/v1/state" => {
            only(request, "GET")?;
            Ok(Reply::Json(200, shared.state()))
        }
        "/v1/command" => {
            only(request, "POST")?;
            command(shared, &phone, body(request)?)
        }
        "/v1/browse" => {
            only(request, "GET")?;
            let node = Node::parse(request.query("node")).ok_or_else(|| {
                ApiError::new(404, "not_found", "This list is out of date. Open it again.")
            })?;
            shared
                .catalogue
                .browse(host, node, cursor)
                .map(|page| Reply::Json(200, page))
        }
        "/v1/search" => {
            only(request, "GET")?;
            let (Some(source), Some(query)) = (request.query("source"), request.query("q")) else {
                return Err(ApiError::bad_request());
            };
            shared
                .catalogue
                .search(host, source, query, cursor)
                .map(|page| Reply::Json(200, page))
        }
        "/v1/artwork" => {
            only(request, "GET")?;
            artwork(shared, request.query("id").unwrap_or_default()).map(Reply::Jpeg)
        }
        "/v1/play" => {
            only(request, "POST")?;
            play(shared, &phone, &body(request)?)
        }
        _ => Err(unknown()),
    }
}

fn unknown() -> ApiError {
    ApiError::new(404, "not_found", "This player does not know that request.")
}

fn is_json(kind: Option<&str>) -> bool {
    kind.and_then(|kind| kind.split(';').next())
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json"))
}

fn only(request: &Request, method: &str) -> Result<(), ApiError> {
    if request.method == method {
        Ok(())
    } else {
        Err(ApiError::new(
            405,
            "method",
            "The player did not understand this request.",
        ))
    }
}

fn body<T: DeserializeOwned>(request: &Request) -> Result<T, ApiError> {
    serde_json::from_slice(&request.body).map_err(|_| ApiError::bad_request())
}

fn info(shared: &Shared, paired: bool, secure: bool) -> Value {
    let player = shared.host.player();
    let mut info = json!({
        "id": shared.profile.player_id(),
        "name": player.name,
        "platform": player.platform,
        "version": player.version,
        "paired": paired,
        "session": {"id":shared.session.id,"now":shared.now().as_secs()},
        "capabilities": shared.host.features().capabilities(),
    });
    if secure {
        info["protocol"] = SECURE_PROTOCOL_VERSION.into();
        info["auth"] = json!(["opaque"]);
        info["fingerprint"] = shared.profile.identity().fingerprint.as_str().into();
    } else {
        info["protocol"] = PROTOCOL_VERSION.into();
        info["auth"] = json!(["code"]);
        info["fingerprint"] = Value::Null;
        // A hint. Whoever is in between can add it or take it away.
        info["secure"] = json!([SECURE_PROTOCOL_VERSION]);
    }
    if paired {
        info["addresses"] = shared
            .host
            .addresses()
            .into_iter()
            .filter_map(|address| {
                let kind = address_kind(address)?;
                Some(json!({"host":address.to_string(),"port":shared.port,"kind":kind}))
            })
            .collect();
    }
    info
}

#[derive(Deserialize)]
struct PairBody {
    client_id: Uuid,
    #[serde(default)]
    client_name: String,
    #[serde(default)]
    method: Option<String>,
}

fn pair(shared: &Shared, body: PairBody) -> Result<Reply, ApiError> {
    if body.method.is_some_and(|method| method != "code") {
        return Err(ApiError::bad_request());
    }
    let name = display_name(&body.client_name);
    let now = shared.now();
    let (prompt, replaced) = {
        let mut pairing = shared.pairing();
        let (active, replaced) = pairing
            .start(&body.client_id.to_string(), &name, now)
            .map_err(|error| match error {
                StartError::Busy => ApiError::new(
                    409,
                    "pairing_busy",
                    "Another phone is pairing with this player. Try again in a minute.",
                ),
                StartError::Locked { retry_after } => ApiError {
                    retry_after: Some(retry_after),
                    ..ApiError::new(
                        429,
                        "pairing_locked",
                        "Too many attempts to pair. Try again later.",
                    )
                },
            })?;
        let prompt = PairingPrompt {
            pairing_id: active.id.clone(),
            client_name: active.client_name.clone(),
            code: active.code.clone(),
            expires_in: pairing::LIFETIME.as_secs(),
        };
        (prompt, replaced)
    };
    if let Some(old) = replaced {
        shared.host.hide_pairing(&old);
    }
    let reply = json!({"pairing_id":prompt.pairing_id,"expires_in":prompt.expires_in});
    shared.host.show_pairing(prompt);
    Ok(Reply::Json(202, reply))
}

/// The name appears on the player's screen next to the code.
fn display_name(name: &str) -> String {
    let name: String = name
        .chars()
        // Control characters and the marks that reorder text around them.
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        })
        .take(64)
        .collect();
    let name = name.trim();
    if name.is_empty() {
        "Phone".to_owned()
    } else {
        name.to_owned()
    }
}

#[derive(Deserialize)]
struct CancelBody {
    pairing_id: String,
}

#[derive(Deserialize)]
struct ConfirmBody {
    pairing_id: String,
    code: String,
}

fn confirm(shared: &Shared, body: &ConfirmBody) -> Result<Reply, ApiError> {
    let now = shared.now();
    let confirmed = shared.pairing().confirm(&body.pairing_id, &body.code, now);
    let phone = match confirmed {
        Ok(phone) => phone,
        Err(ConfirmError::Expired) => {
            shared.host.hide_pairing(&body.pairing_id);
            return Err(ApiError::new(
                410,
                "pairing_expired",
                "This code is no longer valid. Start pairing again.",
            ));
        }
        Err(ConfirmError::WrongCode { attempts_left }) => {
            if attempts_left == 0 {
                shared.host.hide_pairing(&body.pairing_id);
            }
            return Err(ApiError {
                attempts_left: Some(attempts_left),
                ..ApiError::new(403, "wrong_code", "That is not the code on the player.")
            });
        }
    };
    shared.host.hide_pairing(&phone.id);
    let token = URL_SAFE_NO_PAD.encode(random_bytes::<32>());
    shared
        .profile
        .add(&phone.client_id, &phone.client_name, &token)
        .map_err(|_| {
            ApiError::new(
                503,
                "unavailable",
                "The player could not save this phone. Check its disk and pair again.",
            )
        })?;
    Ok(Reply::Json(
        200,
        json!({"token":token,"player":info(shared, true, false)}),
    ))
}

#[derive(Deserialize)]
struct CommandBody {
    id: String,
    action: String,
    #[serde(default)]
    value: Value,
}

#[derive(Serialize)]
struct CommandText<'a> {
    action: &'a str,
    #[serde(skip_serializing_if = "Value::is_null")]
    value: Value,
}

fn parse_command(action: &str, value: Value) -> Option<Command> {
    let value = if matches!(
        action,
        "play" | "pause" | "toggle" | "stop" | "next" | "previous"
    ) {
        Value::Null
    } else {
        value
    };
    let command = serde_json::to_value(CommandText { action, value })
        .and_then(serde_json::from_value)
        .ok()?;
    let valid = match command {
        Command::Seek(seconds) => (0.0..=MAX_SECONDS).contains(&seconds),
        Command::Skip(seconds) => seconds.abs() <= MAX_SECONDS,
        Command::Volume(level) => (0.0..=100.0).contains(&level),
        _ => true,
    };
    valid.then_some(command)
}

/// Any short text without spaces, so that it can be a UUID in either case.
fn request_id(id: &str) -> Result<&str, ApiError> {
    if (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_graphic()) {
        Ok(id)
    } else {
        Err(ApiError::bad_request())
    }
}

fn command(shared: &Shared, phone: &str, body: CommandBody) -> Result<Reply, ApiError> {
    let id = request_id(&body.id)?;
    let command = parse_command(&body.action, body.value).ok_or_else(ApiError::bad_request)?;
    // An app that does not read `capabilities` still offers its slider. It gets
    // the state as it stays, not an error.
    if shared.host.features().allow(command) && shared.player.begin(phone, id) {
        let before = shared.host.state();
        if matches!(command, Command::Stop | Command::Next | Command::Previous) {
            shared.player.settle();
        }
        shared.host.command(command);
        wait_for(shared.host.as_ref(), command, &before, || shared.stopping());
    }
    Ok(Reply::Json(200, shared.state()))
}

#[derive(Deserialize)]
struct PlayBody {
    id: String,
    item: String,
    #[serde(default)]
    start: Start,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Start {
    #[default]
    Resume,
    Beginning,
}

fn play(shared: &Shared, phone: &str, body: &PlayBody) -> Result<Reply, ApiError> {
    let id = request_id(&body.id)?;
    if shared.player.begin(phone, id) {
        let host = shared.host.as_ref();
        let chosen = shared
            .catalogue
            .choose(host, &body.item)
            .inspect_err(|_| shared.player.forget(phone, id))?;
        let known = shared.catalogue.known(&body.item).unwrap_or_else(|| Known {
            title: chosen.title.clone(),
            subtitle: None,
            artwork: None,
        });
        // The shell reports a failure under this id. It is unique, unlike the
        // phone's, which another phone could repeat.
        let request = Uuid::new_v4().to_string();
        let source = host.state().source;
        shared.player.opening(&request, known, source, shared.now());
        host.play(PlayRequest {
            id: request,
            title: chosen.title,
            media: chosen.media,
            resume: body.start == Start::Resume,
        });
    }
    Ok(Reply::Json(202, shared.state()))
}

fn artwork(shared: &Shared, id: &str) -> Result<Vec<u8>, ApiError> {
    if let Some(item) = id
        .strip_prefix("jellyfin.")
        .and_then(|item| Uuid::try_parse(item).ok())
    {
        return shared.catalogue.artwork(shared.host.as_ref(), item);
    }
    current_picture(&shared.host.state(), id)
        .and_then(|path| picture(&path))
        .ok_or_else(no_picture)
}

/// Covers next to a file come in any size and format. The phone gets a small JPEG.
fn picture(path: &Path) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_PICTURE_FILE {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_PICTURE_FILE).read_to_end(&mut bytes).ok()?;
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let image = reader
        .decode()
        .ok()?
        .thumbnail(PICTURE_SIDE, PICTURE_SIDE)
        .to_rgb8();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85)
        .encode_image(&image)
        .ok()?;
    Some(jpeg)
}
