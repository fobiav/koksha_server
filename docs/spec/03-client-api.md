# 3. Client ↔ server API

All paths start with `/api/v0`. Authorization is the header `Authorization: Bearer <token>`, except where marked "no authorization". Bodies are JSON, errors follow [06-conventions.md](06-conventions.md).

`GET /api/info` (without a version in the path) tells what works at the address: the name, versions, whether registration is open, calls, limits.

## 3.1 Account

| Request | What it does |
| --- | --- |
| `POST /auth/prelogin` (no authorization) | `{username}` → `{salt, kdf}`. For an unknown name the server returns a deterministic fake salt (`HMAC(server_secret, username)`), so nobody can find out by trying who is registered |
| `POST /auth/register` (no authorization) | Creates an account, see below |
| `POST /auth/login` (no authorization) | `{username, auth_secret, device}` → `{token, user, key_backup, profile}`. Attempts are limited ([06-conventions.md](06-conventions.md) §6.6), then `429` with `Retry-After` |
| `POST /auth/logout` | Ends the current session |
| `GET /auth/sessions`, `DELETE /auth/sessions/{id}` | List of sessions (devices), signing out another device |
| `POST /account/delete` | `{auth_secret, erase_messages?}`: delete the account for good ([09-migration.md](09-migration.md) §9.5) |
| `PUT /account/password` | `{auth_secret, new_salt, new_kdf, new_auth_secret, key_backup}`: a new password and a re-encrypted key copy in one request; other sessions end |
| `PUT /account/recovery`, `POST /auth/recover/begin`, `POST /auth/recover` | Recovery phrase, see [09-migration.md](09-migration.md) §9.1 |
| `GET /account/backup`, `PUT /account/backup` | Copy of account data, §9.2 |

Registration:

```json
POST /api/v0/auth/register
{
  "username": "alex",
  "invite": "abc123",                       // if registration = invite
  "salt": "<base64url, 16 bytes, made by the client>",
  "kdf": { "alg": "argon2id", "m": 65536, "t": 3, "p": 1 },
  "auth_secret": "<base64url>",
  "key_backup": { "nonce": "…", "ciphertext": "…" },
  "profile": { …signed profile, section 1.5… },
  "device": { "device_id": "DEV_7Q2M", "name": "Windows" }
}
→ 200 { "token": "…", "user": "alex@example.org" }
```

Errors: `conflict`: the name is taken; `forbidden`: registration is closed or the invite is wrong; `bad_request`: the name breaks the rules (section 1.2), the profile is not signed or does not match.

### 3.1.1 Client preferences in `prefs.enc`

`enc` is base64 of XChaCha20-Poly1305 (the key is HKDF-SHA256 of the identity key seed, salt `koksha prefs`, info `enc`: it does not change with the password or a move) over the JSON
`{pinned: [room_id], muted: {room_id: until_ms | 0}, unread: [room_id], aliases: {address: name}, notes: {address: text}, stickers: [pack reference + own], no_rec: true?, dismissed: [event_id]?, mentions_quiet: [room_id]?, group_mentions_quiet: [room_id]?, reports_solved: [event_id]?, reports_state: {event_id: "waiting" | "working" | "checking" | "postponed"}?}` (packs: §3.4.3; `no_rec` forbids recording calls with me, 07 §7.8; `dismissed` — messages deleted only for me, the latest 1500; `mentions_quiet`, `group_mentions_quiet` — rooms where mentions of me, or calls to everybody, do not notify; `reports_*` — states of the reports I have got, without a record a report is waiting).
The order of `pinned` is the order of pinning. `muted` with `0` means forever. The client keeps unknown fields as they are.

### 3.1.2 First and last name, administrators, personal invite

- `prefs.first_name`, `prefs.last_name` are open fields: by them (ignoring case, in any order) `GET /users/search` finds a person if `discoverable` is on; they are not shown to others.
- `GET /me` → `admin: true` for administrators of the server (`KOKSHA_ADMINS`, otherwise the first registered user). Their requests are in §3.12.
- `GET /account/invite` → `{code, right}`: the personal invite (created on the first request), `POST` replaces the code. With `right` = `many` one can register with this code (`invite`) and is then in the inviter's contacts at once; whoever has an account already (also on another server) puts it in a contact request. The link: `https://<server>/join#invite=<code>&from=<address>`.
- `right` says how the user may bring new people: `many` (anyone in the `open` mode), `once` (only with one-time codes) or `none`. In the `invite` mode administrators and those who came with an administrator's code get `once`; those who came with a code of an ordinary user get `none`. The server's own code (`KOKSHA_INVITE_CODE`) registers only the first account. An administrator can change it (§3.12).
- One-time codes: `GET /account/invites` → `{invites: [{code, created_at}]}` (unused ones), `POST` → `{code, created_at}` (at most 20 unused, more is a `conflict`; `forbidden` with `right` = `none`), `DELETE /account/invites/{code}` withdraws one. A code is spent by the first registration or contact request with it; the link is the same as for the personal invite.

