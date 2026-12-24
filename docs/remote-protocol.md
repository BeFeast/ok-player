# OK Player Remote protocol, version 1

A phone app lists the running OK Players, shows what one of them can play and
starts the choice there. Every player embeds the same small server from
`okp-core`. The phone never holds a Jellyfin or YouTube sign-in and never sends
a path or a URL: it sends back ids the player gave it.

Status: draft, implemented as a proof of concept. Fields may be added at any
time, and a client ignores the ones it does not know.

## Reach

- The server is off until the user turns on **Remote control** in Settings. It
  stops, and its advertisement is withdrawn, during a Private Session. To the
  phone that looks the same as a closed player, on purpose.
- An Android TV answers while its app is closed. A `play` from a paired phone and
  a request to pair bring the app to the front if the user allowed that there.
  Otherwise `play` ends with a sentence in `message`, and the pairing is over.
- It accepts connections only from loopback, private IPv4 ranges
  (10/8, 172.16/12, 192.168/16), link-local 169.254/16 and the shared range
  100.64/10 that overlay networks use. Any other peer is dropped without a
  reply. So is a connection that came in on an address the player does not
  offer to phones, for example an office VPN. The address decides who may knock,
  never who is trusted.
- An address from which no paired phone has signed a request since the server
  started gets four connections, and all such addresses together sixteen. When
  the sixteen are taken, a new address gets the place of the one that has been
  silent longest, so silent devices cannot keep out a paired phone that has moved.
- Default port: 44650/tcp on IPv4. If it is taken, the system picks a free one.
  The phone always uses the advertised or last reported port.

## Finding players

DNS-SD service `_okplayer._tcp`, instance name = the player's display name, TXT
records `v=1`, `id=<player id>` and `platform=linux|macos|windows|tvos|androidtv`.
Each shell advertises through the system's own responder (Bonjour, Avahi).

Multicast does not cross an overlay network such as Tailscale or Headscale, so
the phone remembers every paired player: its id, name and the `addresses` from
`GET /v1/info`. It tries the discovered endpoint and the remembered addresses
together, takes the first that answers with the expected `id`, and lets the
user type an address by hand.

## Transport

HTTP/1.1 with JSON bodies in UTF-8, one request per connection. Every body has a
`Content-Length`. Chunked bodies are refused, requests are at most 64 KiB.

| Check | Failure |
|---|---|
| Any `Origin` header (a web page is calling) | 403 `origin` |
| `Host` is not an IP address, `localhost` or a `.local` name (DNS rebinding) | 403 `host` |
| A POST without `Content-Type: application/json` | 415 `content_type` |
| No valid `Authorization`, except on `info` and `pair…` | 401 `unpaired` |
| A valid signature for another session or time, or one used before | 401 `stale` |

The phone sends `Host: okplayer.local` whatever address it dialled. There are no
CORS headers and no GET changes anything.

Traffic is not encrypted in version 1: a listener on the same network can read
it, and a token if it records the pairing itself. An overlay network encrypts its own part of the way.
`fingerprint` in `info` is reserved for the TLS key a later version pins during
pairing.

The player does not prove to the phone that it is the real one either. A device
on the same network that poses as the player can

- make the phone offer to pair again. If the person then types the code from the
  real player, that device gets full access until the phone is removed in Settings;
- give the phone a wrong time, for example an hour ahead. The one action the phone
  signs for it can then be used once later, unless the server has restarted since.

So turn Remote control on only in a network you trust, and do not type a code when
the phone asks for one without a reason.

### Signed requests

A device can announce a player's `id`, so the phone never sends its token to
whoever answers. It signs each request instead, which protects the token and
limits what is signed to one use. The limits above remain:

`Authorization: OKPlayer <client_id>.<session>.<at>.<nonce>.<mac>`

- `session` is `session.id` from `info`, and `at` is the player's clock in whole
  seconds: `session.now` plus the time since that reply. The player accepts 30
  seconds either way.
- `nonce` is new for every request, also for a repeated one: 16 to 64 characters
  of `A-Z a-z 0-9 - _`.
- `mac` is base64url without padding of HMAC-SHA-256. The key is the 32 bytes of
  SHA-256 of the token's text. The message is these lines joined with `\n`:
  `okplayer-1`, the player's `id`, `session`, `at`, `nonce`, the method, the
  target exactly as sent with its query, and the lowercase hex SHA-256 of the
  body (of nothing for a GET).

After 401 `stale` the phone asks `info` again and signs once more. The player
accepts nothing but a signature: the token itself, sent as
`Authorization: Bearer <token>`, gives 401 `unpaired`. A phone never falls back
to it: a player without `session` in `info` needs an update.

Errors: `{"error":{"code":"unpaired","message":"Pair this phone again."}}`. The
message is one plain sentence that can be shown as it is. Extra fields such as
`attempts_left` and `retry_after` sit inside `error`. An id the player does not
know, or no longer knows, gives 404 `not_found`. A request that breaks the rules
above gives 400 `bad_request`, 405 `method`, 411 `length_required` or 413
`too_large`, and 503 `busy` means too many connections at once.

## Pairing

1. `POST /v1/pair` `{"client_id":"<uuid>","client_name":"Phone","method":"code"}`
   → 202 `{"pairing_id":"…","expires_in":60}`. The player shows six digits.
