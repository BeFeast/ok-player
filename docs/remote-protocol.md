# OK Player Remote protocol, version 2

A phone app lists the running OK Players, shows what one of them can play and
starts the choice there. Every player embeds the same small server from
`okp-core`. The phone never holds a Jellyfin or YouTube sign-in and never sends
a path or a URL: it sends back ids the player gave it.

In version 2 everything after the first question goes through TLS. The phone
learns the player's certificate while it pairs, and the six letters it pairs with
prove both sides to each other. Version 1, which had neither, is at the end: a
phone that paired by it goes on until it pairs again.

This document is enough to write a phone. Fields may be added at any time, and a
client ignores the ones it does not know.

**Notation.** `b64` is base64url without `=`. `hex` is lowercase. `F` is the hex
SHA-256 of the player's certificate in DER. Lines are joined with `\n`, with none
at the end.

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
`v` stays 1 for phones that know nothing else. It does not say what the player
can do. Each shell advertises through the system's own responder (Bonjour, Avahi).

Multicast does not cross an overlay network such as Tailscale or Headscale, so
the phone remembers every paired player: its id, name and the `addresses` from
`GET /v1/info`. It tries the discovered endpoint and the remembered addresses
together, takes the first that answers as the expected player, and lets the
user type an address by hand. What an advertisement says is not proven: anyone
on the network can announce any `id` and name.

## Two channels on one port

The first byte of a connection decides. `0x16` starts TLS, and version 2 applies.
Anything else is plain HTTP, and version 1 applies.

The TLS channel:

- TLS 1.3 only. The phone sends the server name `okplayer.local` whatever address
  it dialled.
- The player's certificate signs itself (ECDSA P-256) and is made once per player
  profile. **The phone compares `F` and nothing else.** Names, dates and the issuer
  mean nothing, and the clock of either side may be wrong.
- The player gives out no session tickets and takes no early data. The phone turns
  resumption and tickets off, because a resumed session does not show the
  certificate again. If the certificate check did not run on a connection, the
  phone closes it and sends nothing.
- A connection has 8 seconds for the handshake and the whole request together.
- The phone turns Nagle's algorithm off (`TCP_NODELAY`). Otherwise its request waits
  until the player has confirmed the end of the handshake: every time about 40 ms
  with a player on Linux, a few on macOS.
- A player with too many connections answers 503 `busy` in plain HTTP, also to a
  phone that started TLS. To that phone the handshake just fails.

Inside either channel: HTTP/1.1 with JSON bodies in UTF-8, one request per
connection. Every body has a `Content-Length`. Chunked bodies are refused,
requests are at most 64 KiB. Over TLS the player ends its reply with
`close_notify`; a stream that ends without it, or before `Content-Length`, was cut.

| Check, in this order | Failure |
|---|---|
| Any `Origin` header (a web page is calling) | 403 `origin` |
| `Host` is not an IP address, `localhost` or a `.local` name (DNS rebinding) | 403 `host` |
| A POST without `Content-Type: application/json` | 415 `content_type` |
| A valid signature for another session or time, or one used before | 401 `stale` |
| No valid `Authorization`, except on `info` and on pairing | 401 `unpaired` |

The phone sends `Host: okplayer.local` whatever address it dialled. There are no
CORS headers and no GET changes anything.

| | Over TLS | Plain |
|---|---|---|
| `GET /v1/info` | `protocol` 2 | `protocol` 1 and the hint `secure` |
| `/v2/pair…` | pairing | 404 `not_found` |
| `/v1/pair…` | 403 `update_needed` | 403 `update_needed` |
| `/v1/state`, `command`, `browse`, `search`, `artwork`, `play`, `unpair` | phones of version 2 | phones of version 1 |

The routes after pairing keep `/v1/` in their names, because their contents did
not change.

`"secure":[2]` in the plain `info` tells a phone that TLS works here. It is a hint
nobody vouches for. Adding it only gets in the way of a connection. Taking it away
keeps a phone that has only a version 1 token on version 1, so its absence does not
prove an old player. The phone does not remember it.

## Errors

`{"error":{"code":"unpaired","message":"Pair this phone with the player."}}`. The
`message` is one plain sentence. The phone may show it as it is once the player has
proved itself, and never before that. Extra fields such as `attempts_left` and
`retry_after` sit inside `error`.