## 3.2 Users and contacts

| Request | What it does |
| --- | --- |
| `GET /me` | Own profile, preferences (`prefs`), devices |
| `PUT /me/profile` | A new signed profile |
| `PUT /me/prefs` | Preferences synchronized between devices (a JSON object up to 256 KB). The server reads only `discoverable`, `status`, `show_online`, `show_online_allow` and `receipts` (§3.8); the client keeps the rest encrypted in `enc` (pinned and muted chats, aliases, notes: §3.1.1). All devices get `prefs` in the stream |
| `GET /users/{address}` | Signed profile. A foreign address is requested over federation and cached |
| `GET /users/search?q=` | Search → `{users: [profile]}`. An exact address always; by the beginning of the username or a part of the display name on the own and known servers, if the person allowed it (`prefs.discoverable: true`). Those who blocked you are not found |
| `GET /contacts` | `{contacts, incoming, outgoing, blocked}`: contacts, incoming and outgoing requests, blocked addresses |
| `POST /contacts/requests` | `{to, note?, code?}` → `{outcome: "pending"\|"accepted"}`. If there is a counter-request already or the recipient has you in contacts, `accepted` at once. A request to someone who blocked you silently does not arrive. At most 30 per hour. `note` is up to 250 characters; `code` is the recipient's personal invite (§3.1.2): mutual contacts at once |
| `POST /contacts/requests/{id}/accept`, `…/decline` | Accept an incoming one; `decline` declines an incoming one or withdraws one's own |
| `DELETE /contacts/{address}` | Remove from one's contacts (you stay in theirs) |
| `PUT /blocks/{address}`, `DELETE /blocks/{address}` | Block: writing is forbidden in both directions, an incoming request is removed |

The right to write directly, create a direct chat and add to a group (`can_chat`) is checked by the **recipient's** server: neither has blocked the other, and they are mutual contacts, or share a group, or the recipient has already written in this chat. Otherwise only a contact request is possible.

### 3.2.1 Reports about errors and suggestions

`GET /me` → `reports_to`: the address of the person who gets reports from the app (`KOKSHA_REPORTS_TO`); absent if nobody is named, a report can then only be saved to a file. Anyone who has not been blocked may create a direct chat with this person and write to them, without a contact request. Each server checks its own setting, so a person on another server gets reports only if their own server names them too.

A report is an ordinary encrypted message in that direct chat with the field `report: {kind, version, system, minutes?}`: `kind` is `bug` or `idea`, `version` and `system` are those of the app, `body` is the description. The journal of the last `minutes` is in `attachments` as `text/plain`; it has no message texts, and addresses in it are hidden. An `idea` has no journal. The client shows the person all of it before sending.

When another person is named in `KOKSHA_REPORTS_TO`, the one who got reports before can hand theirs over: each goes to the new person as such a message, with `report.passed: {from, name, ts, state}` — the address and the name of the author, when it was sent, and its state (`waiting`, `working`, `checking`, `postponed` or `solved`). This is what the one who hands over says; the client shows who that was.

## 3.3 Rooms

| Request | What it does |
| --- | --- |
| `GET /rooms` | `{rooms: [{room_id, kind, name?, avatar?, peer?, my_role, member_count, last_event?, read_seq, unread, others_read_seq}]}` by last activity. `others_read_seq` is the largest public read mark of other members (check marks, §3.8). Pinned chats are kept by the client in `prefs` |
| `POST /rooms` | `{kind: "dm"\|"group"\|"saved", members?, name?}` → the room (as in `GET /rooms`). A direct chat with the same person and Saved messages are not duplicated. A group needs a `name`; members are added at once if `can_chat` holds for each |
| `GET /rooms/{room_id}` | State: name, avatar, members (including those who left) and roles. `not_found` for a non-member |
| `PATCH /rooms/{room_id}` | `{name?, avatar?}`: groups only, administrators and above |
| `PUT /rooms/{room_id}/members/{address}` | Add to a group (any member, with `can_chat` for the person; `join` at once). `DELETE` removes (only someone with a lower role, administrators and above) or, with one's own address, leaves. A leaving owner passes the role to the most senior of the rest |
| `PUT /rooms/{room_id}/members/{address}/role` | `{role: "owner"\|"admin"\|"member"}`: only the owner; having passed `owner`, they become `admin` |
| `POST /rooms/{room_id}/read` | `{event_id}`: the "read up to" mark (only forward), members get `read`; a hidden one (§3.8) goes only to one's own devices |
| `GET /rooms/{room_id}/pins` | `{events: [event]}`: pinned messages, recently pinned first (§3.4.4) |
| `GET /rooms/{room_id}/receipts` | `{receipts: [{user, seq}]}`: public read marks of members |
| `GET /rooms/{room_id}/events/{event_id}/readers` | `{readers: [{user, at?}]}`: who (with public marks, except the author) read the message and when; `at` is remembered for 30 days |
| `POST /rooms/{room_id}/delete` | `{scope: "me"\|"all", auth_secret?}`. `me` is for direct chats: your history starts anew and the chat returns with the first new event. `all` deletes the room completely: a direct chat by either side, a group or a space by the owner, a channel by an administrator; except for channels it needs `auth_secret` (the password). Members get `room_removed` with `by` |

