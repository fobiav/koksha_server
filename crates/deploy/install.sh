#!/usr/bin/env bash
# Installs, updates and backs up a Koksha server on Linux (Debian, Ubuntu).
#
# The app runs this script over SSH (spec 08): it puts `export INSTALL_*` lines before the
# script and feeds everything to `bash -s`, so secrets are not visible in the process list.
# It can also be run by hand: INSTALL_DOMAIN=chat.example.org bash install.sh
# Progress is printed as lines for the app:
#   INSTALL_STEP <step>          a step has started
#   INSTALL_RESULT <json>        the outcome
#   INSTALL_ERROR <step> <text>  an error (the exit status is not 0)
# Everything else is a log for people.
set -euo pipefail

# Choices made at installation (mode, Caddy, voice, ports…) are saved in install.conf;
# an update takes them from there, explicit INSTALL_* values win.
CONF="${INSTALL_ROOT:-/opt/koksha}/install.conf"
if [ "${INSTALL_ACTION:-install}" != install ] && [ -f "$CONF" ]; then
  # shellcheck disable=SC1090
  . "$CONF"
fi

ACTION="${INSTALL_ACTION:-install}"          # install | update | auto | backup | status
ROOT="${INSTALL_ROOT:-/opt/koksha}"
MODE="${INSTALL_MODE:-docker}"               # docker | systemd
DOMAIN="${INSTALL_DOMAIN:-}"
NAME="${INSTALL_NAME:-Koksha}"
REGISTRATION="${INSTALL_REGISTRATION:-invite}"
RELEASES="${INSTALL_RELEASES:-https://github.com/fobiav/koksha_server/releases/latest/download}"
BINARY_URL="${INSTALL_BINARY_URL:-}"         # empty: the latest release for this processor
IMAGE="${INSTALL_IMAGE:-}"                   # your own Docker image instead of the release
CADDY="${INSTALL_CADDY:-on}"                 # on: HTTPS through Caddy; off: your own proxy
VOICE="${INSTALL_VOICE:-on}"                 # on: LiveKit for calls
PORT="${INSTALL_PORT:-3000}"                 # server port on the host when INSTALL_CADDY=off
MEM_LIMIT="${INSTALL_MEM_LIMIT:-150m}"
AUTO_UPDATE="${INSTALL_AUTO_UPDATE:-on}"     # on: check for a new release every night
LK_UDP_START="${INSTALL_LK_UDP_START:-50000}"
LK_UDP_END="${INSTALL_LK_UDP_END:-50100}"
UDP_BUFFER=5000000                           # bytes, what LiveKit asks for
DRY_RUN="${INSTALL_DRY_RUN:-}"               # 1: only files, no apt/docker/systemctl

STEP="check"
step() { STEP="$1"; echo "INSTALL_STEP $1"; }
fail() { echo "INSTALL_ERROR $STEP $*"; exit 1; }
trap 'echo "INSTALL_ERROR $STEP a command failed (line $LINENO)"' ERR
run() { if [ -n "$DRY_RUN" ]; then echo "(dry run) $*"; else "$@"; fi; }
rand() { head -c "$1" /dev/urandom | od -An -tx1 | tr -d ' \n'; }
json_str() { printf '"%s"' "$(printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g')"; }

# A value from .env (empty if there is none).
env_get() { [ -f "$ROOT/.env" ] && sed -n "s/^$1=//p" "$ROOT/.env" | tail -n1 || true; }
# Add to .env unless the setting is there already (an update keeps what is set).
env_default() { [ -n "$(env_get "$1")" ] || echo "$1=$2" >>"$ROOT/.env"; }
# Set a value in .env (replace or add).
env_set() {
  local tmp="$ROOT/.env.tmp"
  { grep -v "^$1=" "$ROOT/.env" || true; echo "$1=$2"; } >"$tmp"
  chmod 600 "$tmp"
  mv "$tmp" "$ROOT/.env"
}

# Your own proxy reaches the server here: a proxy in Docker cannot use 127.0.0.1.
proxy_host() { if [ "$MODE" = docker ]; then echo 172.17.0.1; else echo 127.0.0.1; fi; }

# Who listens on a port: the program's name, "?" if unknown, nothing if the port is free.
port_owner() {
  local line
  line="$(ss -Hln"$1"p "$2" 2>/dev/null | head -n1)" || true
  [ -n "$line" ] || return 0
  sed -n 's/.*users:(("\([^"]*\)".*/\1/p' <<<"$line" | grep . || echo "?"
}

