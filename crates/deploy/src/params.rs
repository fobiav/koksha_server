//! Schema of server settings, described only here: the server reads its environment and prints an
//! `.env` template by it, the installer builds its advanced mode. A new setting is an entry here
//! and in [`PARAMS`], plus a field and parsing in the server's `config.rs`.

/// How a setting is shown and edited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamKind {
    Text,
    Number,
    /// `on` or `off`.
    Switch,
    Choice(&'static [&'static str]),
    Secret,
    /// Comma-separated values.
    List,
}

/// Description of one setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Param {
    /// Name of the environment variable.
    pub env: &'static str,
    /// Default value (as a string, like in `.env`).
    pub default: &'static str,
    /// Explanation for people.
    pub help: &'static str,
    /// Set by the installer, so advanced installation mode does not show it.
    pub managed: bool,
    pub kind: ParamKind,
    /// Can be changed from the administration panel in the app. The others are tied to files of the
    /// installer (Caddy, LiveKit) and only it changes them.
    pub panel: bool,
}

pub const BIND: Param = Param {
    env: "KOKSHA_BIND",
    default: "0.0.0.0:3000",
    help: "Address and port of the HTTP server",
    managed: true,
    kind: ParamKind::Text,
    panel: false,
};
pub const DATA_DIR: Param = Param {
    env: "KOKSHA_DATA_DIR",
    default: "./data",
    help: "Directory for the database and files",
    managed: true,
    kind: ParamKind::Text,
    panel: false,
};
pub const SERVER_NAME: Param = Param {
    env: "KOKSHA_NAME",
    default: "Koksha",
    help: "Server name shown to users",
    managed: false,
    kind: ParamKind::Text,
    panel: true,
};
pub const DOMAIN: Param = Param {
    env: "KOKSHA_DOMAIN",
    default: "localhost",
    help: "Domain in user addresses (name@domain)",
    managed: true,
    kind: ParamKind::Text,
    panel: false,
};
pub const PUBLIC_URL: Param = Param {
    env: "KOKSHA_PUBLIC_URL",
    default: "http://localhost:3000",
    help: "External API address announced in /.well-known/koksha",
    managed: true,
    kind: ParamKind::Text,
    panel: false,
};
pub const REGISTRATION: Param = Param {
    env: "KOKSHA_REGISTRATION",
    default: "open",
    help: "Registration: open, invite (with an invite code) or closed",
    managed: false,
    kind: ParamKind::Choice(&["open", "invite", "closed"]),
    panel: true,
};
pub const INVITE_CODE: Param = Param {
    env: "KOKSHA_INVITE_CODE",
    default: "",
    help: "Invite code for the first account in the invite mode; the next people come with one-time invites",
    managed: true,
    kind: ParamKind::Text,
    panel: true,
};

pub const FILE_MAX_MB: Param = Param {
    env: "KOKSHA_FILE_MAX_MB",
    default: "100",
    help: "Largest uploaded file, MB",
    managed: false,
    kind: ParamKind::Number,
    panel: true,
};

pub const FILE_QUOTA_MB: Param = Param {
    env: "KOKSHA_FILE_QUOTA_MB",
    default: "2048",
    help: "How many MB of files one person may upload in total; 0 — no limit",
    managed: false,
    kind: ParamKind::Number,
    panel: true,
};

pub const DISK_RESERVE_MB: Param = Param {
    env: "KOKSHA_DISK_RESERVE_MB",
    default: "1024",
    help: "How many MB of the disk stay free: below that new files are refused, messages keep working; 0 — no reserve",
    managed: false,
    kind: ParamKind::Number,
    panel: true,
};

pub const STUN: Param = Param {
    env: "KOKSHA_STUN",
    default: "stun.l.google.com:19302,stun.cloudflare.com:3478",
    help: "STUN servers for direct file transfer between clients (host:port, comma-separated); empty — local network only",
    managed: false,
    kind: ParamKind::List,
    panel: true,
};

