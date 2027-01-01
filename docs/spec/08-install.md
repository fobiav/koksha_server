# 8. Installing a server

The app installs a server on a VPS over SSH. What the app and the VPS agree on is the script `crates/deploy/install.sh` (crate `koksha-deploy`, shared by the server and the client). It can also be run by hand. Debian and Ubuntu are supported; root or a user with sudo is needed.

## 8.1 Running

The app feeds `bash -s` (as root) with `export INSTALL_…='…'` lines followed by the script. So secrets are not visible in the process list of the VPS.

| Variable | Value |
| --- | --- |
| `INSTALL_ACTION` | `install`, `update`, `auto`, `backup`, `status` |
| `INSTALL_ROOT` | Directory of the server, `/opt/koksha` by default |
| `INSTALL_DOMAIN` | Domain (addresses are `name@domain`). Without a domain of your own: `1-2-3-4.sslip.io` for the IP `1.2.3.4` |
| `INSTALL_NAME`, `INSTALL_REGISTRATION` | Name, registration mode (`invite` by default: a code is created) |
| `INSTALL_MODE` | `docker` (default: the server, Caddy and LiveKit in Docker Compose) or `systemd` (Caddy and LiveKit from packages) |
| `INSTALL_CADDY` | `on`: HTTPS through Caddy (Let's Encrypt), `off`: the server listens on `INSTALL_PORT` (LiveKit on 7880), HTTPS on `INSTALL_DOMAIN` is up to your own proxy; an example for it is written to `proxy.Caddyfile` |
| `INSTALL_VOICE` | `on`: LiveKit for calls on the same domain (`/rtc`, `/twirp`), UDP `INSTALL_LK_UDP_START`–`INSTALL_LK_UDP_END` (50000–50100) |
| `INSTALL_MEM_LIMIT` | Memory limit of the server (`150m`) |
| `INSTALL_AUTO_UPDATE` | `on` (default): the server updates itself at night (8.3), `off`: only by hand |
| `INSTALL_BINARY_URL` | Where to download the server program from. Empty: the latest release for the processor of the VPS (x86_64 or aarch64), its SHA-256 is verified |
| `INSTALL_IMAGE` | Your own Docker image to use instead of the released program |
| `INSTALL_SET_KOKSHA_…` | A server setting from the advanced mode: written to `.env` as `KOKSHA_…` (replaces the previous value). Only settings without `managed` in the schema `koksha_deploy::params` |

In Docker mode the program runs in the plain `alpine` image as an ordinary user; the program itself is in `bin/`, mounted read-only.

Before anything is changed, `install` checks that the ports it needs are free: 80 and 443 (or `INSTALL_PORT`), 7881/tcp and the UDP range of LiveKit. If one is busy, it stops and names the program that holds it. Other programs and containers are never touched.

With calls on, `install` and `update` raise the limits of the system's network buffers (`net.core.rmem_max`, `net.core.wmem_max`) to 5 MB in `/etc/sysctl.d/60-koksha.conf`: with the usual 200 KB the system drops packets of a stream before LiveKit reads them. A bigger limit that is already set stays. Where the VPS does not allow the change, the installation goes on without it.

If `.env` has `KOKSHA_RELAY=on` (a relay, 10 §10.4), the Caddyfile gets a global `on_demand_tls` with `ask` to `/relay/v0/allowed` and an `https://` site with on-demand certificates.

`install` saves the choices (mode, Caddy, voice, ports, image), nothing secret, in `install.conf`; `update` takes them from there, downloads the program and keeps the settings in `.env` (the invite code, LiveKit keys). `backup` stops the server while copying and puts `data` and `.env` in `backups/koksha-DATE.tar.gz` (the app downloads the archive over SFTP).

## 8.2 Progress

The script prints lines for the app to stdout, everything else is a log:

- `INSTALL_STEP <step>`: `check`, `deps`, `files`, `binary`, `start`, `wait`, `backup`, `done`;
- `INSTALL_RESULT <json>`: for `install`/`update`/`status`: `{url, domain, registration, invite, calls}`, for `backup`: `{backup, size}`;
- `INSTALL_ERROR <step> <text>`: an error, the exit status is not 0.

The step `wait` waits up to 3 minutes until `PUBLIC_URL/api/info` answers from outside (Caddy gets a certificate); with `INSTALL_CADDY=off` it asks `127.0.0.1:INSTALL_PORT`, because the proxy may be set up later. `INSTALL_DRY_RUN=1` is a check without apt, Docker and systemctl (tests run the script this way).

## 8.3 Automatic updates

With `INSTALL_AUTO_UPDATE=on` the systemd timer `koksha-update.timer` runs `autoupdate.sh` once a night, between 3 and 5 in the time zone of the VPS. It downloads `install.sh` of the latest release, verifies its SHA-256 and runs the action `auto`:

1. The checksum of the released program is compared with the installed one. If they are equal, nothing happens.
2. The new program is downloaded and verified while the server keeps working.
3. The server stops, the database and the previous program are copied to `backups/before-update.tar` (the copy of the last update is kept).
4. The new program starts and must answer `/api/info` within a minute and a half. If it does not, the previous program and the database are put back, the changed database is moved to `backups/failed-update`, and this release is not tried again.

Only the program is replaced: settings, Caddy, LiveKit and the Compose file stay as they are. An own image (`INSTALL_IMAGE`) or address (`INSTALL_BINARY_URL`) is never updated automatically. The log is in `journalctl -u koksha-update`; to turn updates off by hand: `systemctl disable --now koksha-update.timer`.
