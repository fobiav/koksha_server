# 6. Conventions

## 6.1 Format

- JSON in UTF-8, field names in `snake_case`, enums are strings in `snake_case`.
- Time is in milliseconds since 1970-01-01 UTC (an integer).
- Binary data is base64url without a trailing `=`. Keys have an algorithm prefix: `ed25519:…`, `curve25519:…`.
- **Canonical JSON** for signatures is JCS (RFC 8785): sorted keys, no spaces.
- Unknown fields MUST be ignored (this is how new fields are added without changing the version).

## 6.2 Errors

An HTTP status + the body `{"code": "<code>", "message": "<text for logs>"}`.

| `code` | HTTP | When |
| --- | --- | --- |
| `bad_request` | 400 | Invalid data |
| `unauthorized` | 401 | No token or federation signature, or they are wrong or expired |
| `forbidden` | 403 | The policy forbids it |
| `not_found` | 404 | There is no such object (or the policy hides it) |
| `conflict` | 409 | The name is taken, the object already exists |
| `rate_limited` | 429 | Too often; the `Retry-After` header |
| `internal` | 500 | Server error |
| `unavailable` | 502 | Another server that is needed is unavailable (federation); can be retried later |
| `gone` | 410 | The account has moved; the field `moved` has the signed move record ([09-migration.md](09-migration.md) §9.4). Without `moved` the account is deleted (§9.5) |

New codes are added to `koksha-proto`; a client that does not know a code acts as for `internal`. The client shows its own localized text by `code`; `message` is in English and is meant for logs.

## 6.3 Pages

Lists take `limit` (50 by default, at most 200) and a cursor (`before`/`after`/`since`); the response has the next cursor or `null`.

## 6.4 Default limits

| What | Value | Can be changed |
| --- | --- | --- |
| Event | 64 KB | no |
| File | 100 MB | yes |
| Files of one person | 2 GB in total | yes (`KOKSHA_FILE_QUOTA_MB`) |
| Free disk space kept for the database | 1 GB | yes (`KOKSHA_DISK_RESERVE_MB`) |
| `prefs` | 256 KB | no |
| Body of a federation request | 1 MB (except files and mirrors) | no |

## 6.5 Versions

- Paths: `/api/v0`, `/federation/v0`. The number in a path changes only with an incompatible change.
- `protocol` in `/api/info` and `.well-known` is the same number. A client and a server with different numbers are incompatible; until the first stable release compatibility is not kept.
- After that a server SHOULD support the previous version for at least a year.

## 6.6 Protection from floods

A server limits requests and answers `rate_limited` above the limit. All rules are constants in `ratelimit.rs`:

| What | Limit |
| --- | --- |
| All requests from one address | 3000 per minute |
| Open streams (`/ws`) from one address | 100 |
| Registrations from one address | 20 per hour, wrong invite codes included |
| Password or phrase attempts | 10 per minute for a name from one address, 30 per minute from one address, 200 per minute for a name from everywhere |
| Password checks at the same time | 2, the others wait in a queue up to 10 s |
| Messages and to-device messages of one user | 100 MB per hour |
| Files uploaded by one user | 1500 per hour up to 1 MB each, 120 per hour larger ones |
| Telegram stickers for one user, or for one other server | 1500 per 10 minutes |
| Federation requests from one address | 1200 per minute, 32 at the same time, counted before the signature is checked |
| Servers seen for the first time from one address | 30 per hour |
| Requests and bytes of one server | 600 per minute, 300 MB per hour |
| Contact requests from other servers to one user | 20 per hour from one server, 100 per hour in total |

Attempts are counted for the address they come from, so a stranger who guesses a password does not keep the owner out.

When less than the reserve of disk space is left, new files are refused (`forbidden`) and messages keep working.

A flood that fills the whole channel of the machine cannot be stopped by a program on it: that is the job of the hosting provider.

## 6.7 Address of a client

An IPv6 client is counted by its `/64` network. If a connection comes from a loopback or private address, it is a web server or a relay nearby, and the real address is the last one in `X-Forwarded-For`. From other addresses the header is ignored. A web server in front of Koksha SHOULD set this header (Caddy does it by itself; nginx needs `proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;`), otherwise all its clients may share one limit.
