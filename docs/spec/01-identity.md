# 1. Identity, keys, identifiers

## 1.1 Keys

| Key | Algorithm | Where it is created | What for |
| --- | --- | --- | --- |
| User identity key | Ed25519 | On the first device at registration | Signs the profile, the list of devices, the move record |
| Device signing key | Ed25519 | On each device | Signs the device's encryption keys |
| Device encryption keys | Curve25519 (Olm) | On each device | End-to-end encryption, see [05-e2ee.md](05-e2ee.md) |
| Server key | Ed25519 | On the server at the first start | Signs federation requests |

The secret part of the identity key is kept on the devices and in an encrypted copy on the home server (section 1.4), which the server cannot read.

## 1.2 User address

`name@domain`, for example `alex@example.org`.

- `name`: 3–32 characters, `a-z`, `0-9`, `_`, `.`, `-`; starts with a letter or a digit; compared without regard to case and stored in lowercase.
- `domain`: the domain from the server's `.well-known` (it may differ from the API address, see [02-discovery.md](02-discovery.md)).
- An address is unique only within a server; globally a person is identified by the identity key.

## 1.3 Identifiers

All identifiers are strings of the form `<prefix><local part>@<server domain>`:

| What | Prefix | Example | Issued by |
| --- | --- | --- | --- |
| User | — | `alex@example.org` | Home server |
| Room | `!` | `!01JF8Z3K…@example.org` | Owning server |
| Message (event) | `$` | `$01JF8Z4M…@example.org` | The server that accepted the message from the client |
| Device | — | `DEV_7Q2M…` (unique within a user) | Client |
| File | URI | `koksha-file://example.org/9f86d0…` | The server the file was uploaded to |

The local part of rooms and events is a ULID (sorts by creation time). The domain in an identifier tells which server is responsible for the object, so other servers know whom to ask.

## 1.4 Password and the encrypted key copy

The server must know neither the password nor the key that encrypts the copy of the identity key. So the client derives two different values from the password:

```
salt          = 16 random bytes, stored openly
master        = Argon2id(password, salt, m=64 MB, t=3, p=1, 32 bytes)
auth_secret   = HKDF-SHA256(master, info="koksha auth")    → sent to the server
backup_key    = HKDF-SHA256(master, info="koksha backup")  → never leaves the device
```

- The server stores `Argon2id(auth_secret, server_salt)` and checks sign-ins with it.
- The key copy: `key_backup = XChaCha20-Poly1305(backup_key, nonce, identity_secret)`, stored on the server. On a new device the client signs in with the password, downloads the copy and decrypts it.
- Changing the password means a new `auth_secret` and a re-encrypted copy in one request.
- If they wish, the user gets a recovery phrase (12 BIP-39 words) from which a second key for a second copy is derived. It is for the case of a forgotten password.

The Argon2id parameters are given in the server's answer (`kdf`), so they can be strengthened later without changing the protocol version.

## 1.5 Signed profile

The public card of a user, signed with the identity key:

```json
{
  "user": "alex@example.org",
  "identity_key": "ed25519:<base64url>",
  "display_name": "Alex",
  "avatar": "koksha-file://example.org/…",
  "birthday": "04-17",
  "color": "#5b8def",
  "hide_common": true,
  "devices": [
    { "device_id": "DEV_7Q2M", "signing_key": "ed25519:…", "name": "Windows" }
  ],
  "updated_at": 1766116800000,
  "signature": "<base64url of the signature of the canonical JSON without the signature field>"
}
```

`avatar`, `birthday`, `color` and `hide_common` are optional.

- `color`: the color of the name, `#rrggbb`.
- `hide_common`: a request not to show others the groups and spaces shared with this person (respected by clients).
- `avatar`: a file (03 §3.5) with an **unencrypted** picture (PNG, JPEG or WebP up to 1 MB), since strangers see the profile too. The `id` of the file is the SHA-256 of its bytes, so a replacement is noticeable; the recipient shows the picture only if the hash matches. The `avatar` of a room works the same way.
- `birthday`: `MM-DD` without a year (February 29 is allowed); the client shows it in the person's card and marks the person on that day.

A server with an older version of the protocol does not know new fields and cannot verify such a profile, so servers are updated before clients start using them.

Canonical JSON: see [06-conventions.md](06-conventions.md). The recipient MUST verify the signature and that `identity_key` is the same as the one already known for this user (if any). A changed key without a move record is shown to the person as a warning (like a changed safety number).