## 3.4 Events (messages and everything that changes a room)

```json
{
  "event_id": "$01JF8Z4M…@example.org",
  "room_id": "!01JF8Z3K…@example.org",
  "sender": "alex@example.org",
  "type": "message",
  "content": { … },
  "origin_ts": 1766116800000,
  "seq": 1042
}
```

- `seq` is the number in the room, assigned by the owning server (in a direct chat, by each server for its own copy).
- `redacted: true`: the event is deleted, `content` is empty.
- Event types of version 0:

| `type` | `content` |
| --- | --- |
| `message` | Encrypted content `{algorithm, ciphertext, session_id, sender_device}` (see [05-e2ee.md](05-e2ee.md)). Decrypted: `{body, format?, reply_to?, quote?, forwarded?, attachments?}` (§3.4.1) |
| `edit` | `{target, new_content}` (the new content is encrypted too) |
| `redact` | `{target}`: deletion; the server erases the content of the target |
| `pin` | `{target, on}`: pin or unpin a message (§3.4.4) |
| `reaction` | `{target, key}` (an emoji, open so that the server can count) |
| `member` | `{user, membership: "invite"\|"join"\|"leave"\|"kick", role?, by}` (`role` when the role changes) |
| `room.name`, `room.avatar` | `{name}`, `{avatar}` |
| `call.log` | Outcome of a call, added by the call's server (07 §7.9) |
| `proposal` | `{user, open, accepted?}`: a proposal to add a person to a space (§3.9), added by the server |
| `encryption` | `{algorithm, rotation_period_ms, rotation_period_msgs}`: the first event of every encrypted room |

A client MUST show an unknown type as an "unsupported event" and not crash.

### 3.4.1 Message content

The server does not see the content; the fields below are an agreement between clients.

- `body`: the text.
- `format`: `"markup"` means `body` has markup. Without the field it is plain text and markup characters are shown as they are. Markup is pairs of equal markers, a marker is not nested into itself: `**bold**`, `*italic*`, `__underlined__`, `~~strikethrough~~`, `` `code` ``, `||spoiler||` (hidden until clicked, replaced with `▒▒▒` in notifications and previews). A marker without a pair is ordinary text.
- `reply_to`: `event_id` of the message in this room being answered.
- `quote`: only with `reply_to`: the quoted part of that message (up to 1024 characters). The client shows it instead of the beginning of the message.
- `mentions`: `[{text, user} | {text, group}]`, up to 50: `text` is what is written in `body` with the "@" (up to 200 bytes), `user` is the address of the person, `group` is `online` (those who are online at this moment), `here` (those who see this channel) or `everyone`. The device of the recipient decides whether the message calls them; such a message notifies in a muted room too, unless it is turned off there (§3.1.1).
- `forwarded`: `{from, ts}` for a forwarded message: `from` is the address of the original author (empty if hidden), `ts` is the time of the original (ms). `body`, `format` and `attachments` are forwarded as they are (the file key is already inside the encrypted content; the recipient downloads a file of another server through their own).
- `attachments`: `[{uri, name, mime, size, key, sha256}]`.
- `ext`: the name of the extension that has sent this message in the person's name (3.13). Shown as "via …"; such messages are not given to extensions.
- `report`: a report about an error or a suggestion (§3.2.1).
- `spoiler: true`: attachments under a spoiler: pictures and videos are blurred until clicked.

A client MUST skip unknown fields.

| Request | What it does |
| --- | --- |
| `PUT /rooms/{room_id}/send/{txn_id}` | `{type, content}` → `{event_id}`. A repeat with the same `txn_id` (within a day) returns the same `event_id`. `member` and `room.*` cannot be sent this way. `edit` only for one's own message; `redact` for one's own, in a group for any by administrators and above; the `key` of a `reaction` is up to 64 characters. An event is up to 64 KB, at most 60 per 10 s |
| `GET /rooms/{room_id}/events?before=<seq>&limit=50` | `{events, next_before}`: history by descending `seq` |

