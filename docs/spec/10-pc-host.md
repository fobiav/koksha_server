# 10. A server on your own PC

A Koksha server is built into the client: a person starts it with a button on their computer and invites friends with a link. No public IP, domain or VPS is needed.

## 10.1 Embedded server

- It is the same server (`koksha-server`) running inside the client process (`koksha_server::run::start`). There is no separate implementation.
- The settings are the same schema `PARAMS`: the client passes `KOKSHA_…` pairs and MUST NOT add its own.
- The data is in the app's directory (`<app data>/host`). The server key, the database and the files are laid out as on an ordinary server, so a backup or moving to a VPS is copying the directory.
- Calls are off on a PC server (LiveKit is not embedded). One can call in rooms of servers that have LiveKit.
- The server works while the app is open (including minimized to the tray). A stopped server is just unavailable for federation: the delivery queues of other servers wait for it (04).

## 10.2 Access modes

The server's address (`domain` in `name@domain`) is chosen once when it is created and does NOT change: people's addresses depend on it. It can only be changed by moving the accounts (09). So the domain is not tied to the IP, which changes for home internet.

| Mode | Domain | Who can reach it | Federation |
| --- | --- | --- | --- |
| `local` | any name chosen by the person (`home.lan`) | devices in the same network at `http://IP:port` | off |
| `relay` | `pc-<label>.<relay domain>` | everyone: through the relay (10.4), directly if port forwarding worked (10.3) | on |

The `local` mode is for a start and for trying it out. Going from `local` to `relay` is only possible by moving the accounts.

## 10.3 UPnP and the direct address

Only for the `relay` mode (`KOKSHA_DIRECT=on`, the local HTTPS port is `KOKSHA_DIRECT_PORT`, 0 — any free one).

- The server MUST try to forward the router's **external port 443** to its local HTTPS port, first with UPnP IGD, then with PCP/NAT-PMP, and learn the external IP. The port is 443 because Let's Encrypt checks TLS-ALPN-01 only there. If the port is taken, the router gave another one or the external IP is private (private networks, CGNAT `100.64.0.0/10`), there is no direct address and everything goes through the relay.
- If it worked, the direct address is `https://<ip with dashes>.sslip.io`; the server gets a Let's Encrypt certificate itself (TLS-ALPN-01 on the same port, cached in `<data>/acme`, so restarts do not use up the limits).
- The address is announced only if it answers: the certificate was just issued (Let's Encrypt has reached the server) or `https://<address>/.well-known/koksha` answers with this server's key.
- The direct address is announced by delegation (02 §2.1): `.well-known` of the domain `pc-<label>.<relay domain>` (which goes through the tunnel) returns `api` = the direct address. When the IP changes, only `api` changes, people's addresses stay.
- The mapping (1 hour) is renewed every 20 minutes; if that fails, `api` at once returns to the address through the relay, the next attempt is in 5 minutes, then the pause grows up to an hour.
- A server that could not reach another server's `api` MUST forget it and ask `.well-known` again on the next attempt: the direct address may be gone.

## 10.4 Relay

A relay is an ordinary public Koksha server whose administrator turned on `KOKSHA_RELAY=on`. The relay domain is `KOKSHA_RELAY_DOMAIN` or the server's domain; the record `*.<relay domain>` must point to it (`*.1-2-3-4.sslip.io` has it without any setup). A relay tells about itself in `/api/info`: `"relay": {"domain": "…"}`.

**Address.** The domain of a server behind a relay is `pc-<label>.<relay domain>`, where the label is 24 base32 characters (lowercase, no `=`) of the first 15 bytes of the SHA-256 of the server key (`proto::relay::label_for`). When checking such a domain (02 §2.1), a server MUST make sure the label matches one of the keys from `/federation/v0/keys`. So a relay cannot pose as a server it serves: federation signatures are made with the PC server's key, and the key is tied to the address.

**Tunnel.** A PC server (`KOKSHA_RELAY_VIA=<relay address>`) keeps a WebSocket to the relay, `GET /relay/v0/tunnel?key=<key>&ts=<ms>&sig=<signature>`; the signature is made with the server's key over the string `koksha-relay:<relay domain>:<ts>`, the time is within ±5 minutes. yamux works over the WebSocket: for each incoming request the relay opens a stream and passes HTTP/1.1 in it as is (WebSocket through `Upgrade`). A new tunnel with the same key replaces the previous one. When the link is lost, the PC server reconnects (a pause from 2 s to 2 min).

**HTTPS.** TLS ends at the relay: Caddy gets certificates for `pc-….<relay domain>` on demand (`on_demand_tls`), asking `GET /relay/v0/allowed?domain=…`, which is 200 only for an open tunnel. The relay sees requests to the PC server, but not the content of conversations (end-to-end encryption, 05), and cannot forge federation answers (signed with the PC's key).

**Limits.** At most `KOKSHA_RELAY_MAX` tunnels (429 otherwise). If the server behind the relay is offline, the relay answers 502. Voice does not go through a relay (10.1). A relay that failed can be replaced only by moving the accounts: the domain includes the relay's domain.

## 10.5 Invite link

```
koksha://join?server=<API address>&invite=<code>
https://<domain>/join#invite=<code>
```

- The first form opens the app. The second works without it: at `/join` the server gives a page with links to the latest version of the app and a button with the same `koksha://` link: after installing, the person presses it and registration continues in the app.
- The code is the server's own invite code (`KOKSHA_INVITE_CODE`), it registers the first account; friends then come with one-time invites (03 §3.1.2). A PC server is in the `invite` mode by default.
- In the `local` mode the link has the address in the local network (`http://192.168.1.5:3000`).

## 10.6 Finding servers

- Seeds are a list of addresses built into the client.
- A PC server also searches people by name on its relay (the domain from `KOKSHA_RELAY_VIA`), even if there has been no exchange with it yet.
- `GET /federation/v0/peers` (02 §2.2) of the seeds and known servers.
- The signed list of the seeds (02 §2.4): the client takes it first, then `peers`, checks the candidates and picks a fast server with open registration (at random among nearly equally fast ones, so as not to gather everyone on one seed). PC servers are not listed: their registration is by a code.