pub const LIVEKIT_URL: Param = Param {
    env: "KOKSHA_LIVEKIT_URL",
    default: "",
    help: "External LiveKit address for calls (wss://…); empty — calls are off",
    managed: true,
    kind: ParamKind::Text,
    panel: false,
};
pub const LIVEKIT_KEY: Param = Param {
    env: "KOKSHA_LIVEKIT_KEY",
    default: "",
    help: "LiveKit API key",
    managed: true,
    kind: ParamKind::Text,
    panel: false,
};
pub const LIVEKIT_SECRET: Param = Param {
    env: "KOKSHA_LIVEKIT_SECRET",
    default: "",
    help: "LiveKit API secret",
    managed: true,
    kind: ParamKind::Secret,
    panel: false,
};

pub const CALL_MBIT: Param = Param {
    env: "KOKSHA_CALL_MBIT",
    default: "100",
    help: "Channel of the call server, Mbit/s: streams that go through it share this much and get a lower quality before it is full; 0 — no limit",
    managed: false,
    kind: ParamKind::Number,
    panel: true,
};

pub const ADMINS: Param = Param {
    env: "KOKSHA_ADMINS",
    default: "",
    help: "Names of server administrators, comma-separated: they manage the server from the app. Empty — the first registered user",
    managed: false,
    kind: ParamKind::List,
    panel: false,
};
pub const REPORTS_TO: Param = Param {
    env: "KOKSHA_REPORTS_TO",
    default: "",
    help: "Who gets reports about errors and suggestions from the app: a name on this server or an address name@domain. Everyone on this server may write to this person. Empty — a report can only be saved to a file",
    managed: false,
    kind: ParamKind::Text,
    panel: true,
};
pub const TELEGRAM_TOKEN: Param = Param {
    env: "KOKSHA_TELEGRAM_TOKEN",
    default: "",
    help: "Telegram bot token (from @BotFather): lets people import sticker packs by link. Empty — off",
    managed: false,
    kind: ParamKind::Secret,
    panel: true,
};

pub const SEEDS: Param = Param {
    env: "KOKSHA_SEEDS",
    default: "main.koksha.space,amster.koksha.space",
    help: "Servers to start getting to know the network from (comma-separated domains): this server learns about the others through them",
    managed: false,
    kind: ParamKind::List,
    panel: true,
};
pub const TELEGRAM_PROXY: Param = Param {
    env: "KOKSHA_TELEGRAM_PROXY",
    default: "",
    help: "Proxy for requests to Telegram when the server cannot reach it: socks5h://host:port or http://host:port (login and password allowed). Empty — direct",
    managed: false,
    kind: ParamKind::Secret,
    panel: true,
};
pub const TELEGRAM_SHARE: Param = Param {
    env: "KOKSHA_TELEGRAM_SHARE",
    default: "off",
    help: "Fetch Telegram sticker packs for other servers that have no bot or no access to Telegram: on or off",
    managed: false,
    kind: ParamKind::Switch,
    panel: true,
};

pub const EXTENSIONS: Param = Param {
    env: "KOKSHA_EXTENSIONS",
    default: "on",
    help: "A catalogue where users publish extensions of the app for everyone: on or off",
    managed: false,
    kind: ParamKind::Switch,
    panel: true,
};

pub const FEDERATION: Param = Param {
    env: "KOKSHA_FEDERATION",
    default: "on",
    help: "Federation with other servers: on or off",
    managed: false,
    kind: ParamKind::Switch,
    panel: true,
};
pub const FEDERATION_DENY: Param = Param {
    env: "KOKSHA_FEDERATION_DENY",
    default: "",
    help: "Blocked servers (comma-separated domains)",
    managed: false,
    kind: ParamKind::List,
    panel: true,
};
pub const FEDERATION_ALLOW: Param = Param {
    env: "KOKSHA_FEDERATION_ALLOW",
    default: "",
    help: "If not empty, federate only with these servers (comma-separated domains)",
    managed: false,
    kind: ParamKind::List,
    panel: true,
};
pub const TRUSTED: Param = Param {
    env: "KOKSHA_TRUSTED",
    default: "",
    help: "Trusted servers, usually your own ones (comma-separated domains): no request limits between them, they are the first choice for backup copies and share stickers from Telegram",
    managed: false,
    kind: ParamKind::List,
    panel: true,
};
pub const FEDERATION_PEERS: Param = Param {
    env: "KOKSHA_FEDERATION_PEERS",
    default: "on",
    help: "List known servers in /federation/v0/peers (helps pick a server at registration): on or off",
    managed: false,
    kind: ParamKind::Switch,
    panel: true,
};

