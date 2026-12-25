# 4. Federation (server ↔ server)

All paths start with `/federation/v0`. Every request is signed (4.1), except the public `/keys`, `/peers` and `/directory` (section 2). Errors have the common format (06); if a third server is needed and does not answer, a server returns `unavailable` to its client.

## 4.1 Request signatures

Headers:

```
Koksha-Origin: a.example
Koksha-Destination: b.example
Koksha-Date: 1766116800000
Koksha-Key: ed25519:<base64url of the public key>
Koksha-Signature: <base64url>
```

The signed string (fields joined by `\n`):

```
<METHOD>
<path?query>
<origin>
<destination>
<date>
<base64url(SHA-256(body))>
```

The recipient:
1. Checks that `destination` is itself and that `date` differs from its time by at most 5 minutes.
2. Takes the keys of `origin` (`/federation/v0/keys` through `.well-known`, cached) and checks that `Koksha-Key` is among the valid ones.
3. Verifies the signature. A repeat of the same signature within 10 minutes is rejected.
4. Applies its policy: lists of blocked and allowed servers, limits per sending server.

## 4.2 Delivering events

`PUT /federation/v0/send/{txn_id}`:

```json
{
  "events": [ …events, section 4.4… ],
  "ephemeral": [ {"t":"typing", "room_id": "!…", "user": "alice@a.example", "on": true} ],
  "to_device": [ { "sender": "alice@a.example", "sender_device": "DEV_1",
                   "messages": { "bob@b.example": { "DEV_7": { …Olm… }, "*": { … } } } } ]
}
→ 200 { "results": { "$…@a.example": "ok", "$…@a.example": { "code": "forbidden", "message": "…" } } }
```

- Empty arrays may be omitted.
- `to_device` are messages to devices of the recipient's users. The recipient checks that `sender` belongs to the sending server and shares a room with the addressee (the same rule as for its own users). Refusals of `to_device` are not in `results`: such messages are not resent one by one.
- The sender names a transaction by the content of its queue, so a retry after a break comes with the same `txn_id`. The recipient remembers answers for 7 days.
- A repeat with the same `(origin, txn_id)` returns the previous answer, so delivery can be retried safely.
- The sender keeps **a queue per receiving server**: retries in 30 s, 1, 2, 4… minutes, but at least once an hour. Events stay in the queue until the server is back.
- Ephemeral items (`typing`, `presence`, `profile`) leave at once in a separate transaction, without a queue, and are not retried; the answer to such a transaction is not stored. The recipient shows `typing` to its members of the room if `user` belongs to the sending server and is in the room.
  - `{"t":"presence", "presence": {…}, "to": [address]}`: how the recipient's users in `to` see `presence.user` of the sending server (the sender has computed the visibility, 03 §3.8); the recipient passes it only to those of `to` who know the person.
  - `{"t":"profile", "user": address, "to": [address]}`: `user` of the sending server changed their profile; the same rules. A client that missed the message rereads profiles when it starts.

## 4.3 Requests

| Request | What it returns |
| --- | --- |
| `GET /hello` | A signed greeting: both servers now know each other; the answer is the same as of `/peers`, with `offers` (§4.8) |
| `GET /users/{address}/profile` | Signed profile (1.5) |
| `GET /users/search?q=&requester=` | Users who allowed search by name (`requester` is who searches; those who blocked them are not found) |
| `POST /keys/query` | Device keys of own users (as in 3.6) |
| `POST /presence` | `{viewer, users}` → `{presence: [...]}`: how `viewer` (of the sending server) sees own users (03 §3.8) |
| `POST /keys/claim` | One-time keys: the body is as in 3.6 plus `requester` (an address of the sending server); those who blocked them give no keys |
| `GET /files/{id}` | A file uploaded to this server (`id` cannot be guessed, so the signature is enough) |
| `GET /telegram/stickers/{name}`, `GET /telegram/files/{file_id}` | Telegram sticker packs for servers that cannot fetch them (as in 03 §3.4.3), if this server offers it (`KOKSHA_TELEGRAM_SHARE`). The request does not tell which user asks |
| `GET /extensions` | Extensions published on this server, also withdrawn ones (03 §3.13). The recipient keeps only those whose owner lives on this server |
| `GET /extensions/{owner}/{name}/source`, `PUT /extensions/{owner}/{name}` | The file of an extension; a new version from a helper who lives on the sending server |
| `PUT /mirror/{username}`, `DELETE /mirror/{username}` | Account copy on a backup server (09 §9.3) |
| `POST /rooms/{room_id}/call/{action}` | An action with a call (07 §7.7) |

## 4.4 Contact requests and direct chats

Federation events in `events` are told apart by the field `t`:

| `t` | Fields | Meaning |
| --- | --- | --- |
| `contact_request` | `id, from, to, note?, code?` | A contact request from `from` (sending server) to `to` |
| `contact_accept` | `from, to` | `from` accepted the request of `to` (or answered with a counter-request) |
| `contact_decline` | `from, to` | `from` declined the request of `to` or withdrew their own |
| `room` | `event` | A room event (3.4) accepted by the sender's server |
| `read` | `room_id, user, event_id` | `user` read the room up to `event_id` (each server has its own `seq`) |
| `call`, `call_declined` | | Call state (07 §7.7) |
| `room_deleted` | `room_id, by` | The room no longer exists (§4.5.2) |
| `deleted` | `user`, `erase` | An account of the sending server is deleted, with `erase` together with its messages, see [09-migration.md](09-migration.md) §9.5 |
| `moved` | `record` | A person moved: a signed move record, see [09-migration.md](09-migration.md) §9.4 |