### 3.4.2 Scheduled, silent and disappearing messages

- **Silent**: the field `silent: true` inside the encrypted content. The server does not know about it; the recipient's client shows no notification.
- **Scheduled**: the server keeps the event and sends it on behalf of the author at `send_at` (within 10 s). The content is already encrypted by the client with the room session; if the session has changed by then, recipients still decrypt it while they have the old key (room key backup, §3.6). At most 100 waiting per person, `send_at` is not sooner than in 5 s and not later than in a year. If the room is no longer available to the author (left, blocked), the message is silently dropped; if the owning server does not answer, it is retried later.
- **Disappearing** (direct chats only): the open field `ttl` (seconds, 1…86399) in the content of `message` next to the ciphertext. When the recipient first opens the message, their client calls `viewed`; after `ttl` the recipient's server itself sends `redact` `{target, reason: "expired"}` on the recipient's behalf. Any member of the room may `redact` a disappearing message (also when imported over federation). Clients MUST NOT forward disappearing messages and show "Disappearing message" in previews and quotes.

| Request | What it does |
| --- | --- |
| `PUT /rooms/{room_id}/schedule/{txn_id}` | `{type: "message", content, send_at}` → `ScheduledMessage` (`id`, `room_id`, `type`, `content`, `send_at`, `created_at`). A repeat with the same `txn_id` returns the same one |
| `GET /scheduled` | `{scheduled: [...]}`: one's own waiting messages by `send_at` |
| `DELETE /scheduled/{id}` | cancels one's own scheduled message |
| `POST /rooms/{room_id}/events/{event_id}/viewed` | only for the recipient of a disappearing message in a direct chat → `{expires_at}` (ms). A repeat returns the term already set |

### 3.4.3 Stickers and links

The server knows nothing about stickers: everything is in encrypted files (§3.5) and in message content.

- **A pack** is an encrypted file with the JSON `{v: 1, name, stickers: [{id, emoji?, file: {uri, name, mime, size, key, sha256}}]}`. Pictures are separate encrypted files: PNG, WebP, GIF, gzipped Lottie (`application/x-tgsticker`) or a silent WebM clip (`video/webm`), up to 512 KB, up to 120 in a pack.
- **A pack reference** is `{uri, key, sha256, name}`. Whoever knows the reference can download and decrypt the pack. A pack never changes: an edit is a new file and a new reference; others keep the previous version until they add the new one.
- **A sticker message** is `{body: "", sticker: {pack: <reference>, id, emoji?}, attachments: [file]}`. The picture is in `attachments` too, for clients that do not know stickers. The recipient can add the pack by `pack`. Previews and notifications show `emoji` or "Sticker".
- **Own and added packs** are in `prefs.enc`, field `stickers: [{uri, key, sha256, name, own}]`, in the order of the panel; `own: true` means the pack can be edited.
- **YouTube links** in text are shown by the client as a card with a preview; the server does not take part.
- **Telegram packs.** `GET /telegram/stickers/{name}` → `{name, title, stickers: [{file_id, unique_id, emoji, kind: "image"\|"animated"\|"video"}]}`, `GET /telegram/files/{file_id}` → the bytes. The client builds its own pack from them; video stickers stay the original `video/webm`. In the pack file it keeps `telegram: {set, title, seen: [unique_id]}` and `telegram: unique_id` at every sticker, and once a day asks for the set again: new stickers are added, those gone from the set are removed, those the person removed do not come back. It works (`telegram: true` in `/api/info`) if the server has a bot (`KOKSHA_TELEGRAM_TOKEN`) or knows a server that fetches packs for others (`offers.telegram`, 04 §4.6). `KOKSHA_TELEGRAM_PROXY` is for servers that cannot reach Telegram directly.

### 3.4.4 Pinned messages

`pin {target, on}` pins (`on: true`) or unpins (`false`) a message of the room; it is sent as an ordinary event. In a direct chat, Saved messages and a group any member can do it, in a channel administrators and above. Only a `message` that is not disappearing can be pinned; up to 50 per room. A deleted message is unpinned by itself. The list is `GET /rooms/{room_id}/pins`; the client reloads it on a `pin` event.

## 3.5 Files