2. `POST /v1/pair/confirm` `{"pairing_id":"…","code":"123456"}`
   → 200 `{"token":"…","player":{…info…}}`.

A wrong code gives 403 `wrong_code` with `attempts_left`. After five wrong codes
or 60 seconds the pairing is gone: 410 `pairing_expired`. While another phone is
pairing: 409 `pairing_busy`. Three pairings in a row that nobody confirmed lock
pairing for 60 seconds: 429 `pairing_locked` with `retry_after` in seconds. Every
further lock is twice as long, up to an hour, until a phone has paired.

`POST /v1/pair/cancel` `{"pairing_id":"…"}` → 200 `{}`. The code leaves the
player's screen and another phone can pair at once. A cancelled pairing still
counts as one that nobody confirmed.

The token is 256 random bits, one per phone. The player stores only its SHA-256
with the phone's name, in `phones.json`, which only the user can read. That digest
is the signing key: whoever reads the file can act as the phone. The user can
remove a phone in Settings. `POST /v1/unpair`, signed → 200 `{}` removes the
calling phone.

## `GET /v1/info`

```json
{"protocol":1,"id":"<uuid>","name":"Desk","platform":"linux","version":"0.11.0",
 "auth":["code"],"fingerprint":null,"paired":true,
 "session":{"id":"…","now":86},
 "capabilities":["browse","search","play","transport","volume","fullscreen"],
 "addresses":[{"host":"192.0.2.10","port":44650,"kind":"lan"},
              {"host":"100.64.0.10","port":44650,"kind":"overlay"}]}
```

Without a signature, or with one of a phone the player does not know, the reply is
still 200 with `"paired":false`. `addresses` is present only for a paired phone. `id` is random, made once per
player profile.

`capabilities` lists what this player acts on. An Apple TV has neither `volume`,
which `mute` belongs to, nor `fullscreen`, and no YouTube folder. A command the
player does not list still gives 200 with the unchanged state, so an app that does
not read the list shows a control without effect and no error.

## `GET /v1/state`

```json
{"revision":42,"status":"playing",
 "item":{"title":"Film","subtitle":"2019","artwork":"/v1/artwork?id=…"},
 "position":63.2,"duration":5400.0,"volume":80,"muted":false,"fullscreen":false,
 "can":{"seek":true,"next":true,"previous":false},"message":null}
```

`status`: `idle`, `opening`, `playing`, `paused`, `ended`, `error`. `item` is null
when idle; `message` explains an `error` in one sentence. It is also set for a
while when a chosen item could not be opened and something else still plays.
`revision` grows with every change except the position. `volume` is a whole
number and, while muted, the level that comes back. `duration` is null when it is
not known. The phone asks once a
second while its screen is open and moves the position itself in between.

## `POST /v1/command`

`{"id":"<uuid>","action":"seek","value":120}` → 200 with the state. A repeated
`id` is answered without running the action twice, so a lost reply can be retried.
The player waits up to a second for the action to take effect, so the state in the
reply usually shows it.

| Action | Value |
|---|---|
| `play`, `pause`, `toggle`, `stop`, `next`, `previous` | none |
| `seek` | seconds from the start |
| `skip` | seconds, negative goes back |
| `volume` | 0 to 100 |
| `mute`, `fullscreen` | boolean |

## `GET /v1/browse?node=…&cursor=…`

Without `node`: the player's top level. The player decides what exists, so a new
source needs no new phone app.

```json
{"title":"OK Player","layout":"list","next":null,"items":[
 {"id":"…","type":"folder","source":"jellyfin","role":"continue","title":"Continue watching"},
 {"id":"…","type":"folder","source":"jellyfin","role":"movies","title":"Movies"},
 {"id":"…","type":"folder","source":"jellyfin","role":"shows","title":"TV shows"},
 {"id":"…","type":"folder","source":"youtube","role":"subscriptions","title":"Subscriptions"}]}
```

Several folders can share a role. A player with more than one film library lists
each as its own `movies` folder, the main one first, and the phone offers them as
a choice. `continue` covers the main film library and the shows.

An item: `id` (opaque), `type` (`folder` or `video`), `source`, `title`, and when known
`subtitle`, `duration` in seconds, `progress` from 0 to 1, `artwork`. `layout` is
`list`, `posters` (2:3) or `videos` (16:9). `next` is a cursor for the following
page or null; only cursors the player gave out are accepted for account feeds.
An `artwork` that starts with `/` is read from the player with a
signed request. One that starts with `https://` is a public picture the phone loads itself.

A source that needs a sign-in on the player still has its folder; opening it
gives 503 `unavailable` with a sentence that says what to do on the player.

## `GET /v1/search?source=jellyfin|youtube&q=…&cursor=…`

The same reply as `browse`. Library results start with the shows of that name, as
folders to open, then come films and episodes.

## `GET /v1/artwork?id=…`

`image/jpeg`, or 404 when there is no picture.

## `POST /v1/play`

`{"id":"<uuid>","item":"<item id>","start":"resume"}` → 202 with the state.
`start` is `resume` or `beginning`. The player opens the item the way a click in
its own library would, with the same history, tracks and rules. Later problems
appear in `state`.
