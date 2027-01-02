# 7. Calls

Sound and video go through [LiveKit](https://livekit.io) (an SFU) running next to the Koksha server. The Koksha server does not pass media through itself. It:

- decides who can call in a room (the same policy as for messages);
- issues LiveKit tokens;
- keeps the call state (who is in it) and sends it to the members of the room. By this state clients show an incoming call and "a call is in progress".

A call belongs to a room: a direct chat, a group or a voice channel. There are no calls in Saved messages. A room has at most one call at a time.

## 7.1 Switching on

Calls work if the server has `KOKSHA_LIVEKIT_URL` (the external LiveKit address, `wss://…`), `KOKSHA_LIVEKIT_KEY` and `KOKSHA_LIVEKIT_SECRET`. `GET /api/info` returns `"calls": true`. Without these settings the requests of this section answer `forbidden`.

## 7.2 Call state

```json
{
  "call_id": "c_7Q2M…",
  "room_id": "!abc@example.org",
  "started_by": "alex@example.org",
  "started_at": 1766116800000,
  "members": [
    { "user": "alex@example.org", "device_id": "DEV_7Q2M", "joined_at": 1766116800000 }
  ]
}
```

A participant of a call is a device: a person may join from two devices. Clients keep an account in one voice channel or call at a time: the other devices show it with a button to join, and a device that sees its own account join elsewhere leaves by itself. A call starts when the first device joins and ends when the last one leaves.

## 7.3 Requests

| Request | What it does |
| --- | --- |
| `GET /rooms/{room_id}/call` | `{call}`: the current call or `{"call": null}` |
| `POST /rooms/{room_id}/call/join` | Join (or start a call). → `{call, livekit: {url, room, token}}` |
| `POST /rooms/{room_id}/call/leave` | Leave. The last one to leave ends the call |
| `POST /rooms/{room_id}/call/decline` | `{call_id}`: do not answer. The others get `call_declined` |
| `POST /rooms/{room_id}/call/ping` | The device is still in the call. Sent every 30 s |
| `POST /rooms/{room_id}/call/stream` | How much of the server's channel the stream of this device takes and may take (7.10) |

The right to all of this is the same as to send messages to the room (`RoomAction::Call` in the server's policy). A device that has not sent `ping` for more than 90 s is removed from the call by the server (the app crashed, the network is gone).

## 7.4 LiveKit token

A JWT signed with HS256 with the key `KOKSHA_LIVEKIT_SECRET`, as LiveKit requires:

- `iss` is `KOKSHA_LIVEKIT_KEY`, `sub` is `<address>|<device_id>`, `name` is the address;
- `nbf`, `exp`: the token is valid for 6 hours (LiveKit renews it for the connected);
- `video`: `{room, roomJoin: true, canPublish: true, canSubscribe: true, canPublishData: true}`.

The LiveKit room name is `koksha_` and the first 32 hex digits of the SHA-256 of `room_id`, so one LiveKit can be shared with other programs.

## 7.5 Stream events

| `t` | When |
| --- | --- |
| `call` | `{room_id, call}`: a call started, someone joined or left. `call: null`: the call ended |
| `call_declined` | `{room_id, call_id, user}`: a member of the room declined the call |

Both are stored in the stream like other events, so a device that connects later learns about the current call. Calls survive a restart of the server: it goes on with the same `call_id` and members, and every device again has 90 seconds to send `ping`. Participants stay connected to LiveKit meanwhile. A client that loses LiveKit without having left (the call server was restarted) sends `join` again and connects with the new token.

## 7.6 Encryption of a call

Calls use LiveKit's end-to-end encryption (frames are encrypted on the client, the SFU does not see them). LiveKit does not encrypt AV1, so a client never publishes AV1 in a call. The shared call key (32 random bytes) is made by the first device of the call. Only devices that are in the call now get the key: it is sent as a to-device message over Olm (section 5.2, `to_device`) of type `call_key`:

```json
{ "type": "call_key", "content": { "room_id": "!abc@…", "call_id": "c_…", "key": "<base64url>", "index": 0 } }
```

The key is given out by the "keeper", the device of the call with the smallest `joined_at`:

- a new device joined: the keeper sends it the current key;
- a device left: the keeper makes a new key with the next `index` (0–15 in a circle) and sends it to all who stay. Whoever left cannot decrypt new frames;
- the keeper itself left: the next one by `joined_at` becomes the keeper and changes the key at once.

A client accepts `call_key` only from a device that is in this call now. Devices without the call key do not hear or see the others. The server does not know the keys.

A key can be lost on the way, so participants compare keys over the data channel (7.8):

- **`key`**: "I have no key", one byte without encryption, repeated every 2 seconds until the key comes;
- **`key_check`**: `{"index": 0}` encrypted with the sender's current key, half a second after someone joins or leaves and after a change of the key, and every 5 seconds. Whoever cannot decrypt it, or sees another index, has another key.

In both cases only the keeper among those connected answers: it sends its current key to that device again with `call_key`. LiveKit's own encryption of the data channel must be off, otherwise a device without the key could not send `key`.

The call key is not sent over Megolm: the room session is known to all members of the room, while the key must be known only to those in the call.

## 7.7 Federation

- **The call's server** is the server in `room_id`: the owner of a group, the creator's server for a direct chat. Only it keeps the call state and issues tokens of its LiveKit. Participants from other servers connect to that LiveKit.
- A client always asks its own server (requests 7.3). If the call's server is another one, the home server checks its half of the rights (room membership, blocks) and passes the action at once: `POST /federation/v0/rooms/{room_id}/call/{join|leave|ping|decline|mute|stream}` with the body `{actor, device_id, call_id?}` (`call_id` for `decline`). The answer is `{call, livekit?}`; `livekit` only for `join`. The call's server checks the rights by the same policy.
- The call's server sends the new call state to the members' servers in the federation event `{"t":"call", room_id, call}` (through the queue, 04 §4.2), a refusal in `{"t":"call_declined", room_id, call_id, user}`. The recipient accepts them only from the call's server and only for a room it has a copy of, remembers the state (for `GET /call`) and shows it to its members with the events of 7.5.
- If the call's server is unavailable, the error is `unavailable`. Whether calls are on is decided by the call's server (its `KOKSHA_LIVEKIT_*`), not the participant's home server.
- The call key (7.6) goes between servers as an ordinary `to_device`.

## 7.8 Data channel of a call

Participants exchange messages over the LiveKit data channel (`publishData`, reliable delivery unless said otherwise) with a `topic`. The body is JSON encrypted with XChaCha20-Poly1305 with a subkey, HKDF-SHA256 of the call key (§7.6, info `koksha call data`); after a key change the recipient also tries the previous one. The server and LiveKit do not see the content and take no part in the exchange.

**`draw`: drawings** (`b` is the board: over a screen share, `screen:<address|device>`, the shared one, `board`). Points are fractions of the board, the width of a line and the size of text are thousandths of its width:
- `{t: "stroke", b, s, a?}`: a new drawing or its continuation: `s: {id, tool, c, w, a, from, p, done, lk?, tl?, x?, s?, u?, fd?, r?}`: the tool, ARGB color, width, opacity, the point to continue from, the points, whether it is finished, whether it is locked, a laser trail, in how many ms the drawing disappears after it is finished (`fd`; without it, it stays), text and its style, a picture (an attachment with a key, 03 §3.5) and by how many degrees it is turned around its middle, clockwise (`r`, −180…180). What is being drawn is sent every 40 ms, at most 300 points at once. `a` is the author if the drawing is resent by someone else;
- `{t: "mod", b, s}`: a drawing was moved or changed (any drawing, not only one's own; a long one may come in parts like `s`), `{t: "del", b, id}`, `{t: "clear", b}`, `{t: "bg", b, c, p}`: the background of the board;
- `{t: "perm", b, m: "all"|"none"|"some", who}`: who may draw on the share; accepted only from the person sharing, drawings of the others are not shown;
- `{t: "hello"}`: a newcomer asks for drawings and permissions.

**`rec`: recording:**
- `{t: "hello"}`: a newcomer asks for the state; everyone answers `{t: "state", no_rec, rec, stream?}`: whether they forbid recording (`no_rec` from `prefs.enc`, 03 §3.1.1), whether they are recording the talk and whose share they record (`stream` = `address|device`). `state` is repeated on every change;
- `{t: "ask", id}`: a request to record the talk, `{t: "answer", id, ok}`: the answer. `{t: "ask", id, what: "voice", to: [address|device]}`: the sender records a share and asks each of `to` whether their voice may be in it.

**`ctl`: remote control** (every message has an addressee, `to` = `address|device`):
- `{t: "ask", to, cursor?}`: a viewer of the share asks for control; `cursor: true` means that they can draw the cursor themselves (`c` below); `{t: "grant", to, w, h}`: the person sharing agreed (the size of the source in pixels), `{t: "deny", to, why?}`: refused (`why: "unsupported"`: impossible on their system); `{t: "stop", to}`: either side ends it;
- input is accepted only from the one who was allowed: `{t: "m", i, x, y}` (the cursor, 0…10000 of the source; `i` grows with every input message, so a late one is dropped; sent without guaranteed delivery), `{t: "b", n, d, i, x, y}` (button 0 — left, 1 — right, 2 — middle; `d` — pressed; the cursor is put to `x`, `y` first, because the last `m` may be lost), `{t: "w", n, i, x, y}` (the wheel, clicks, up is positive), `{t: "k", c, d}` (a key, USB HID code);
- `{t: "c", i, x, y, s, own}`: if the viewer sent `cursor: true`, the person sharing takes the cursor out of the picture and tells everyone where it is instead, without guaranteed delivery: `s` is its shape (`none` — hidden, or control has ended), `own` — it was moved by the person sharing and not by the viewer. The one who controls sees their own cursor at once, without waiting for the picture. The same is told, whatever the viewer has said, when the person sharing hides the cursor from their whole system;
- `{t: "set", to, cursor?, kbps?, fps?, size?, keep?, even?}` from the one who controls, right after `grant` and whenever they change their mind: how they want the screen to be sent while they control it. Taken only from them, and every message replaces the one before; what is missing is as usual, what is out of range is brought into it. `cursor` as in `ask`; `kbps` is the highest speed (500…30000) and `fps` the highest number of frames (5…60) instead of what the person sharing has chosen for the stream; `size` is a part of its width and height (0.25…1); `keep: "speed"` keeps the number of frames and not the size when the network or the computer does not keep up; `even: true` sends the frames evenly and not each at once. When control ends, the stream is as it was before;
- `line: true` in `grant`: the person sharing takes the input over a WebRTC connection of its own, past the call (`direct` connections are allowed on their side). The controller, if they are allowed on its side too, sends `{t: "line", to, sdp}` with an offer, the answer comes back in the same form; an offer is taken only from the one who controls. There is one data channel, unordered and without retransmission (`ordered: false`, `maxRetransmits: 0`), and JSON in it:
  - from the controller `{n, movement?, presses?: [[i, message]], ask?}`: `n` is the number of the packet, `movement` the last `m`, `presses` the messages `b`, `w`, `k` that have not been confirmed yet, the oldest first, with numbers `i` from 1 without gaps. Unconfirmed ones are repeated in every packet, at least every 15 ms, so a lost packet holds nothing up. Every 250 ms at least one packet has `ask: true`;
  - from the person sharing `{n, done}` to every packet with `ask: true`: its number and the last press done. A press with a number not greater than that is not made again;
  - no answer for a second: the controller goes back to the messages of the call and tries a new line every 10 seconds. It changes the way only while nothing is pressed. Nothing comes for 1.5 seconds: the person sharing releases everything pressed;
- one person controls at a time; when the share stops or a participant leaves, control ends and pressed keys are released. The keyboard and the mouse do not work in the windows of Koksha itself;
- windows of the system take no input either until the person sharing opens them, at the longest until control ends. `{t: "closed", to, what}`: the input has just not been taken, at most once a second for the same `what`: `commandLine`, `powerShell`, `terminal`, `registry`, `taskManager`, `management`, `run`, or `winKey` (a key combination with Win); an unknown one is ignored. `{t: "open", to, what}`: the one who controls asks for it; `{t: "opened", to, what, on}`: the answer. Older clients do not know these messages: their input is just not taken.

**`watch`: viewers of a stream.** `{t: "watch", of: address|device, on}`: the sender started (`on: true`) or stopped watching the stream of `of`, or listening to it. Clients of the one sharing and of those who watch the same stream play a sound, and everyone counts the viewers. Whoever joins sends `{t: "hello", of: [address|device, …]}` with what they watch already (usually nothing), and the others who watch something answer `{t: "state", of: […]}` with all they watch now; neither makes a sound. LiveKit does not tell participants who is subscribed to whom.

**`flow`: the speed of a stream.** The connection of the one sharing sees only the way to LiveKit; the way from LiveKit to a viewer is known to the viewer alone:
- `{t: "tight", to: address|device, kbps}`: for a second now the stream of `to` does not get through to the sender (packets are lost for good or wait on the way), only `kbps` kbit/s come. Sent every second while it lasts, without guaranteed delivery. The one sharing sends less for a while, but not less than a fifth of the chosen speed, and then grows back by itself;
- `{t: "state", why}`: the one sharing tells everyone why their stream is worse than chosen: `sharer` (their own network), `computer` (it does not keep up), `viewer` (one of the viewers has a slow network), `server` (the channel of the call server is shared with other streams, 7.10), `null` (everything is well). Repeated every 5 seconds while it lasts. An unknown reason counts as `null`;
- `{t: "way", to?: address|device, why, of, room?, ping?, loss?}`: what the one sharing knows about a way of the stream that is worse than chosen: with `to` the direct way to this viewer (sent only to them), without it the way to LiveKit (sent to all). `why`: `bandwidth` or `cpu`; `of`: the chosen speed, `room`: what fits there, kbit/s; `ping` in ms, `loss` in percent. Repeated every 5 seconds while it lasts. A viewer whose direct way has room for less than 0.4 of `of` for 10 seconds takes the stream from LiveKit until the next one.

**`lag`: where the delay comes from.** Whoever looks at the delay of a stream or controls it asks its sharer 4 times a second, without guaranteed delivery:
- `{t: "ping", to: address|device, n}`: `n` is a number of the sender's choice;
- `{t: "pong", to, n, enc?, queue?, net?, do?}`: the answer at once, with the same `n` and what the sharer knows about its side, in ms: `enc` (encoding of a frame), `queue` (a packet of the stream waits to be sent), `net` (half of the round trip to LiveKit), `do` (the input of this controller waits and is being done; only for the one who controls). What is not known is left out.

Half of the time between the two is how long input takes, together with the work of both clients; how long frames are in the network is known from WebRTC. A client that does not know the topic does not answer, and nothing is shown for its side.

**`direct`: a stream past LiveKit.** The one sharing may send the picture and the sound of the stream straight to each viewer over a separate WebRTC connection. Voices, cameras and data stay on LiveKit, and the stream is published there too: whoever fails to connect directly watches it from there, and LiveKit does not take a picture that nobody asks it for. The codecs of the two ways may differ: AV1 goes only directly (7.6).
- `{t: "way", on}`: the one sharing tells everyone whether their stream can be watched directly; sent when the stream starts or the choice changes, and to whoever says `{t: "hello"}` (a newcomer);
- `{t: "ask", s}` to the one sharing: a viewer wants the stream directly; `s` is a random id of this connection, and all the messages below carry it. The one sharing answers `{t: "offer", s, sdp}`, the viewer `{t: "answer", s, sdp}`, and both send `{t: "ice", s, c, m, i}` (a candidate, `sdpMid`, `sdpMLineIndex`);
- `{t: "show", s, on}`: the viewer does not see the picture now (the window is hidden) or sees it again; without it only the sound is sent;
- `{t: "bye", s}`: either side has closed the connection;
- messages with an addressee (`to`) go over this connection too while there is one, so remote control does not wait for the call server. The one sharing opens two data channels: `sure` (in order, delivered for certain) and `fast` (unordered, not repeated) for what is sent without guaranteed delivery. A message is the length of the topic (one byte), the topic (UTF-8) and the same sealed bytes that LiveKit would carry. Right after opening, each side sends a message with an empty topic in `sure`; until it comes from the other side, and whenever there is no connection, messages go through LiveKit. `direct` itself always does;
- a viewer that is not connected in 3 seconds, or loses the connection, subscribes in LiveKit and may try again later.

The media is encrypted between the two devices (DTLS-SRTP). The fingerprints go in `sdp`, which only those with the call key can read or make, so neither server can get in between. STUN servers are the ones from `/api/info`; there is no TURN. The participants of a direct connection learn each other's IP address, so a client asks before that in rooms with people who may not know each other.

**`direct_voice`: voices past LiveKit, prepared and not used yet.** In a call of a direct chat the voice may go the same way: over WebRTC connections past the call server, with the messages of `direct` (`way`, `ask`, `offer`, `answer`, `ice`, `bye`) in a topic of their own. Each of the two sends its microphone and asks for the other one, so there are two connections, one for each direction. They carry only sound and have no data channels.
- The microphone is published in LiveKit as well. The other side stays subscribed until the direct connection is up, and subscribes again when it is lost, so a call begins without waiting and goes on where no direct connection is possible.
- Who is in the call, whether a microphone is muted, the camera and data still go through LiveKit.
- A client that does not know the topic never asks, and hears the voice from LiveKit.
- Before this is turned on: a lost connection is noticed only after a few seconds, and the voice is silent until then; the picture of the camera may run ahead of or behind the voice, because they come by different ways; and people must be told that they learn each other's IP address in a call, not only when watching a stream.

Rules of recording (respected by clients, the server cannot check them): while someone with `no_rec` is in the call, nobody records, and a started recording stops; consent is not needed in a direct chat and for administrators and owners of a group or a space; otherwise recording starts when all participants answered `ok: true` (wait for 30 s). A screen share is recorded without asking unless the person sharing forbids recording; the voice of a participant is added only after their `ok: true`. Participants see who records what.

## 7.9 Call record and a participant's microphone

When the last participant leaves a call in a direct chat or a group, the call's server adds the event `call.log` `{call_id, by, started_at, duration, users}` to the room: `by` is who called, `duration` is how long two or more people talked (ms), `users` is who was there. `duration: 0` and only the caller in `users` is a missed call: it counts as unread for the others. A client cannot send such an event.

`POST /rooms/{room_id}/call/mute` `{user, on}`: an administrator of a group or a space mutes a participant with a lower role (between servers it is the action `mute` with the same body in the field `mute`). The mark is `muted: true` in the call state and lasts until the end of the call, even if the person joins again. A client with `muted` sends no sound, and the others MUST NOT play its sound.

## 7.10 The channel of the call server

Every viewer of a stream takes as much of the channel of the call server as the stream itself: ten viewers of 8 Mbit/s take 80 Mbit/s. When the channel is full, voices break up too, so streams share it in advance. The size of the channel is `KOKSHA_CALL_MBIT` (100 by default, 0: no limit).

`POST /rooms/{room_id}/call/stream` `{kbps}`: the stream of this device would take so much at the chosen quality, that is its speed times the number of viewers who get it from LiveKit (not directly, 7.8). The answer is `{kbps}`: how much it may take; without `kbps` there is no limit. The device sends the picture no faster than this divided by the number of such viewers.

- It is sent when the number changes and is repeated every 10 seconds, as other streams come and go; `{kbps: 0}` when there is nobody to send to. A stream not repeated for 35 seconds or whose device left the call is not counted.
- 85% of the channel goes to streams, the rest is for voices, cameras, files and messages. Streams of all calls of the server are counted together. A stream that needs less than an equal part gets everything it needs, the others share the rest equally.
- Between servers it is the action `stream` with the same body in the field `stream`, and the answer comes in the field `stream`. A server that does not know the request sets no limit.