# Stops the installation before anything is changed if another program holds a needed port.
check_ports() {
  command -v ss >/dev/null || return 0
  local port owner tcp=()
  if [ "$CADDY" = on ]; then
    tcp+=(80 443)
    [ "$MODE" = systemd ] && tcp+=(3000)
  else
    tcp+=("$PORT")
  fi
  if [ "$VOICE" = on ]; then
    tcp+=(7881)
    if [ "$CADDY" = off ] || [ "$MODE" = systemd ]; then tcp+=(7880); fi
  fi
  for port in "${tcp[@]}"; do
    owner="$(port_owner t "sport = :$port")"
    [ -z "$owner" ] || fail "port $port/tcp is already in use by another program ($owner)"
  done
  if [ "$VOICE" = on ]; then
    owner="$(port_owner u "sport >= :$LK_UDP_START and sport <= :$LK_UDP_END")"
    [ -z "$owner" ] || fail "a port in $LK_UDP_START-$LK_UDP_END/udp is already in use by another program ($owner)"
  fi
}

check() {
  step check
  [ -n "$DRY_RUN" ] || [ "$(id -u)" = 0 ] || fail "root rights are needed (sudo)"
  case "$MODE" in docker | systemd) ;; *) fail "INSTALL_MODE: docker or systemd" ;; esac
  if [ "$ACTION" = install ]; then
    [ -n "$DOMAIN" ] || fail "no domain is given (INSTALL_DOMAIN)"
    case "$REGISTRATION" in open | invite | closed) ;; *) fail "INSTALL_REGISTRATION: open, invite or closed" ;; esac
  elif [ ! -f "$ROOT/.env" ]; then
    fail "the server is not installed in $ROOT"
  else
    DOMAIN="$(env_get KOKSHA_DOMAIN)"
  fi
  if [ -z "$DRY_RUN" ] && [ "$ACTION" = install ] && ! command -v apt-get >/dev/null; then
    fail "only Debian and Ubuntu are supported (no apt-get)"
  fi
  # A repeated installation finds its own programs on these ports.
  if [ "$ACTION" = install ] && [ ! -f "$CONF" ] && [ "${INSTALL_CHECK_PORTS:-$([ -n "$DRY_RUN" ] || echo on)}" = on ]; then
    check_ports
  fi
}

deps() {
  step deps
  run apt-get update -qq
  run apt-get install -y -qq curl ca-certificates tar >/dev/null
  if [ "$MODE" = docker ]; then
    if [ -n "$DRY_RUN" ] || ! command -v docker >/dev/null; then
      run sh -c 'curl -fsSL https://get.docker.com | sh'
    elif ! docker compose version >/dev/null 2>&1; then
      apt-get install -y -qq docker-compose-plugin >/dev/null 2>&1 ||
        apt-get install -y -qq docker-compose-v2 >/dev/null
    fi
  else
    [ "$CADDY" = on ] && run apt-get install -y -qq caddy >/dev/null
    [ "$VOICE" = on ] && run sh -c 'curl -sSL https://get.livekit.io | bash'
  fi
  return 0
}

write_env() {
  mkdir -p "$ROOT/data"
  touch "$ROOT/.env"
  chmod 600 "$ROOT/.env"
  local data="/data"
  [ "$MODE" = systemd ] && data="$ROOT/data"
  env_default KOKSHA_BIND "0.0.0.0:3000"
  [ "$MODE" = systemd ] && [ "$CADDY" = off ] && env_default KOKSHA_BIND "0.0.0.0:$PORT"
  env_default KOKSHA_DATA_DIR "$data"
  env_default KOKSHA_NAME "$NAME"
  env_default KOKSHA_DOMAIN "$DOMAIN"
  env_default KOKSHA_PUBLIC_URL "https://$DOMAIN"
  env_default KOKSHA_REGISTRATION "$REGISTRATION"
  [ "$REGISTRATION" = invite ] && env_default KOKSHA_INVITE_CODE "$(rand 6)"
  if [ "$VOICE" = on ]; then
    env_default KOKSHA_LIVEKIT_URL "wss://$DOMAIN"
    env_default KOKSHA_LIVEKIT_KEY "kok$(rand 6)"
    env_default KOKSHA_LIVEKIT_SECRET "$(rand 24)"
  fi
  # Settings of the advanced mode: INSTALL_SET_KOKSHA_X=value → KOKSHA_X in .env.
  local v name
  for v in $(compgen -v INSTALL_SET_); do
    name="${v#INSTALL_SET_}"
    [[ "$name" =~ ^KOKSHA_[A-Z0-9_]+$ ]] || fail "invalid setting name: $name"
    env_set "$name" "${!v}"
  done
  return 0
}