| Status and `code` | Meaning |
|---|---|
| 400 `bad_request` | Not understood: a broken head or body, a message of the wrong length |
| 401 `unpaired` | No signature, an unknown phone, a wrong signature or one of the other version. The replies are the same to the byte, so they do not tell which phones are paired |
| 401 `stale` | The signature is right, but not its time, session or nonce |
| 403 `origin`, `host` | See the checks above |
| 403 `wrong_code` | The last message of a pairing does not fit |
| 403 `update_needed` | Pairing by version 1 |
| 404 `not_found` | An unknown route, or an id the player does not know or no longer knows |
| 405 `method`, 411 `length_required`, 413 `too_large`, 415 `content_type` | As they say |
| 409 `pairing_busy` | Another phone is pairing |
| 410 `pairing_expired` | The time or the attempts ran out, or no such pairing |
| 429 `pairing_locked` | Too many pairings nobody finished; `retry_after` in seconds |
| 503 `busy` | Too many connections at once |
| 503 `unavailable` | A source or the player's disk; the sentence says what to do |

## Pairing

Over TLS only. The phone remembers the `F` of the first connection and requires it
on every further one of this pairing. If it changes, the pairing is over.

**1. Ask.** `POST /v2/pair`

```json
{"client_id":"<uuid in lowercase>","client_name":"Phone"}
```

→ 202

```json
{"pairing_id":"…","expires_in":60,"player":{"id":"<uuid>","name":"Desk"}}
```

The phone makes its `client_id` once and keeps it. The player shows six letters out
of `BCDFGHJKLMNPQRSTVWXZ`. There are no digits on purpose: an app of version 1
takes only digits, so nobody can type this code into it and have it sent in the
clear. The phone keeps the exact bytes of both bodies.

Until step 3 the phone shows nothing that came from the network, neither the name
nor a `message`: whoever poses as the player could put a code of its own there. The
text is fixed: “Enter the code from the player's own screen. If it shows no code,
stop.” Errors get the phone's own words by `code`. A phone that already knows which
player it wants stops when `player.id` is another one.

**2. Log in.** The code is the password of an OPAQUE exchange (RFC 9807):

| Parameter | Value |
|---|---|
| Suite | OPAQUE-3DH, ristretto255-SHA512, HKDF, HMAC and Hash with SHA-512, KSF = Identity |
| Password | the 6 letters as ASCII, in upper case; the phone converts what is typed and drops other characters |
| `client_identity` | `client_id` |
| `server_identity` | `player.id` |
| `credential_identifier` | `pairing_id` |
| `context` | four lines: `okplayer-pair-2`, `F`, hex SHA-256 of the request body of step 1, hex SHA-256 of the reply body of step 1 |

`F` is the one the phone saw. The player uses its own, so a device in between ends
the pairing. Both sides have this in the crate `okp-pairing`, with a C interface.

`POST /v2/pair/login` `{"pairing_id":"…","ke1":"<b64 of 96 bytes>"}`
→ 200 `{"ke2":"<b64 of 320 bytes>","attempts_left":4}`

KE2 already tells the phone whether the code was right, so the player takes an
attempt away before it sends KE2, and there are five. A malformed KE1 costs one as
well: 400 `bad_request` with `attempts_left`. After the fifth KE2 the player waits
only for its KE3. A sixth login ends the pairing: 410 `pairing_expired`.

**3. Finish.** The phone checks KE2.

- It does not fit: a wrong code, or somebody else answers. The phone sends no KE3.
  The next code starts step 2 again with a new KE1. From the second failure on the
  phone adds “Another device may be answering for this player.” After five codes
  it stops and cancels, whatever `attempts_left` says.
- It fits: the player is the one that shows the code. The phone derives

  ```
  K = HKDF-SHA-256(ikm = session_key (64 bytes), salt = empty,
                   info = "okplayer-2 signing key", L = 32)
  ```

  and **stores `{K, F, pending}` beside its older record before it sends KE3**. If
  that fails it cancels instead. Then `POST /v2/pair/finish`
  `{"pairing_id":"…","ke3":"<b64 of 64 bytes>"}` → 200 `{"player":{…info…}}`.

