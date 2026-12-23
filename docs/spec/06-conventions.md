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
| `gone` | 410 | The account has moved; the field `moved` has the signed move record ([09-migration.md](09-migration.md) §9.4) |

New codes are added to `koksha-proto`; a client that does not know a code acts as for `internal`. The client shows its own localized text by `code`; `message` is in English and is meant for logs.

## 6.3 Pages

Lists take `limit` (50 by default, at most 200) and a cursor (`before`/`after`/`since`); the response has the next cursor or `null`.

## 6.4 Default limits

| What | Value | Can be changed |
| --- | --- | --- |
| Event | 64 KB | no |
| File | 100 MB | yes |
| `prefs` | 64 KB | no |
| Body of a federation request | 1 MB (except files and mirrors) | no |

## 6.5 Versions

- Paths: `/api/v0`, `/federation/v0`. The number in a path changes only with an incompatible change.
- `protocol` in `/api/info` and `.well-known` is the same number. A client and a server with different numbers are incompatible; until the first stable release compatibility is not kept.
- After that a server SHOULD support the previous version for at least a year.