write_livekit_config() {
  cat >"$ROOT/livekit.yaml" <<YAML
# LiveKit for Koksha calls (written by the installer).
port: 7880
rtc:
  tcp_port: 7881
  port_range_start: $LK_UDP_START
  port_range_end: $LK_UDP_END
  use_external_ip: true
keys:
  $(env_get KOKSHA_LIVEKIT_KEY): $(env_get KOKSHA_LIVEKIT_SECRET)
YAML
  chmod 600 "$ROOT/livekit.yaml"
}

# The system drops call packets when the receive buffer is small, and LiveKit cannot have a bigger one
# than the system allows. A bigger limit set by the owner stays.
write_sysctl() {
  local key now
  {
    echo "# Network buffers for Koksha calls (written by the installer)."
    for key in net.core.rmem_max net.core.wmem_max; do
      now="$(sysctl -n "$key" 2>/dev/null || echo 0)"
      echo "$key = $((now > UDP_BUFFER ? now : UDP_BUFFER))"
    done
  } >"$ROOT/sysctl.conf"
}

write_caddyfile() {
  local file="$1" app="$2" lk="$3"
  {
    echo "# HTTPS for Koksha (written by the installer)."
    if [ "$(env_get KOKSHA_RELAY)" = on ]; then
      # Relay (spec 10 §10.4): certificates for pc-….<domain> on demand, only for
      # servers with an open tunnel (the server answers the ask request).
      echo "{"
      echo "	on_demand_tls {"
      echo "		ask http://$app/relay/v0/allowed"
      echo "	}"
      echo "}"
      echo "https:// {"
      echo "	tls {"
      echo "		on_demand"
      echo "	}"
      echo "	reverse_proxy $app"
      echo "}"
    fi
    echo "$DOMAIN {"
    echo "	encode zstd gzip"
    if [ "$VOICE" = on ]; then
      echo "	@livekit path /rtc* /twirp*"
      echo "	reverse_proxy @livekit $lk"
    fi
    echo "	reverse_proxy $app"
    echo "}"
  } >"$file"
}

write_compose() {
  {
    echo "# Koksha server (written by the installer, which overwrites this file when run again)."
    echo "services:"
    echo "  koksha:"
    if [ -n "$IMAGE" ]; then
      echo "    image: $IMAGE"
    else
      echo "    image: alpine:3"
      echo "    command: /opt/koksha/koksha-server"
      echo "    user: \"10001:10001\""
    fi
    echo "    restart: unless-stopped"
    echo "    env_file: .env"
    echo "    volumes:"
    [ -n "$IMAGE" ] || echo "      - ./bin:/opt/koksha:ro"
    echo "      - ./data:/data"
    echo "    mem_limit: $MEM_LIMIT"
    if [ "$CADDY" = off ]; then
      echo "    ports:"
      echo "      - \"$PORT:3000\""
    fi
    if [ "$CADDY" = on ]; then
      echo "  caddy:"
      echo "    image: caddy:2-alpine"
      echo "    restart: unless-stopped"
      echo "    ports:"
      echo "      - \"80:80\""
      echo "      - \"443:443\""
      echo "      - \"443:443/udp\""
      echo "    volumes:"
      echo "      - ./Caddyfile:/etc/caddy/Caddyfile:ro"
      echo "      - caddy_data:/data"
      echo "      - caddy_config:/config"
      echo "    mem_limit: 64m"
    fi
    if [ "$VOICE" = on ]; then
      echo "  livekit:"
      echo "    image: livekit/livekit-server:latest"
      echo "    restart: unless-stopped"
      echo "    command: --config /etc/livekit.yaml"
      echo "    volumes:"
      echo "      - ./livekit.yaml:/etc/livekit.yaml:ro"
      echo "    ports:"
      [ "$CADDY" = off ] && echo "      - \"7880:7880\""
      echo "      - \"7881:7881\""
      echo "      - \"$LK_UDP_START-$LK_UDP_END:$LK_UDP_START-$LK_UDP_END/udp\""
    fi
    if [ "$CADDY" = on ]; then
      echo "volumes:"
      echo "  caddy_data:"
      echo "  caddy_config:"
    fi
  } >"$ROOT/docker-compose.yml"
}

