# Koksha server

The server of [Koksha](https://github.com/fobiav/koksha), a free messenger with federation: private and group chats with end-to-end encryption, spaces with text and voice channels, calls and screen sharing. Anyone can run a server, and people on different servers talk to each other as if they were on one.

[Русский](docs/README.ru.md)

- One program and one SQLite file. It works on the smallest VPS: 1 CPU core and 1 GB of RAM.
- The server never sees messages, files or calls: clients encrypt them.
- An account can be moved to another server, and each account can have a backup server that takes over if the home one disappears.
- Everything is managed from the app: installation, updates, backups, settings and users.

## Install a server

You need a VPS with Debian or Ubuntu that you can reach over SSH. A domain is recommended but not required.

### From the app (easiest)

1. Install [Koksha](https://github.com/fobiav/koksha/releases) and open **Set up your own server** on the first screen.
2. Enter the server's IP address and the SSH password or key.
3. Enter your domain, or leave the one suggested by the app (it looks like `1-2-3-4.sslip.io` and needs no setup).
4. When the installation finishes, register on your server. The first registered user is its administrator. Other people come with one-time invites: "Invite a friend" in the app. The people you invite can invite others the same way, their guests cannot.

The app does not store the SSH password or key.

### By hand

```sh
curl -fsSLO https://raw.githubusercontent.com/fobiav/koksha_server/main/crates/deploy/install.sh
sudo INSTALL_DOMAIN=chat.example.org bash install.sh
```

The script installs Docker if needed, starts the server, Caddy (HTTPS certificates) and LiveKit (calls), and prints the server address and the invite code for the first account. Files are in `/opt/koksha`.

| Command | What it does |
| --- | --- |
| `sudo INSTALL_ACTION=update bash install.sh` | Updates to the latest release, settings are kept |
| `sudo INSTALL_ACTION=backup bash install.sh` | Makes an archive in `/opt/koksha/backups` |
| `sudo INSTALL_ACTION=status bash install.sh` | Checks that the server answers |

A new release is installed by itself at night; if it does not start, the previous one is put back. To turn this off, install with `INSTALL_AUTO_UPDATE=off` ([details](docs/spec/08-install.md#83-automatic-updates)).

All options are described in [docs/spec/08-install.md](docs/spec/08-install.md).

### Domain

Create an `A` record that points to the IP address of the VPS. User addresses look like `name@chat.example.org`, so the domain cannot be changed later without moving the accounts. If the server is going to be a relay for servers on home PCs, also create `*.chat.example.org` pointing to the same address.

### Ports

| Port | Used by |
| --- | --- |
| 80/tcp, 443/tcp, 443/udp | the app, other servers, certificates |
| 7881/tcp, 50000–50100/udp | calls |

The installer checks that these ports are free and names the program that holds a busy one. Other programs and containers on the VPS are not touched.

### If the VPS already has a web server

Ports 80 and 443 can belong to only one program, so Koksha has to work through the web server that is already there. Turn off **Own web server with HTTPS** in the advanced mode of the app (or set `INSTALL_CADDY=off`). The installer then writes a ready example for Caddy to `/opt/koksha/proxy.Caddyfile`: add it to the settings of your web server and reload it. For nginx the rules are the same: `/rtc*` and `/twirp*` go to port 7880, everything else to port 3000, with WebSocket allowed and `proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;`.

### Remove a server

```sh
cd /opt/koksha && sudo docker compose down -v && sudo rm -rf /opt/koksha
```

This deletes all data of the server. Make a backup first if you may need it.

## Settings

Most settings are changed in the app: **Settings → Server administration**. The rest are environment variables in `/opt/koksha/.env`; print them all with explanations:

```sh
koksha-server --env-template
```

## Development

```sh
cargo run -p koksha-server                 # http://localhost:3000/api/info
cargo test
cargo fmt --all && cargo clippy --all-targets -- -D warnings
```

- `crates/proto`: the protocol, types shared by the server, the client and federation.
- `crates/server`: the server.
- `crates/deploy`: the settings schema and the install script.
- `docs/spec`: the protocol in words.
- [ARCHITECTURE.md](ARCHITECTURE.md): how the code is organized.

Binaries for releases are built by GitHub Actions: push a tag like `v0.1.0`.

## License

[AGPL-3.0](LICENSE). If you change the server and let people use it over a network, you must give them your source code.
