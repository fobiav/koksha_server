# 9. Recovering and moving an account

A person must not lose the account together with the password or the server. There are three things for that:

1. **Recovery phrase** (§9.1): 12 words that allow setting a new password if the old one is forgotten.
2. **A copy of account data** (§9.2): contacts, blocks and the list of chats encrypted on the device; and a **backup server** (§9.3) that keeps a copy of everything needed to sign in if the home server disappears.
3. **Moving** (§9.4): a record "I have moved from `a@x` to `a@y`" signed with the identity key. The servers of contacts accept it and move contacts and groups to the new address.

An account can also be deleted for good (§9.5).

The identity key does not change: contacts recognize a person by it (01 §1.5).

## 9.1 Recovery phrase

The phrase is 12 BIP-39 words (the English list, 128 bits of randomness + a checksum). It is created and shown only on the device. Two values are derived from it:

```
entropy         = 16 bytes from 12 words (BIP-39)
recovery_auth   = HKDF-SHA256(entropy, salt="koksha recovery", info="auth")  → to the server
recovery_key    = HKDF-SHA256(entropy, salt="koksha recovery", info="key")   → never leaves the device
recovery_backup = XChaCha20-Poly1305(recovery_key, nonce, identity_secret)   → to the server
```

The phrase is random (128 bits), so it does not need Argon2. The server stores `Argon2id(recovery_auth)` (as for the password) and `recovery_backup`.

| Request | What it does |
| --- | --- |
| `PUT /account/recovery` | `{auth_secret, recovery: {recovery_auth, recovery_backup} \| null}`: enable, replace or disable the phrase. Needs the current password (`auth_secret`), otherwise `forbidden` |
| `POST /auth/recover/begin` (no authorization) | `{username, recovery_auth}` → `{recovery_backup}`. A wrong phrase or none: `unauthorized`. The limit is that of signing in |
| `POST /auth/recover` (no authorization) | `{username, recovery_auth, new_salt, new_kdf, new_auth_secret, key_backup, device}` → the same answer as for signing in. Sets a new password and key copy; all previous sessions end. The phrase still works |

`GET /me` returns `recovery: true|false`: whether the phrase is enabled.

## 9.2 Copy of account data

What is needed to restore the account elsewhere is collected by the client (contacts, blocked people, the list of rooms and their names, preferences), encrypted and stored on the home server. The key is derived from the identity key, so the copy can be read however the account is restored (by the password or the phrase):

```
data_key = HKDF-SHA256(identity_secret, salt="koksha account backup", info="data")
data     = nonce (24 bytes) || XChaCha20-Poly1305(data_key, nonce, JSON)
```

| Request | What it does |
| --- | --- |
| `GET /account/backup` | `{version, data}` or `not_found` |
| `PUT /account/backup` | `{version, data}`: `data` up to 1 MB (base64url of the ciphertext). A version not above the stored one is a `conflict` |

The server does not interpret the content. The client SHOULD update the copy after changes of contacts and rooms (at most once a minute). The format inside is up to the client; recommended: the JSON `{contacts: [address], blocked: [address], rooms: [{room_id, kind, name, members}], prefs}`.

## 9.3 Backup server

A backup server is any other Koksha server that accepts copies. The home server keeps a **mirror** of the account there and updates it on every change of the password, the phrase, the profile or the data copy:

```json
PUT /federation/v0/mirror/{username}      (a signed server → server request, 04)
{
  "user": "alex@example.org",
  "identity_key": "ed25519:…",
  "salt": "…", "kdf": { … }, "auth_hash": "<Argon2id(auth_secret)>",
  "key_backup": { … },
  "recovery": { "auth_hash": "…", "recovery_backup": { … } },   // if the phrase is enabled
  "profile": { …signed profile… },
  "backup": { "version": 7, "data": "…" },                       // if there is a data copy
  "updated_at": 1766116800000
}
→ 204
DELETE /federation/v0/mirror/{username}   → 204 (another server was chosen or the account deleted)
```

- A backup server accepts a mirror only if `user` belongs to the sender's domain, the profile is signed with `identity_key`, and `updated_at` is not below the stored one. The size is up to 2 MB, all foreign mirrors together take at most 1 GB. The setting `KOKSHA_MIRRORS` turns accepting mirrors on and off (`offers.mirrors` in `.well-known`).
- `key_backup` of a mirror cannot be read without the password or the phrase: the backup server stores only what the home server does.
- The home server marks a mirror for sending when the password, the phrase, the profile or the data copy changes, and sends the marked ones once a minute until they arrive.

| Request | What it does |
| --- | --- |
| `PUT /account/backup_server` | `{server: "domain" \| null, auto?}`: choose a backup server or give it up; `auto: true` leaves the choice to the home server (§9.3.1). The mirror is sent there at once; if the server does not answer or does not accept mirrors, the choice is not saved and its error is returned (`unavailable`, `forbidden`). The previous backup server gets `DELETE` |
| `GET /me` | returns `backup_server: {server, synced_at}` or `null`, and `backup_auto: true` if the home server chooses |