write_units() {
  local dir="$ROOT/systemd"
  mkdir -p "$dir"
  cat >"$dir/koksha.service" <<UNIT
[Unit]
Description=Koksha server
After=network-online.target

[Service]
User=koksha
EnvironmentFile=$ROOT/.env
WorkingDirectory=$ROOT
ExecStart=$ROOT/bin/koksha-server
Restart=always
MemoryMax=${MEM_LIMIT^^}

[Install]
WantedBy=multi-user.target
UNIT
  if [ "$VOICE" = on ]; then
    cat >"$dir/koksha-livekit.service" <<UNIT
[Unit]
Description=LiveKit for Koksha
After=network-online.target

[Service]
ExecStart=/usr/local/bin/livekit-server --config $ROOT/livekit.yaml
Restart=always

[Install]
WantedBy=multi-user.target
UNIT
  fi
}

save_conf() {
  {
    echo "# Choices of the Koksha installer (nothing secret). Changed by installing again."
    for v in INSTALL_MODE INSTALL_IMAGE INSTALL_BINARY_URL INSTALL_CADDY INSTALL_VOICE INSTALL_PORT INSTALL_MEM_LIMIT \
      INSTALL_LK_UDP_START INSTALL_LK_UDP_END INSTALL_AUTO_UPDATE; do
      local val
      case "$v" in
        INSTALL_MODE) val="$MODE" ;; INSTALL_IMAGE) val="$IMAGE" ;; INSTALL_BINARY_URL) val="$BINARY_URL" ;;
        INSTALL_CADDY) val="$CADDY" ;; INSTALL_VOICE) val="$VOICE" ;; INSTALL_PORT) val="$PORT" ;;
        INSTALL_MEM_LIMIT) val="$MEM_LIMIT" ;; INSTALL_LK_UDP_START) val="$LK_UDP_START" ;;
        INSTALL_LK_UDP_END) val="$LK_UDP_END" ;; INSTALL_AUTO_UPDATE) val="$AUTO_UPDATE" ;;
      esac
      # shellcheck disable=SC2016 # the file gets ${…} literally
      printf '[ -n "${%s:-}" ] || %s=%s\n' "$v" "$v" "$(printf '%q' "$val")"
    done
  } >"$CONF"
}

files() {
  step files
  mkdir -p "$ROOT"
  [ "$ACTION" = install ] && save_conf
  write_env
  if [ "$VOICE" = on ]; then
    write_livekit_config
    write_sysctl
  fi
  if [ "$MODE" = docker ]; then
    write_compose
    [ "$CADDY" = on ] && write_caddyfile "$ROOT/Caddyfile" koksha:3000 livekit:7880
    [ -z "$DRY_RUN" ] && chown -R 10001:10001 "$ROOT/data"
  else
    write_units
    [ "$CADDY" = on ] && write_caddyfile "$ROOT/Caddyfile" "127.0.0.1:3000" "127.0.0.1:7880"
  fi
  # Nothing reads this file: it is a ready example for your own proxy.
  [ "$CADDY" = off ] && write_caddyfile "$ROOT/proxy.Caddyfile" "$(proxy_host):$PORT" "$(proxy_host):7880"
  return 0
}

# Downloads the server program to bin/koksha-server.new: from INSTALL_BINARY_URL or the latest
# release (with its checksum).
download() {
  local url="$BINARY_URL" new="$ROOT/bin/koksha-server.new" sum
  mkdir -p "$ROOT/bin"
  [ -n "$url" ] || url="$RELEASES/$(release_file)"
  run curl -fsSL --retry 3 -o "$new" "$url" || fail "could not download $url"
  if [ -z "$BINARY_URL" ] && [ -z "$DRY_RUN" ]; then
    sum="$(curl -fsSL --retry 3 "$url.sha256" | cut -d' ' -f1)" || fail "could not download $url.sha256"
    echo "$sum  $new" | sha256sum -c --quiet - || fail "the downloaded program is damaged"
  fi
  run chmod 755 "$new"
}

# The name of the released program for this processor.
release_file() {
  case "$(uname -m)" in
    x86_64) echo koksha-server-linux-x86_64 ;;
    aarch64) echo koksha-server-linux-aarch64 ;;
    *) echo "koksha-server-linux-$(uname -m)" ;;
  esac
}