KE3 answers the last KE2 and works once. A wrong one (403 `wrong_code`), a malformed
one (400 `bad_request`) and a further login each spend that KE2, so the phone then
logs in again if `attempts_left` in the error allows it. The player stores the phone only now, and
the phone's earlier key or token stops working. The new record replaces the older
one on the phone after this 200, or after a signed `info` with `"paired":true`. So
a lost reply costs nothing: after a restart a phone with a pending record first
asks a signed `info` over TLS with its `F`. When that says `"paired":false` 60
seconds after KE3 was sent, the pending record goes and the older one stays.

`K` never crosses the network.

**Cancel.** `POST /v2/pair/cancel` `{"pairing_id":"…"}` → 200 `{}`, also when that
pairing is already over; without a `pairing_id` or with a broken body 400 `bad_request`,
as everywhere. The code leaves the player's screen and another phone can pair at once. A cancelled pairing
counts as one that nobody finished.

**Limits.** A code lives for 60 seconds. One phone pairs at a time. Three pairings
in a row that nobody finished lock pairing for 60 seconds, and every further lock is
twice as long, up to an hour, until a phone has paired.

`POST /v1/unpair`, signed → 200 `{}` removes the calling phone. The user can also
remove a phone in the player's Settings.

## Signed requests

`Authorization: OKPlayer <client_id>.<session>.<at>.<nonce>.<mac>`

- `session` is `session.id` from `info`, and `at` is the player's clock in whole
  seconds: `session.now` plus the time since that reply. The player accepts 30
  seconds either way.
- `nonce` is new for every request, also for a repeated one: 16 to 64 characters
  of `A-Z a-z 0-9 - _`.
- `mac` is `b64(HMAC-SHA-256(K, text))`. `K` is used as it is. The text is nine lines:

```
okplayer-2
<player id>
<F>
<session>
<at>
<nonce>
<method>
<target exactly as sent, with its query>
<hex SHA-256 of the body, of nothing for a GET>
```

**`F` here is the certificate of the connection that carries the request**, not the
stored one, so the phone signs after the handshake. As long as the phone's check
works the two are equal. If it ever fails, a device in between still cannot pass
the request on.

After 401 `stale` the phone asks `info` again and signs once more.

## Which record a phone uses

| It has | It sees | It does |
|---|---|---|
| A version 2 record | its `F` | works |
| A version 2 record | another `F`, or no TLS | sends nothing signed to this address and tries the others |
| Only a version 1 token | `secure` with 2 | works by version 1, always shows “Not protected”, and offers to pair once more |
| Only a version 1 token | no `secure` | works by version 1 and always shows “Not protected”, with the advice to update OK Player |
| Nothing | `secure` with 2 | pairs by version 2 |
| Nothing | no `secure` | “Update OK Player”; it never pairs by version 1 |

**A phone with a version 2 record never sends a signed request or a command in the
clear.** When no address shows its `F`, it may ask one address `GET /v1/info` in the
clear, without `Authorization` and without its `client_id`, only to choose a sentence:

| Answer | What it means to the user |
|---|---|
| Another `id` | Another player uses this address now |
| The same `id` or none, and TLS showed another `F` | “Another device answers as Desk”, with “Pair again” |
| The same `id`, no TLS, no `secure` | “Update OK Player on Desk” |
| The same `id`, no TLS, `secure` with 2 | “Desk is busy”; it tries again |
| None, and no TLS | The player is not reachable |

A new `F` never replaces the stored one without a pairing. Before it pairs, a phone
asks whether it is paired already only if it has a version 2 record and sees its `F`,
or has only a token and the player sends no `secure`. Otherwise it goes straight to
`POST /v2/pair`.

## What the player keeps

In the profile's `remote` directory, which only the user can read:

- `phones.json`, version 1: the player's `id` and, for each phone, its name, dates and
  `token_sha256`. For a phone of version 2 that field holds `okplayer-2:<hex K>`. A
  player from before version 2 does not take this for a key and writes it back as it
  is, so an older version and back costs no pairing. Without the prefix the phone is
  one of version 1.
- `identity.json`: `{"cert":"<b64 DER>","key":"<b64 PKCS#8>"}`, written once before the
  port opens. If its contents cannot be used it becomes `identity.unreadable.json`, the
  player makes a new certificate, and every phone of version 2 has to pair again. If the
  file cannot be read at all, or not be written the first time, Remote control does not
  start.