| Request | What it does |
| --- | --- |
| `POST /files` | The body is the bytes of the file (already encrypted by the client) → `{uri: "koksha-file://<domain>/<id>", size}`, `id` is the SHA-256 of the ciphertext (64 hex digits). At most `KOKSHA_FILE_MAX_MB` (100 MB by default) and 120 uploads per hour |
| `GET /files` | Own uploads → `{files: [{uri, size, created_at}], used, quota?}`, newest first. `quota` is how many bytes one person can upload (`KOKSHA_FILE_QUOTA_MB`), absent if unlimited. An upload above the quota, or when the disk of the server is almost full, is `forbidden` |
| `DELETE /files/{id}` | Deletes one's own upload (`204`; `not_found` for a foreign or unknown one). Messages that refer to the file stay, but it can no longer be downloaded; copies in the caches of other servers go away within 30 days |
| `GET /files/{domain}/{id}` | Download (being signed in is required; `id` cannot be guessed, so there is no other check). The home server downloads a file of another server (`GET /federation/v0/files/{id}`), compares its SHA-256 with `id` and caches it for 30 days since the last use; if that server is down, `unavailable` |

The name, type and decryption key are in the encrypted message, the server sees only the size. Equal encrypted bytes are stored once (name = SHA-256).

## 3.6 Encryption keys

| Request | What it does |
| --- | --- |
| `PUT /keys/device` | `{user, device_id, curve25519, ed25519, signature}`: Olm keys of the current device signed with the device's signing key from the profile (the device must be in the profile) |
| `POST /keys/one-time` | `{keys: [{key_id, key}], fallback?}` → `{count}`. Up to 100 at once and 200 per device. The `fallback` key is given out when one-time keys are over and is not deleted. Below 10 the owner gets `keys_low` |
| `POST /keys/query` | `{users: [address]}` → `{devices: {address: [keys]}}` (foreign ones over federation) |
| `POST /keys/claim` | `{devices: {address: [device_id]}}` → `{keys: {address: {device_id: {key_id, key}}}}`: one key per device |
| `PUT /to-device/{txn_id}` | `{messages: {address: {device_id or "*": content}}}`: Olm-encrypted messages to devices (passing room keys). Only to oneself and people with a shared room; content up to 64 KB |
| `GET /keys/backup`, `PUT /keys/backup` | `{version, algorithm, data}`: encrypted room key backup (up to 8 MB). Writing a version not above the stored one is a `conflict` |

## 3.7 Event stream (WebSocket)

`GET /api/v0/ws` → WebSocket. The client's first message: `{"t":"auth","token":"…","since":<position>}`; with `"away":true` it connects only to receive (see `presence`), `"phone":true` says that the device is a phone.

- The server sends what was missed since `since`, then `{"t":"ready","pos":…}`, then new items as they appear. Every stored message has `pos`, its position in this user's stream (growing, but not consecutive). A wrong token closes the connection with code 4000 and a reason. A revoked session is closed within a minute.
- The stream is kept for 30 days. On start the client rereads `GET /rooms` and `GET /contacts` anyway.
- Server messages (`t`): `event {event}` (a room event), `room {room}` (a room appeared or changed), `room_removed {room_id}` (you are no longer in the room), `read {room_id, user, seq}`, `typing {room_id, user, on}` (no `pos`), `contacts` (reload contacts), `prefs` (reload `GET /me`), `to_device {sender, sender_device, device_id, content}` (comes to all devices of the user, others skip it), `keys_low {device_id, count}`, `call {room_id, call}` and `call_declined {room_id, call_id, user}` (calls, [07-calls.md](07-calls.md)), `presence {presence}` (no `pos`, §3.8), `profile {user}` (a person changed their profile: reload `GET /users/{address}`; comes to those who know them and to their own devices), `deleted {user, erased}` (an account is deleted, [09-migration.md](09-migration.md) §9.5), `server_notice {text}`.
- Client messages: `typing {room_id, on}`, `ping` (answered with `pong`; sent every 30 s, and a stream that is silent for 100 s is closed unless it is `away`), `presence {idle, away}` (`idle`: the device is inactive, "asleep"; the client sends `true` after an hour without actions and `false` when the person is back; `away`: the app is closed and the stream only receives, like a phone in a pocket; a server that does not know `away` reads `idle`, so both are sent).
- Without a permanent connection (for example, in the background on Android): `GET /api/v0/sync?since=<pos>&limit=` → `{items, pos, more}`, the same in batches.

## 3.8 Status, presence and read receipts

Open fields of `prefs` (read by the server):

| Field | Values | Default |
| --- | --- | --- |
| `status` | `online`, `busy`, `dnd` (do not disturb: the client shows no notifications), `invisible` (offline for everyone) | `online` |
| `status_until` | until when `status` is set, Unix ms; without it until it is changed. Read only by the person's own clients: when the time comes, or at the next start, one of them puts `online` back and removes the field. The server does not look at it | none |
| `show_online` | who sees online state and last seen time: `all` (everyone who knows the person), `contacts`, `none` | `all` |
| `show_online_allow` | `[address]`: who always sees it, whatever `show_online` is | `[]` |
| `receipts` | whether others see one's read receipts | `true` |