binary() {
  if [ "$MODE" = docker ] && [ -n "$IMAGE" ]; then return 0; fi
  step binary
  if [ -z "$BINARY_URL" ]; then
    case "$(uname -m)" in x86_64 | aarch64) ;; *) fail "no ready program for the processor $(uname -m), set INSTALL_BINARY_URL" ;; esac
  fi
  download
  run mv "$ROOT/bin/koksha-server.new" "$ROOT/bin/koksha-server"
}

# Automatic updates are only for the released program: an own image or address is updated by hand.
auto_enabled() { [ "$AUTO_UPDATE" = on ] && [ -z "$IMAGE" ] && [ -z "$BINARY_URL" ]; }

# Turns the nightly check on or off. The timer runs autoupdate.sh, which takes this script from
# the latest release and runs its `auto` action, so the script itself stays fresh too.
schedule() {
  local dir="$ROOT/systemd" name=koksha-update
  if ! auto_enabled; then
    [ ! -f "$dir/$name.timer" ] || run systemctl disable --now "$name.timer"
    return 0
  fi
  mkdir -p "$dir" "$ROOT/release"
  cat >"$ROOT/autoupdate.sh" <<SCRIPT
#!/usr/bin/env bash
# Updates the Koksha server if there is a new release (written by the installer).
set -euo pipefail
cd "$ROOT/release"
curl -fsSL --retry 3 -o install.sh "$RELEASES/install.sh"
curl -fsSL --retry 3 -o install.sh.sha256 "$RELEASES/install.sh.sha256"
sha256sum -c --quiet install.sh.sha256
INSTALL_ACTION=auto INSTALL_ROOT="$ROOT" bash install.sh
SCRIPT
  chmod 755 "$ROOT/autoupdate.sh"
  cat >"$dir/$name.service" <<UNIT
[Unit]
Description=Update of the Koksha server
Wants=network-online.target
After=network-online.target

[Service]
Type=oneshot
ExecStart=$ROOT/autoupdate.sh
UNIT
  cat >"$dir/$name.timer" <<UNIT
[Unit]
Description=Nightly update check of the Koksha server

[Timer]
OnCalendar=*-*-* 03:00
RandomizedDelaySec=2h

[Install]
WantedBy=timers.target
UNIT
  run cp "$dir/$name.service" "$dir/$name.timer" /etc/systemd/system/
  run systemctl daemon-reload
  run systemctl enable --now "$name.timer"
}

# Opens the ports if ufw is on.
firewall() {
  [ -z "$DRY_RUN" ] && command -v ufw >/dev/null && grep -q "Status: active" <<<"$(ufw status)" || return 0
  if [ "$CADDY" = on ]; then ufw allow 80/tcp; ufw allow 443; fi
  if [ "$VOICE" = on ]; then
    ufw allow 7881/tcp
    ufw allow "$LK_UDP_START:$LK_UDP_END/udp"
  fi
}

# Some virtual machines (containers of the host) may not change these limits: calls work without it.
network_buffers() {
  [ "$VOICE" = on ] || return 0
  run cp "$ROOT/sysctl.conf" /etc/sysctl.d/60-koksha.conf
  run sysctl -q -p /etc/sysctl.d/60-koksha.conf || echo "the network buffers could not be changed"
}