An Apple TV may empty this directory while the app is closed, so the app keeps a copy in
the Keychain. A version of the app from before `identity.json` keeps no copy of that
file. If the directory is emptied while such a version is installed, the next newer one
makes a new certificate, and every phone of version 2 has to pair once more.

Whoever reads these files can act as the phones and as the player. To give a copy of
a profile its own identity, delete its `remote` directory.

## What remains open

- Name, `id` and platform of a player are visible to the network, and so is the plain
  `info`.
- Anyone on the network can get in the way: false advertisements, an occupied pairing,
  cut connections.
- A recording of the traffic could be read once the elliptic curve key exchange of TLS
  is broken, by a quantum computer for one.
- A phone that still uses version 1 is as open as it was, see the end.

## `GET /v1/info`

```json
{"protocol":2,"id":"<uuid>","name":"Desk","platform":"linux","version":"0.11.0",
 "auth":["opaque"],"fingerprint":"<F>","paired":true,
 "session":{"id":"…","now":86},
 "capabilities":["browse","search","play","transport","volume","fullscreen"],
 "addresses":[{"host":"192.0.2.10","port":44650,"kind":"lan"},
              {"host":"100.64.0.10","port":44650,"kind":"overlay"}]}
```

Without a signature, or with one the player does not accept, the reply is still 200
with `"paired":false`; only 401 `stale` differs. `addresses` is present only for a
paired phone. `id` is random, made once per player profile. The phone checks `id` and
`fingerprint` against what it expects and saw.

In the clear the reply has `"protocol":1`, `"auth":["code"]`, `"fingerprint":null` and
`"secure":[2]`.

`capabilities` lists what this player acts on. An Apple TV has neither `volume`,
which `mute` belongs to, nor `fullscreen`, and no YouTube folder. A command the
player does not list still gives 200 with the unchanged state, so an app that does
not read the list shows a control without effect and no error.

`tracks` says that the player names its sounds and subtitles in the state and changes
them. A phone shows these lists only for a player that has it.

`skip_intro` says that the player tells when "Skip intro" is on its screen and takes a press
of it. `episodes` says that it finds the other episodes of a show. Without them a phone
offers neither.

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

With `tracks` among the capabilities the state has them while something is open:

```json
"tracks":{"audio":[{"id":"3f…","name":"Russian · Dubbed"},{"id":"a0…","name":"English"}],
 "subtitles":[{"id":"77…","name":"Off"},{"id":"1c…","name":"Hebrew"}],
 "audio_on":"3f…","subtitles_on":"77…","pending":null,"note":null,"problem":null}
```

`audio_on` and `subtitles_on` are what is on, not what was asked for. `pending` is a
track that was chosen and is not on yet; another sound can take as long as opening the
film. `problem` is one sentence for a while after a choice that did not work, and the
track from before is on again then. `note` is one sentence about subtitles that cannot be
chosen. "Off" is a row like any other, and without subtitles the list is empty. An `id` is opaque,
16 hex digits, and belongs to one film: a command that comes after the next film has
opened finds no such track and changes nothing.

With `skip_intro` among the capabilities the state has `"skip_intro":"00c1…"` while the button
is on the screen of the player: an opaque id, 16 hex digits, another one each time it comes. A
press that names a button which has gone changes nothing.

With `episodes` the state has the show while an episode plays, whoever began it and wherever:

```json
"episodes":{"node":"jellyfin.episodes.…","current":"jellyfin.video.…"}
```

`node` lists all its episodes, and `current` is the `id` of the one that plays. An item of that list has its
`season`, 0 for specials. `can.next` and `can.previous` then say whether there is an episode after
or before it. They go over the end of a season and leave out specials. It takes a moment
until the player has found them, and a film has none. Both are false while an episode opens, and
a step then does nothing. `next` and `previous` can carry `"from"` beside the action, the `id` of the episode
that the phone shows: when another one is on by then, nothing happens.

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
| `track` | the `id` of a row in `tracks` |
| `skip_intro` | the id in `skip_intro` |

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
a choice. `continue` covers the main film library and the shows. Any other library that
can hold videos, such as home videos, is a folder with the role `library` and its own name.
Collections are listed only while the player hides nothing, adult content included, because a
collection can name a title of any library and folder. A phone lists a folder whose role it does not know by its title.