- Being online is computed by the person's server: `online`: at least one stream is active, `idle` ("asleep"): all streams sent `presence {idle: true}`, `offline`: no streams except those with `away`. The last seen time (`last_seen`) is stored when the person goes offline.
- A viewer gets `{user, activity, status?, last_seen?, phone?}`: `status` only when online, `last_seen` only when offline, `phone: true` when `online` and every active stream is of a phone. For an invisible person, and for those whom the person does not show themselves to, blocked people and strangers (not a contact and no shared room), it is `{user, activity: "offline"}` without a time.
- `POST /presence` `{users: [address]}` (up to 200) → `{presence: [...]}`: how I see them now; people of other servers are asked from their server (04 §4.3), one that does not answer within 4 s is skipped. The client asks when it connects and then listens to `presence` in the stream.
- The stream event `presence {presence}` comes to contacts and members of shared rooms when a person comes, leaves, falls asleep, wakes up or changes visibility settings. It is not stored.
- Read marks are hidden with `receipts: false` and for invisible people: the mark is remembered (unread messages are counted), but `read` comes only to one's own devices, does not go to other servers and is not counted in `others_read_seq`/`receipts`.

## 3.9 Spaces with channels

A space (like a Discord server) is a room of kind `space`: it has only members and roles, no messages. Channels are rooms of kind `channel` with the field `channel {parent, voice, private, position}`: `parent` is the `room_id` of the space, `voice` marks a voice channel (the call takes place in the channel itself, 07), `private` a closed one, `position` is the order in the list. The channels belong to the same server as the space (the domain in `room_id`). Up to 100 channels.

| Request | What it does |
| --- | --- |
| `POST /rooms` `{kind: "space", name}` | A new space; the channels "general" (text) and "Voice" are created at once |
| `POST /rooms` `{kind: "channel", parent, name, voice?, private?, members?}` | A new channel (administrators and above, and members with the right to create channels). An open one gets all members of the space, a private one the creator, administrators and `members` (members of the space) |
| `PATCH /rooms/{channel}` | `{name?, position?}`: rename or move a channel (administrators and above), members get a `channel` event |
| `GET /spaces/{space}/invite` | `{space, code}`: the invite code (administrators and above; created on the first request) |
| `POST /spaces/{space}/invite` | A new code, the previous one stops working |
| `POST /spaces/join` | `{space, code}` → the space's room (as in `GET /rooms`). A wrong code is `forbidden`. `can_chat` with the members is not needed |

- `GET /rooms` and `GET /rooms/{id}` return `channel` for channels; the client groups them by `parent` and sorts by `position`.
- Whoever joins a space becomes a member of all its open channels (an administrator, of private ones too); whoever leaves or is removed leaves all channels.
- Roles are set in the `space` and copied to all channels; a role cannot be changed in a channel.
- One cannot leave or be removed from an open channel separately, only from the space. An administrator adds a member of the space to a private channel with `PUT /rooms/{channel}/members/{address}`.
- There is no writing or calling in a `space`; nobody is added to a `space` directly (`forbidden`): a person joins by the invite code themselves. The server of the invited person refuses such an addition from another server too, unless the person asked to join.
- Invite link: `https://<owner's server>/join#space=<room_id>&code=<code>&name=<name of the space>` (the `/join` page opens the app; `name` is only for showing). `&history=…` is the permission to read what was written before joining (05 §5.3.2). To invite a person, the client sends them the link in a direct chat; a message with such a link is shown as a card with "Join" and "Decline".

**Rights and proposals.** A member can be given the right to invite without being an administrator (`can_invite` in `member` and in the room state): they see the invite code and invite people, but a new code is issued only by administrators. Other members propose: administrators see the counter `proposals` in `GET /rooms`, the list, and answer. An accepted person gets an invite from the administrator's client, or, if the administrator cannot write to them, through the proposer.

The right to create channels is separate too: `can_create_channels` in `member`, in the room state and in `GET /rooms`. By default only administrators and the owner have it. A member with this right creates text and voice channels, open and private; renaming, moving, access and deletion stay with administrators. Both rights end when the person leaves the space.

| Request | What it does |
| --- | --- |
| `PUT /rooms/{space}/members/{address}/invite_right` | `{on}`: administrators and above |
| `PUT /rooms/{space}/members/{address}/channels_right` | `{on}`: administrators and above |
| `PUT /rooms/{space}/proposals/{address}` | propose adding a person (any member) |
| `GET /rooms/{space}/proposals` | `{proposals: [{user, by, at}]}`: administrators and above |
| `POST /rooms/{space}/proposals/{address}` | `{accept}`: an administrator's answer |
| `PUT /rooms/{channel}/access` | `{private, members}`: who sees the channel: a private one, the listed people and administrators; an open one, the whole space |