pub const MIRRORS: Param = Param {
    env: "KOKSHA_MIRRORS",
    default: "on",
    help: "Keep copies of accounts from other servers (be a backup server): on or off",
    managed: false,
    kind: ParamKind::Switch,
    panel: true,
};

pub const RELAY: Param = Param {
    env: "KOKSHA_RELAY",
    default: "off",
    help: "Be a relay for servers on home PCs without a public IP (spec 10): on or off. Needs Caddy with on-demand certificates",
    managed: false,
    kind: ParamKind::Switch,
    panel: false,
};
pub const RELAY_DOMAIN: Param = Param {
    env: "KOKSHA_RELAY_DOMAIN",
    default: "",
    help: "Relay domain: servers behind it get addresses pc-….<domain>. Empty — the server's own domain (needs a DNS record *.<domain>; sslip.io already has one)",
    managed: false,
    kind: ParamKind::Text,
    panel: false,
};
pub const RELAY_MAX: Param = Param {
    env: "KOKSHA_RELAY_MAX",
    default: "50",
    help: "How many servers may work through this relay at once",
    managed: false,
    kind: ParamKind::Number,
    panel: true,
};
pub const RELAY_VIA: Param = Param {
    env: "KOKSHA_RELAY_VIA",
    default: "",
    help: "Work through a relay (for a server on a PC): its address, for example https://koksha.space. The server's domain is then pc-….<relay domain>",
    managed: true,
    kind: ParamKind::Text,
    panel: false,
};
pub const DIRECTORY: Param = Param {
    env: "KOKSHA_DIRECTORY",
    default: "off",
    help: "Publish a signed list of servers with open registration (spec 02 §2.4): on or off. Needed on the seed servers built into the client",
    managed: false,
    kind: ParamKind::Switch,
    panel: true,
};
pub const DIRECT: Param = Param {
    env: "KOKSHA_DIRECT",
    default: "off",
    help: "Server on a PC behind a relay: forward port 443 on the router (UPnP or NAT-PMP) and accept requests directly (spec 10 §10.3): on or off",
    managed: true,
    kind: ParamKind::Switch,
    panel: false,
};
pub const DIRECT_PORT: Param = Param {
    env: "KOKSHA_DIRECT_PORT",
    default: "0",
    help: "Local HTTPS port for direct access (0 — pick a free one)",
    managed: true,
    kind: ParamKind::Number,
    panel: false,
};

/// All settings in order.
pub const PARAMS: &[Param] = &[
    BIND,
    DATA_DIR,
    SERVER_NAME,
    DOMAIN,
    PUBLIC_URL,
    REGISTRATION,
    INVITE_CODE,
    FILE_MAX_MB,
    FILE_QUOTA_MB,
    DISK_RESERVE_MB,
    STUN,
    LIVEKIT_URL,
    LIVEKIT_KEY,
    LIVEKIT_SECRET,
    CALL_MBIT,
    ADMINS,
    REPORTS_TO,
    TELEGRAM_TOKEN,
    TELEGRAM_PROXY,
    TELEGRAM_SHARE,
    EXTENSIONS,
    SEEDS,
    FEDERATION,
    FEDERATION_DENY,
    FEDERATION_ALLOW,
    TRUSTED,
    FEDERATION_PEERS,
    MIRRORS,
    RELAY,
    RELAY_DOMAIN,
    RELAY_MAX,
    RELAY_VIA,
    DIRECTORY,
    DIRECT,
    DIRECT_PORT,
];
