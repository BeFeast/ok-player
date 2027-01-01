//! The routes and the checks in front of them. The rules of version 2 apply to a
//! request that came over TLS, those of version 1 to any other.
use super::catalogue::{Known, Node, no_picture};
use super::http::{ApiError, Reply, Request};
use super::pairing::{Offer, Pairing, StartError, StepError};
use super::player::{can_apply, current_picture, wait_for};
use super::server::Shared;
use super::signed::Signature;
use super::{
    Command, PROTOCOL_VERSION, PairingPrompt, PlayRequest, RemoteHost, SECURE_PROTOCOL_VERSION,
    address_kind, net, pairing, users,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use okp_pairing::{Exchange, PairingCode, PlayerPairing};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Cursor, Read};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::Path;
use std::time::Duration;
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
    let certificate = shared.profile.identity().fingerprint;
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
            return Ok(Reply::Json(
                200,
                info(shared, phone.is_some(), request.secure),
            ));
        }
        // Its code would cross the network, so no player shows one any more.
        "/v1/pair" | "/v1/pair/confirm" | "/v1/pair/cancel" => {
            only(request, "POST")?;
            return Err(ApiError::new(
                403,
                "update_needed",
                "Update OK Player Remote on this phone, then pair again.",
            ));
        }
        path if path.starts_with("/v2/") && !request.secure => return Err(unknown()),
        "/v2/pair" => {
            only(request, "POST")?;
            return pair(shared, request);
        }
        "/v2/pair/login" => {
            only(request, "POST")?;
            return login(shared, &body(request)?);
        }
        "/v2/pair/finish" => {
            only(request, "POST")?;
            return finish(shared, &body(request)?);
        }
        "/v2/pair/cancel" => {
            only(request, "POST")?;
            let body: CancelBody = body(request)?;
            cancel(shared, &body.pairing_id);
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
            Ok(Reply::Json(200, users::state(shared, &phone)))
        }
        "/v1/command" => {
            only(request, "POST")?;
            command(shared, &phone, body(request)?)
        }
        "/v1/browse" => {
            only(request, "GET")?;
            let host = &users::ForPhone::new(shared, &phone)?;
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
            let host = &users::ForPhone::new(shared, &phone)?;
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
            let host = &users::ForPhone::new(shared, &phone)?;
            artwork(shared, host, request.query("id").unwrap_or_default()).map(Reply::Jpeg)
        }
        "/v1/play" => {
            only(request, "POST")?;
            let host = &users::ForPhone::new(shared, &phone)?;
            play(shared, host, &phone, &body(request)?)
        }
        // They name people and the address of their server.
        path if path.starts_with("/v1/users") && request.secure && host.features().users => {
            only(request, if path == "/v1/users" { "GET" } else { "POST" })?;
            match path {
                "/v1/users" => Ok(Reply::Json(200, users::list(shared, &phone))),
                "/v1/users/approve" => users::approve(shared, &body(request)?),
                "/v1/users/join" => users::join(shared, &phone),
                "/v1/users/join/finish" => users::finish(shared, &phone),
                "/v1/users/use" => users::change(shared, &phone, &body(request)?),
                _ => Err(unknown()),
            }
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
        info["fingerprint"] = shared.profile.identity().fingerprint.to_string().into();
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
}

fn pair(shared: &Shared, request: &Request) -> Result<Reply, ApiError> {
    let body: PairBody = body(request)?;
    let client_id = body.client_id.to_string();
    // Nothing is made for a phone that has to wait anyway.
    shared
        .pairing()
        .free(&client_id, shared.now())
        .map_err(not_now)?;
    // Everything that needs randomness comes before the pairing begins. Without
    // any this panics, and the player goes on as if nobody had asked.
    let id = Uuid::new_v4().to_string();
    let code = PairingCode::generate();
    let player_id = shared.profile.player_id();
    let expires_in = pairing::LIFETIME.as_secs();
    let reply = json!({
        "pairing_id": id,
        "expires_in": expires_in,
        "player": {"id":player_id,"name":shared.host.player().name},
    });
    // Both sides hash these bytes, so exactly they are sent.
    let reply = reply.to_string().into_bytes();
    let exchange = Exchange {
        client_id: &client_id,
        player_id: &player_id,
        certificate: shared.profile.identity().fingerprint,
        request: &request.body,
        response: &reply,
    };
    let player =
        PlayerPairing::start(&code, &id, &exchange).map_err(|_| ApiError::bad_request())?;
    let client_name = display_name(&body.client_name);
    let offer = Offer {
        id: id.clone(),
        client_id,
        client_name: client_name.clone(),
        player,
    };
    let (over, started) = shared.pairing().start(offer, shared.now());
    if let Err(error) = started {
        if let Some(over) = over {
            shared.host.hide_pairing(&over);
        }
        return Err(not_now(error));
    }
    let prompt = PairingPrompt {
        pairing_id: id.clone(),
        client_name,
        code: code.as_str().to_owned(),
        expires_in,
    };
    or_cancel(shared, &id, || {
        if let Some(over) = over {
            shared.host.hide_pairing(&over);
        }
        shared.host.show_pairing(prompt);
    });
    Ok(Reply::Written(202, reply))
}