## 3.10 Secret chats

A conversation of two **devices** without history: messages go only as to-device messages (`PUT /to-device`, §3.6) encrypted with Olm, of type `secret`. The server does not know about secret chats and stores nothing except the `to_device` queue until delivery. The devices keep the chat only in memory.

The content (inside Olm) is `{t, chat, …}`, where `chat` is a random chat id:

| `t` | Sent by | Fields | Meaning |
| --- | --- | --- | --- |
| `open` | the inviter, to all devices of the other person | — | An invitation |
| `accept` | one device of the other person, to the inviter | — | Agreed; the chat now goes only between these two devices. The inviter sends `close` to the other invited devices |
| `msg` | either side | `id`, `text` (up to 4096 characters), `ts`, `ttl?` (1…86400 s), `file?` | A message; with `file` the text may be empty |
| `viewed` | the recipient | `id` | Saw a message with `ttl`: it disappears for both in `ttl` seconds |
| `ping` | either side, every 30 s | — | The device is here; without news for more than 100 s the chat closes |
| `close` | either side | — | The chat is closed (or the invitation declined/withdrawn); messages are erased on both sides |

Only messages from the device the chat is with are accepted (before `accept`, `close` from any device of the other person). The chat also closes when signing out or quitting the app. `file` is an attachment as in §3.4.1 (`{uri, name, mime, size, key, sha256}`): the encrypted file is on the server while the chat is open; the sender deletes it (`DELETE /files/{id}`) when the message disappears or the chat closes. The recipient decrypts the file in memory and does not write it to disk by itself. The server passes to-device messages only between people with a shared room, so the inviter opens a direct chat first. While a secret chat is open, the client hides its windows from screenshots and screen recording where possible.

## 3.11 Direct file transfer (P2P)