Contacts:
1. `a.example` stores the outgoing request `alice@a.example → bob@b.example` and sends `contact_request`.
2. `b.example` checks blocks (a request to someone who blocked the sender silently disappears) and shows the request to Bob. If Bob already has a counter-request or Alice in contacts, `contact_accept` goes back at once.
3. Bob accepts: he has Alice in contacts, Alice's server gets `contact_accept` and adds Bob only if her request to him really existed.
4. Declining and withdrawing is `contact_decline`, the request disappears on both servers.

A `contact_request` with `code` (the recipient's personal invite) is accepted at once: the answer is `contact_accept`.

Direct chats:
1. A chat is created by whoever writes first; `room_id` is issued by their server. First, synchronously, `PUT /federation/v0/dm {room_id, creator, peer}` → `{room_id}`: the other person's server checks its own `can_chat` rule (blocks, contacts) and creates its copy. If it already has a chat of these two, it returns its `room_id` and the creator makes a copy with that id. If the other server is unavailable, the chat is not created (`unavailable`).
2. Both servers keep a full copy. A user's message is accepted by **their** home server, which assigns `seq` in its copy and sends a `room` event to the other server; that one checks that the sender belongs to the source server and is a member of the room, that `event_id` was issued by that server, its own `can_chat` rule for messages, and for `edit`/`redact` that the target belongs to the sender, and adds the event to its copy with its own `seq`. The display order is by `origin_ts`, and by `event_id` if equal.
3. Each server checks its half of the rule: the sender's, that its user has blocked nobody and has the other person in contacts; the recipient's, the same for its user.
4. If one of the servers is down, the other collects events in the queue (4.2); the conversation goes on on the available side.
5. Typing is ephemeral (4.2), calls are in 07 §7.7, files go through the home server (03 §3.5).

## 4.5 Groups

- A group is owned by the server in `room_id` (the creator's server). Only it adds events to the history, assigns `seq` and changes the state (members, roles, name, avatar).
- An action of a user from another server is passed to the owner by their server at once (not through the queue): `PUT /federation/v0/rooms/{room_id}/op/{txn_id}` with the body `{actor, op, …}`, where `op` is `send {type, content}`, `invite {user}`, `remove {user}`, `set_role {user, role}` or `patch {name?, avatar?, …}`. The owner checks the rights by its policy, performs the action and answers `{event_id?}`. A repeat with the same `txn_id` returns the same answer.
- The owner sends every event of the group to the servers of all members with `send`. A copy accepts group events only from the owner and applies the state from them (`member`, `room.name`, `room.avatar`, deletion).
- An invite: the owner calls `PUT /federation/v0/rooms/{room_id}/invite` with `{inviter, invitee, state}`; the invited person's server checks its half of `can_chat` (blocks, contacts), creates a copy of the room from `state` and answers. The copy sees the history from the moment of joining.
- If the owner is unavailable, an action of a member from another server gets the error `unavailable`; the history stays available from the copies.
- Passing the ownership to another server will come as a separate change of the specification.

### 4.5.1 Spaces with channels

- A `space` and its channels are run by the server in the space's `room_id` by the rules of groups (§4.5): actions of members from other servers go to the owner through `op`. Additional `op`s: `create_channel {name, voice, private, members}` (answers `{room_id}`) and `invite_code {renew}` (answers `{code}`).
- Joining by an invite: the user's server remembers that it expects a join (for 60 s) and calls `POST /federation/v0/spaces/join` `{user, space, code}` at the owner. The owner checks the code and sends ordinary invites (`invite`) to the `space` and the open channels.
- An invite to a copy of a `space` is accepted without `can_chat` if the user has just asked to join; to a copy of a channel, if it comes from the owner of the space and the user is already a member of the copy of that `space`. The channel properties (`channel`) come in `state` and in `channel` events.

### 4.5.2 Deletion and management

- `{"t":"room_deleted", room_id, by}`: the room no longer exists. A group, a space and a channel are deleted by their owner (the server in `room_id`), a direct chat by the server of either person on behalf of its user (`by`).
- More `op`s: `invite_right`, `channels_right`, `propose`, `answer_proposal`, `access`, `delete` (03 §3.3, §3.9).

## 4.6 Knowing other servers

- A server starts with the domains in `KOKSHA_SEEDS`, and with its relay if it has one. Once an hour it greets (`GET /hello`) every server it knows (an exchange within the last 30 days) and up to 30 new ones heard of from them. An administrator can add a server by its domain in the panel (03 §3.12).
- From `.well-known` of a greeted server its `offers` (02 §2.1) are remembered: who keeps account copies and who fetches Telegram packs.
- A server that did not answer the greeting is greeted again as soon as its help is needed (a Telegram pack), not only in the next round.
- A server that does not answer is remembered as down since the first failure; this shows how reliable it is when a backup server is chosen (09 §9.3.1).

## 4.7 Safety and load

- A server accepts a room event only from the owner of the room (groups) or from the sender's server (direct chats), and only if `sender` belongs to the source server.
- Requests of one server and of one address are limited, and so is the number of servers seen for the first time ([06-conventions.md](06-conventions.md) §6.6).
- An administrator can block a server or switch to the "only allowed" mode.

## 4.8 Trusted servers

The owner of several servers lists the others in `KOKSHA_TRUSTED` on each of them (domains, comma-separated; also in the panel). Trust is not mutual by itself and gives nothing to the users of the other server; conversations stay encrypted. For a trusted server:

- the limits on requests and bytes of one server do not apply (the limits for one address do);
- the "only allowed" mode lets it through; a block (`KOKSHA_FEDERATION_DENY`) is stronger than trust;
- it is greeted every hour even if it has been silent for months;
- it is the first choice when backup servers are given out (09 §9.3.1);
- account copies are kept and Telegram packs are fetched for it even if this is off for the rest. The answer to `GET /hello` has `offers`: what the server does for the one that greeted it.