`node=home` is the phone's first screen: folders in the order of their rows, each read with
a request of its own.

| Role | What its folder lists |
|---|---|
| `continue` | as above |
| `next` | one episode for each show, the one after the last that was watched |
| `recent` | the newest films, and the newest episode of each show with the cover of the show |
| `suggested` | films like the last one that was watched; the `title` of the page names it |

They cover the same libraries as `continue`. An empty list means that there is nothing, and the
phone leaves the row out. A Private Session of a phone that lists for itself leaves all but
`recent` empty. The top level does not name them, so a phone that does not know them shows what it
always did. A player from before these rows answers `home` with an error, and the phone then
reads `continue` from the top level.

An item: `id` (opaque), `type` (`folder` or `video`), `source`, `title`, and when known
`subtitle`, `overview` (a description, cut after 4000 letters), `duration` in seconds, `progress` from 0 to 1, `artwork`.
A library video has the `role` `movie` or `episode` when it is one, because `continue` and
`recent` mix them and a phone shows each under its own tab. An older player leaves it out. `layout` is
`list`, `posters` (2:3) or `videos` (16:9). `next` is a cursor for the following
page or null; only cursors the player gave out are accepted for account feeds.
`missing` is there only when the player had to leave something out of this page that it could
not check, for example collections: a sentence that the phone shows with the list. It can come
with a page without items, and asking again can find everything.
An `artwork` that starts with `/` is read from the player with a
signed request. One that starts with `https://` is a public picture the phone loads itself.

A source that needs a sign-in on the player still has its folder; opening it
gives 503 `unavailable` with a sentence that says what to do on the player.

A library that the server refuses to the account gives the same 503 with a sentence that
says so. It hides nothing of the other libraries: `continue` and `search` list what they
have found there, and answer 503 only when that is nothing. An `id` from a refused library
is 404 `not_found` from then on.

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

## Accounts

A player with the capability `users`, such as an Apple TV, has several Jellyfin accounts, one of them
at a time. That of the household is open to every paired phone. Any other belongs to the phones that
have brought it, and only they are told of it. These requests work over TLS only.

| Request | What it does |
|---|---|
| `GET /v1/users` | `{"server":"https://…","users":[{"id","name","household","current"}],"busy":false}`. `busy`: somebody watches whom this phone may not see |
| `POST /v1/users/approve` `{"code"}` | The household lets this phone in. The phone asks the `server` for a code of Quick Connect and sends the code here, never its secret |
| `POST /v1/users/join` `{}` | `{"code"}`: the player asks for a code of its own. The phone approves it on the server with the account of its owner |
| `POST /v1/users/join/finish` `{}` | After that: `{"user":{"id","name"}}`. 409 `not_approved` while it is not approved, 410 `code_expired` when there is none |
| `POST /v1/users/use` `{"user"}` | 202. The account is open once `users` says `current` |

Jellyfin takes a code for the account that approves it and for no other, so both devices end up with a
sign-in of their own. Neither a password nor a token goes between them.

An account that a phone has opened stays for one film. After its end, a stop, a failure or ten minutes
without a film the player goes back to the household, and so it does with every start. `state` has `user`,
the `id` of the account whose lists the phone gets now, or null. While the account is not one of its own,
a phone gets 503 `unavailable` for lists, pictures and `play`, and `state` names no title.

## Version 1

Plain HTTP. A phone that paired by it before version 2 goes on as it was: the same
routes, the same replies and its own signature. The key is the 32 bytes of SHA-256 of
the text of its token, and the text has eight lines: `okplayer-1`, the player's `id`,
`session`, `at`, `nonce`, the method, the target and the hex SHA-256 of the body. The
player takes this signature only in the clear, and the one of version 2 only over TLS.

It was paired with six digits and got a token of 256 random bits, of which the player
keeps the SHA-256. New pairings by version 1 are refused: 403 `update_needed` with
“Update OK Player Remote on this phone, then pair again.”

Until such a phone pairs again, a listener on the same network can read its traffic.
A device that poses as the player can

- make the phone offer to pair again;
- give the phone a wrong time, for example an hour ahead. The one action the phone signs
  for it can then be used once later, unless the server has restarted since.