start() {
  step start
  firewall >/dev/null
  network_buffers
  if [ "$MODE" = docker ]; then
    run docker compose -f "$ROOT/docker-compose.yml" pull -q
    run docker compose -f "$ROOT/docker-compose.yml" up -d --remove-orphans --force-recreate
  else
    id koksha >/dev/null 2>&1 || run useradd --system --home "$ROOT" --shell /usr/sbin/nologin koksha
    run chown -R koksha: "$ROOT/data"
    run cp "$ROOT"/systemd/*.service /etc/systemd/system/
    if [ "$CADDY" = on ]; then
      run cp "$ROOT/Caddyfile" /etc/caddy/Caddyfile
      run systemctl reload-or-restart caddy
    fi
    run systemctl daemon-reload
    run systemctl enable --now koksha
    run systemctl restart koksha
    if [ "$VOICE" = on ]; then
      # Its settings and the buffers are read at the start.
      run systemctl enable koksha-livekit
      run systemctl restart koksha-livekit
    fi
  fi
  return 0
}

# Waits until the server answers from outside (Caddy may take a minute to get a certificate).
# Behind your own proxy it is asked directly: the proxy may be set up later.
wait_ready() {
  step wait
  [ -z "$DRY_RUN" ] || return 0
  local url
  url="$(env_get KOKSHA_PUBLIC_URL)/api/info"
  [ "$CADDY" = on ] || url="http://127.0.0.1:$PORT/api/info"
  for _ in $(seq 1 60); do
    if curl -fsS --max-time 5 "$url" >/dev/null 2>&1; then return 0; fi
    sleep 3
  done
  fail "the server did not answer at $url within 3 minutes"
}

result() {
  step "done"
  local invite
  invite="$(env_get KOKSHA_INVITE_CODE)"
  printf 'INSTALL_RESULT {"url":%s,"domain":%s,"registration":%s,"invite":%s,"calls":%s}\n' \
    "$(json_str "$(env_get KOKSHA_PUBLIC_URL)")" "$(json_str "$DOMAIN")" \
    "$(json_str "$(env_get KOKSHA_REGISTRATION)")" "$(json_str "$invite")" \
    "$([ -n "$(env_get KOKSHA_LIVEKIT_URL)" ] && echo true || echo false)"
}

# Stops or starts only the server; Caddy and LiveKit keep working.
app() {
  if [ "$MODE" = docker ]; then
    run docker compose -f "$ROOT/docker-compose.yml" "$1" koksha
  else
    run systemctl "$1" koksha
  fi
}

backup() {
  step backup
  local dir="$ROOT/backups" file
  file="$dir/koksha-$(date +%Y%m%d-%H%M%S).tar.gz"
  mkdir -p "$dir"
  # The SQLite database is copied consistently only while the server is stopped.
  app stop
  tar -czf "$file" -C "$ROOT" data .env
  app start
  chmod 600 "$file"
  step "done"
  printf 'INSTALL_RESULT {"backup":%s,"size":%s}\n' "$(json_str "$file")" "$(stat -c %s "$file")"
}

# Whether the server itself answers (without Caddy and the network), within a minute and a half.
app_ready() {
  local port=3000
  if [ "$CADDY" = off ]; then port="$PORT"; fi
  for _ in $(seq 1 30); do
    if [ "$MODE" = docker ]; then
      docker compose -f "$ROOT/docker-compose.yml" exec -T koksha \
        wget -q -T 5 -O /dev/null http://127.0.0.1:3000/api/info >/dev/null 2>&1 && return 0
    else
      curl -fsS --max-time 5 "http://127.0.0.1:$port/api/info" >/dev/null 2>&1 && return 0
    fi
    sleep "${INSTALL_WAIT:-3}"
  done
  return 1
}

# The nightly update: only the program is replaced. The database and the program are copied first;
# if the new program does not answer, both are put back, and this release is not tried again.
# Nothing is deleted here: the changed database is moved to backups/failed-update.
auto() {
  local bin="$ROOT/bin/koksha-server" failed="$ROOT/bin/failed.sha256" copy="$ROOT/backups/before-update.tar"
  local new files
  if ! auto_enabled; then echo "automatic updates are off"; return 0; fi
  step binary
  new="$(curl -fsSL --retry 3 "$RELEASES/$(release_file).sha256" | cut -d' ' -f1)" || fail "could not download the checksum"
  if [ "$new" = "$(sha256sum "$bin" | cut -d' ' -f1)" ]; then echo "the latest release is installed"; return 0; fi
  if [ "$new" = "$(cat "$failed" 2>/dev/null || true)" ]; then echo "this release did not start last time"; return 0; fi
  download
  step backup
  mkdir -p "$ROOT/backups"
  touch "$copy"
  chmod 600 "$copy"
  app stop
  files=("$ROOT"/data/koksha.db*)
  if ! tar --numeric-owner -cf "$copy" -C "$ROOT" bin/koksha-server "${files[@]/#"$ROOT/"/}"; then
    app start
    fail "could not copy the database, the server was not updated"
  fi
  step start
  mv "$bin.new" "$bin"
  app start || true
  step wait
  if ! app_ready; then
    echo "$new" >"$failed"
    app stop || true
    mkdir -p "$ROOT/backups/failed-update"
    mv -f "$ROOT"/data/koksha.db* "$ROOT/backups/failed-update/"
    tar --numeric-owner -xpf "$copy" -C "$ROOT"
    app start
    fail "the new release did not start, the previous one is back"
  fi
  result
}

case "$ACTION" in
  install) check; deps; files; binary; start; schedule; wait_ready; result ;;
  update) check; files; binary; start; schedule; wait_ready; result ;;
  auto) check; auto ;;
  backup) check; backup ;;
  status) check; wait_ready; result ;;
  *) fail "INSTALL_ACTION: install, update, auto, backup or status" ;;
esac