Large files (above `file_max` from `/api/info` or by the sender's choice) go not through the server but directly between clients over WebRTC (DTLS + SCTP, a data channel). The server only passes to-device messages (§3.6) and tells the STUN servers: `/api/info` → `file_max` (bytes) and `stun` (`["host:port", …]`, setting `KOKSHA_STUN`; empty means connections only within one network). There is no TURN: behind two strict NATs the connection may fail.

**The message.** The content (§3.4.1) has, instead of `attachments`, the field `p2p: {id, name, mime, size, piece, root, owner}`: `id` is 16 random bytes (hex), `piece` is the piece size (1 MiB), `root` is the SHA-256 (hex) of the concatenated 32-byte SHA-256 hashes of all pieces in order, `owner` is the sender's device that has the file. `body` is the caption. Such messages cannot be forwarded or sent to secret chats.

**Setting up a connection** uses to-device messages of type `p2p` (inside Olm), `{t, file, …}`, where `file` is the file's `id`:

| `t` | From → to | Fields | Meaning |
| --- | --- | --- | --- |
| `want` | the downloader → the `owner` device and known seeders; in a room of up to 16 members, all devices of all members | `sess` (a random id) | I want to download |
| `offer` | a device with the whole file → the downloader | `sess`, `sdp` (an offer with all candidates), `peers` | Ready to give |
| `peers` | a device without the file that knows seeders | `peers` | Ask them |
| `answer` | the downloader → whoever sent the `offer` | `sess`, `sdp` | Connecting |
| `have` | whoever downloaded → the `owner` device | — | I seed it too now |
| `gone` | a seeder → the `owner` device | — | I no longer seed it |
| `bye` | either side | `sess` | The connection is closed |

`peers` is `[[address, device], …]`, the seeders known to the sender (at most 32). Whoever does not know the file silently ignores `want`. The DTLS fingerprint in `sdp` comes inside Olm, so the server cannot replace it. A downloader takes from at most 8 devices at once. Once the first connection to a device is open, it may send the same device up to 7 more `want`, each with its own new `sess`: a connection slows down after every lost packet, and only several of them together fill a long route. A device gives one downloader at most 8 connections and silently ignores the rest (older versions give one).

**The data channel** `koksha-p2p` is ordered and reliable. Requests are JSON text from the downloader: `{"t":"hashes"}` (the list of piece hashes), `{"t":"get","i":N}` (piece N, at most 4 unanswered requests per connection). Answers are binary frames `[kind u8][number u32][offset u32][data up to 16 KiB]` (big-endian numbers): kind 0 is the bytes of the hash list (number 0), kind 1 the data of piece N. A request that cannot be served is answered with the text `{"t":"no","i":N}`. The downloader checks the hash list against `root` and each piece against its hash; on a mismatch the connection is closed and the piece is requested from someone else.

The sender seeds while the app is running and the file is in place; so does whoever downloaded it (only the whole file is seeded). A client may stop seeding at any time (`gone`).

## 3.12 Server administration

Only for administrators of the server (`admin: true` in `GET /me`), `forbidden` for the others. An administrator does not see conversations: the server does not have them in readable form.

| Request | What it does |
| --- | --- |
| `GET /admin/stats` | `{uptime, cpu, mem_used, mem_total, mem_app, disk_free, disk_total, uploads, online, in_calls, users, messages}` (seconds, percent, bytes) |
| `GET /admin/settings` | `{settings: [{key, help, kind, value, set, choices?}]}`: settings that can be changed from the app. `kind`: `text`, `number`, `switch`, `choice`, `secret` (the value is not returned, only `set`), `list` |
| `PUT /admin/settings` | `{values: {key: value or null}}`: new values, `null` returns the one from the installation. All values are checked first; a wrong one is a `bad_request` and nothing changes. The server then restarts to apply them, connections drop for a second or two |
| `GET /admin/users` | `{users: [{username, display_name, created_at, last_seen?, files, admin, disabled, can_invite}]}` |
| `PUT /admin/users/{name}` | `{admin?, disabled?, can_invite?}`: appoint an administrator, close or open signing in (closing ends all sessions), allow or forbid one-time invites |
| `GET /admin/servers` | `{servers: [{domain, registration?, last_ok_at?, down_since?, mirrors, telegram, trusted}], mirrors_here, backed_up}`: known servers, how many foreign accounts keep a copy here and how many own users have a backup server |
| `POST /admin/servers` | `{domain}`: get to know a server by its domain. Trust is a setting, `KOKSHA_TRUSTED` (04 §4.8) |

Settings tied to the installation (domain, addresses, calls) are not listed: they are changed by installing again (08).

## 3.13 Extensions

Users publish extensions of the client: JavaScript files that change its look and behaviour. What an extension may do is decided by the client and the person who installs it; the server only keeps files. The catalogue works if `extensions: true` in `/api/info` (`KOKSHA_EXTENSIONS`, on by default).

An extension is named by its owner and `name` (2–40 characters `a-z`, `0-9`, `-`; the `id` of the header). It is described by two signed objects (06 §6.1):

- **The record** of a version: `{type: "extension", owner, name, version, sha256, size, at, signer, identity_key, signature}`. `sha256` (hex) and `size` are of the file, up to 1 MB. `signer` is who has published this version, and `identity_key` is their key.
- **The team**: `{type: "extension_team", owner, name, helpers: [{user, identity_key}], at, signature}`, up to 20 helpers. It is signed by the owner; a list with a greater `at` replaces the previous one.

A record is good if its signature matches `identity_key` and the signer is either the owner with the owner's own key or a helper from the team signed with the owner's key. **The server checks this when publishing, and the client MUST check it when installing and updating**, with the key from the owner's profile at the first installation and with the remembered one later. So neither a server nor a dismissed helper can replace the code. The client also:

- checks `sha256` and `size` of the file, and that `id` and `version` of its header are those of the record;
- does not accept a version not newer than the installed one, or a team older than the one it has seen;
- installs an update only when the person asks, and asks again about rights if they have changed;
- turns off an extension that has become `withdrawn`.

`CatalogueEntry` is `{record, team?, card, withdrawn?}`. `card` is `name`, `description`, `icon`, `permissions` and `hosts` of the header, only to be shown in the list: rights are taken from the file itself.

| Request | What it does |
| --- | --- |
| `GET /extensions` | `{extensions: [CatalogueEntry]}`: published on this server and on the servers it knows, newest first, up to 1000 |
| `GET /extensions/{owner}/{name}` | `CatalogueEntry`: whether there is a new version or it was withdrawn. `not_found`: the owner has deleted it, the installed one keeps working |
| `GET /extensions/{owner}/{name}/source` | `{entry, source}` |
| `PUT /extensions/{owner}/{name}` | `{record, source}` → `CatalogueEntry`. `signer` is the user themselves. The first version is published by the owner, up to 50 extensions a person; each next one has a greater version. A helper whose owner lives on another server sends it to their own server, which passes it on |
| `PUT /extensions/{owner}/{name}/team` | `{team}` → `CatalogueEntry`. Only the owner |
| `DELETE /extensions/{owner}/{name}` | Take it out of the catalogue. Only the owner |
| `POST /extensions/{owner}/{name}/withdraw` | Only an administrator of the server: takes a harmful one away for good, also one from another server (then only here). The file is erased and cannot be published again |

Servers with `offers.extensions` (02) exchange catalogues every half an hour (04 §4.3).