fn not_now(error: StartError) -> ApiError {
    match error {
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
    }
}

/// A panic in the middle ends only this connection. Its pairing must not stay
/// behind and keep every other phone waiting.
fn or_cancel<T>(shared: &Shared, id: &str, work: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|panic| {
        cancel(shared, id);
        resume_unwind(panic)
    })
}

fn cancel(shared: &Shared, id: &str) {
    let now = shared.now();
    if shared.pairing().cancel(id, now) {
        shared.host.hide_pairing(id);
    }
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

/// A message that is missing counts like one that is broken.
#[derive(Deserialize)]
struct LoginBody {
    pairing_id: String,
    #[serde(default)]
    ke1: String,
}

#[derive(Deserialize)]
struct FinishBody {
    pairing_id: String,
    #[serde(default)]
    ke3: String,
}

fn login(shared: &Shared, body: &LoginBody) -> Result<Reply, ApiError> {
    let (ke2, attempts_left) = step(shared, &body.pairing_id, &body.ke1, Pairing::login)?;
    let ke2 = URL_SAFE_NO_PAD.encode(ke2);
    Ok(Reply::Json(
        200,
        json!({"ke2":ke2,"attempts_left":attempts_left}),
    ))
}

fn finish(shared: &Shared, body: &FinishBody) -> Result<Reply, ApiError> {
    let phone = step(shared, &body.pairing_id, &body.ke3, Pairing::finish)?;
    shared.host.hide_pairing(&body.pairing_id);
    shared
        .profile
        .add_secure(&phone.client_id, &phone.client_name, &phone.key)
        .map_err(|_| {
            ApiError::new(
                503,
                "unavailable",
                "The player could not save this phone. Check its disk and pair again.",
            )
        })?;
    Ok(Reply::Json(200, json!({"player":info(shared, true, true)})))
}

type Step<T> = fn(&mut Pairing, &str, &[u8], Duration) -> Result<T, StepError>;

/// One message of the phone in a pairing that has begun.
fn step<T>(shared: &Shared, id: &str, message: &str, step: Step<T>) -> Result<T, ApiError> {
    // What is not base64 is no message either, and costs the same.
    let message = URL_SAFE_NO_PAD.decode(message).unwrap_or_default();
    let done = or_cancel(shared, id, || {
        let now = shared.now();
        step(&mut shared.pairing(), id, &message, now)
    });
    done.map_err(|error| {
        let (attempts_left, refusal) = match error {
            StepError::Expired => {
                shared.host.hide_pairing(id);
                return ApiError::new(
                    410,
                    "pairing_expired",
                    "This code is no longer valid. Start pairing again.",
                );
            }
            StepError::Malformed { attempts_left } => (attempts_left, ApiError::bad_request()),
            StepError::WrongCode { attempts_left } => (
                attempts_left,
                ApiError::new(403, "wrong_code", "That is not the code on the player."),
            ),
        };
        if attempts_left == 0 {
            shared.host.hide_pairing(id);
        }
        ApiError {
            attempts_left: Some(attempts_left),
            ..refusal
        }
    })
}

#[derive(Deserialize)]
struct CommandBody {
    id: String,
    action: String,
    #[serde(default)]
    value: Value,
    /// With `next` and `previous`: the episode that the phone shows.
    #[serde(default)]
    from: Option<String>,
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
    let features = shared.host.features();
    if features.episodes && matches!(command, Command::Next | Command::Previous) {
        to_neighbour(shared, phone, id, command, body.from.as_deref())?;
        return Ok(Reply::Json(200, users::state(shared, phone)));
    }
    // An app that does not read `capabilities` still offers its slider. It gets
    // the state as it stays, not an error.
    if features.allow(command) && shared.player.begin(phone, id) {
        let before = shared.host.state();
        if matches!(command, Command::Stop | Command::Next | Command::Previous) {
            shared.player.settle();
        }
        // A track of a film that is gone, or a button. The reply tells what there is now.
        let names_something = matches!(command, Command::Track(_) | Command::SkipIntro(_));
        if !names_something || can_apply(command, &before) {
            shared.host.command(command);
            wait_for(shared.host.as_ref(), command, &before, || shared.stopping());
        }
    }
    Ok(Reply::Json(200, users::state(shared, phone)))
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

fn play(
    shared: &Shared,
    host: &dyn RemoteHost,
    phone: &str,
    body: &PlayBody,
) -> Result<Reply, ApiError> {
    let id = request_id(&body.id)?;
    if shared.player.begin(phone, id) {
        open(shared, host, &body.item, body.start == Start::Resume)
            .inspect_err(|_| shared.player.forget(phone, id))?;
    }
    Ok(Reply::Json(202, users::state(shared, phone)))
}

fn open(shared: &Shared, host: &dyn RemoteHost, item: &str, resume: bool) -> Result<(), ApiError> {
    let chosen = shared.catalogue.choose(host, item)?;
    let known = shared.catalogue.known(item).unwrap_or_else(|| Known {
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
        resume,
    });
    Ok(())
}

/// To the episode before or after the one that plays, as if it had been chosen in the list. Nothing
/// happens while a phone is told that it cannot, or when it still shows another episode: `from`.
fn to_neighbour(
    shared: &Shared,
    phone: &str,
    id: &str,
    command: Command,
    from: Option<&str>,
) -> Result<(), ApiError> {
    let host = users::ForPhone::new(shared, phone)?;
    let _turn = shared.episodes.turn();
    if !shared.player.begin(phone, id) {
        return Ok(());
    }
    let state = host.state();
    let around = shared.episodes.around(&state).unwrap_or_default();
    let (button, target) = if command == Command::Next {
        ("next", around.next)
    } else {
        ("previous", around.previous)
    };
    let allowed = shared.view(&state)["can"][button] == true;
    if !allowed || from.is_some_and(|from| from != around.current) {
        return Ok(());
    }
    target.map_or(Ok(()), |target| {
        open(shared, &host, &target, true).inspect_err(|_| shared.player.forget(phone, id))
    })
}

fn artwork(shared: &Shared, host: &dyn RemoteHost, id: &str) -> Result<Vec<u8>, ApiError> {
    if let Some(item) = id
        .strip_prefix("jellyfin.")
        .and_then(|item| Uuid::try_parse(item).ok())
    {
        return shared.catalogue.artwork(host, item);
    }
    current_picture(&host.state(), id)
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

#[cfg(test)]
mod tests {
    /// #1827: the queue takes the address of a film that the library gave out for Play Next. A phone
    /// has no command that puts any address into it.
    #[test]
    fn a_phone_cannot_put_an_address_into_the_queue() {
        let row = serde_json::json!("okpjellyfin://0123/Jellyfin.mkv");
        for action in ["queue", "queuerow", "playnext", "open", "playlist"] {
            assert!(
                super::parse_command(action, row.clone()).is_none(),
                "{action}"
            );
        }
    }

    use super::*;
    use crate::remote::tests::{CLIENT, OTHER, Player};

    #[test]
    fn a_panic_in_a_pairing_leaves_the_player_and_the_place_free() {
        let player = Player::start();
        let shared = &player.server.shared;
        assert_eq!(player.ask(CLIENT).status, 202);
        let id = player.prompt().pairing_id;
        // What a crate does that finds no randomness, with everything locked.
        let broken: Step<()> = |_, _, _, _| panic!("no randomness");
        let ended = catch_unwind(AssertUnwindSafe(|| step(shared, &id, "", broken)));
        assert!(ended.is_err());
        assert_eq!(player.hidden(), [id]);
        // The next phone neither waits nor meets a broken lock.
        assert_eq!(player.ask(OTHER).status, 202);
        assert_eq!(player.confirm(&player.prompt().code).status, 200);
    }
}
