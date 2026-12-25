# 2. Server discovery

## 2.1 `.well-known`

Every server answers `GET https://<domain>/.well-known/koksha`:

```json
{
  "api": "https://chat.example.org",
  "domain": "example.org",
  "server_key": "ed25519:<base64url>",
  "software": "koksha",
  "version": "0.2.0",
  "protocol": 0,
  "registration": "open",
  "offers": { "mirrors": true, "telegram": true, "extensions": true }
}
```

- `api`: where the client and federation APIs work. If the server is on the same domain, they are equal; otherwise this is **delegation**: names are `@example.org` while the server is at `chat.example.org`. For delegation the main domain has only this file.
- `registration`: `open` | `invite` | `closed`.
- `offers`: what the server does for other servers: `mirrors` keeps copies of accounts (09 §9.3), `telegram` fetches Telegram sticker packs (03 §3.4.3), `extensions` shares its catalogue of extensions (03 §3.13). Absent fields mean no.
- The server generates the answer from its settings, nobody writes it by hand.
- Clients and servers SHOULD cache the answer for 1 hour and the server key until it changes (2.3).

## 2.2 List of servers (for registration without an invite)

`GET /federation/v0/peers` is a public list of the servers known to this one:

```json
{ "peers": [ { "domain": "b.example", "registration": "open", "users": 120, "seen_at": 1766116800000 } ] }
```

- `users` is optional: it is given only if known.
- Only servers with a successful exchange within the last 30 days are listed, and only if the administrator has not switched the list off.
- On the first start the client takes the seed addresses built into it, asks them for `peers`, checks `.well-known` of the candidates, measures the delay and offers a server for registration. The details of choosing are up to the client, not the protocol.
- `GET /federation/v0/hello` (signed) returns the same list and makes both servers know each other. A server greets known servers hourly and gets to know new ones through them (04 §4.6).

## 2.3 Changing the server key

`GET /federation/v0/keys` returns the current and the previous keys of the server:

```json
{
  "domain": "example.org",
  "keys": [
    { "key": "ed25519:…", "valid_from": 1766116800000, "valid_until": null },
    { "key": "ed25519:…", "valid_from": 1734580800000, "valid_until": 1766116800000 }
  ]
}
```

A request signature made with a key whose `valid_until` has passed is not accepted.

## 2.4 Signed list of servers

`GET /federation/v0/directory` is a list of servers with open registration signed with the key of the publishing server (`KOKSHA_DIRECTORY=on`; the others answer `not_found`):

```json
{
  "type": "directory", "publisher": "a.example", "key": "ed25519:…",
  "issued_at": 1766116800000, "expires_at": 1766721600000,
  "servers": [ { "domain": "b.example", "server_key": "ed25519:…", "registration": "open", "checked_at": 1766116800000 } ],
  "signature": "…"
}
```

- The signature is the same as for other objects (canonical JSON without `signature`, 01). The list lives 7 days and has at most 500 servers.
- Once an hour the publisher asks `.well-known` and `/keys` of the known servers with `registration: open` (an exchange within the last 30 days, the same selection as `peers`) and lists only those that answered, with their current key. It lists itself if its registration is open.
- The client trusts the list if `key` is the seed's key from its `.well-known` (received over HTTPS) or a key built into the client, and `publisher` is the seed's domain. It compares the key of a listed server with that server's `.well-known`: if they differ, the server is skipped. So a single seed with a forged list cannot send people to a fake server posing as a real one.