### 9.3.1 Automatic choice

By default the home server chooses the backup server for every user (`backup_auto`):

- Candidates are servers that answered the last greeting (04 §4.6), offer mirrors and have not failed since. Servers on home PCs do not offer mirrors.
- Servers in another network (/16 for IPv4, /32 for IPv6) than the home one are preferred, as one hosting provider may go down as a whole; the relay of a server on a PC counts as near.
- Among them those that have been steady for at least half as long as the steadiest are taken, and one is picked at random, so the load is spread.
- A backup server that has been silent for 3 days is replaced.

If there is no suitable server, the user has no backup one, and the client says so. The client offers to move to the backup server when the home one has not answered for a day; it never moves by itself.

### Restoring on the backup server

If the home server is gone, the person signs in on the backup one:

| Request | What it does |
| --- | --- |
| `POST /auth/restore/prelogin` (no authorization) | `{user: "alex@example.org"}` → `{salt, kdf}` from the mirror (fake for an unknown one, as in prelogin) |
| `POST /auth/restore/begin` (no authorization) | `{user, auth_secret}` or `{user, recovery_auth}` → `{key_backup \| recovery_backup, backup?, profile}`. The limit is that of signing in |

Then the client registers a new address on the backup server with the ordinary registration (3.1) with the field `restore: {user, auth_secret | recovery_auth}` (`user` is the old address). If there is a mirror of `user` and the secret fits, no invite is needed, and the profile of the new address MUST have the same `identity_key`. After the registration the mirror is deleted and the client moves (§9.4) from the old address to the new one.

## 9.4 Moving

The move record is signed with the identity key (canonical JSON without `signature`):

```json
{
  "type": "moved",
  "from": "alex@old.example",
  "to": "alex@example.org",
  "identity_key": "ed25519:…",
  "at": 1766116800000,
  "signature": "…"
}
```

The order of moving (client):

1. Register a new address with the same identity key (an ordinary registration or restoring, §9.3).
2. `PUT /account/moved_from {record}` on the **new** server: it checks that `to` is you, the key is yours and the signature is right, and remembers the old address.
3. `PUT /account/moved {record}` on the **old** server if it is alive (with the old session): the account is marked as moved. From then on everything about the old address (signing in, requests of old sessions, the profile, contact requests, direct chats) is answered by the old server with the error `gone` (HTTP 410), whose field `moved` is the signed record itself.
4. `POST /account/announce_move {record, notify: [address]}` on the new server: it sends the federation event `moved {record}` to the servers of all listed addresses (the client takes them from contacts, direct chats and groups, or from the data copy, §9.2). In step 3 the old server also sends it to those it knows.

A server that received `moved` (over federation or from its user) MUST check the signature and that `identity_key` matches the one known for `from` (from the profile cache); if `from` is unknown, accept it only from the server of the domain of `from` or `to`. Then, for its users:

- contacts and blocks with the address `from` get the address `to`;
- incoming and outgoing contact requests with `from` are deleted;
- in groups it owns, `to` is invited with the same role and `from` is removed;
- direct chats with `from` are not rewritten (the history stays), new messages go to the chat with `to`;
- every affected user gets the stream event `moved {from, to}`;
- `GET /users/{from}` answers `gone` with the record in `moved`.

For a member from another server the group's owner invites the new address on behalf of the old one; the server of the new address accepts it without checking `can_chat` if it knows the record of moving from that old address (step 2 saved it).

A repeated record (the same `from` → `to`) changes nothing. A record with a newer `at` replaces the old one (a further move).

## 9.5 Deleting an account

`POST /account/delete {auth_secret, erase_messages?}` → 204. It needs the password and cannot be undone. The home server:

1. puts the federation event `deleted {user, erase}` into the delivery queue for the servers of all contacts, contact requests, chat partners and group members, and for the backup server;
2. removes the person from its rooms: direct chats with people of other servers, Saved messages and rooms with nobody else are deleted; a group or a space of this server gets a new owner like when its owner leaves (03 §3.3);
3. with `erase_messages`, erases all messages, edits and reactions of the person in all rooms as if each of them had been redacted, and deletes the files they uploaded; without it the messages and files stay;
4. deletes the account with its devices, sessions, keys, preferences, contacts and data copy. The username is never given to anyone else.

A server that received `deleted` MUST accept it only from the server of the domain of `user` and does the same for its rooms, contacts, blocks, contact requests and the mirror of this account. A repeated event changes nothing.

On both sides, for people who knew the address:

- they get the stream event `deleted {user, erased}`; with `erased` the client erases the stored messages of `user` too. The person's own other devices get it as well and sign out;
- `GET /users/{user}`, contact requests, direct chats and invites with this address answer `gone` without `moved`;
- a direct chat stays readable for the other side, the client shows "Deleted account" instead of the name and the picture.

What people have saved outside of the messenger, and servers that stay offline for longer than the delivery queue keeps events, cannot be reached.
