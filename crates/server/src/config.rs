//! Server settings.
//!
//! The schema [`PARAMS`] is the only description of settings (crate `koksha-deploy`, shared with
//! the client). The environment is read by it, the `.env` template is printed by it (`koksha-server
//! --env-template`) and the installer's advanced mode is built by it. A new setting is an entry in
//! `koksha_deploy::params`, a field in [`Config`] and parsing in [`Config::from_lookup`].

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;

use koksha_proto::discovery::RegistrationMode;
use koksha_proto::user::{address, normalize_username, split_address};

pub use koksha_deploy::params::*;

/// Connection to LiveKit (calls, spec 07).
#[derive(Debug, Clone)]
pub struct LivekitConfig {
    pub url: String,
    pub key: String,
    pub secret: String,
}

/// Federation (spec 04).
#[derive(Debug, Clone, Default)]
pub struct FederationConfig {
    pub enabled: bool,
    /// Blocked domains (lowercase).
    pub deny: Vec<String>,
    /// If not empty, only these domains.
    pub allow: Vec<String>,
    /// Trusted domains (spec 04 §4.8): usually the owner's other servers.
    pub trusted: Vec<String>,
    /// Publish the list of known servers.
    pub publish_peers: bool,
}

/// Settings ready to use.
#[derive(Debug, Clone)]
pub struct Config {
    pub bind: SocketAddr,
    pub data_dir: PathBuf,
    pub server_name: String,
    pub domain: String,
    pub public_url: String,
    pub registration: RegistrationMode,
    pub invite_code: Option<String>,
    /// Largest file size, bytes.
    pub file_max_bytes: u64,
    /// How many bytes of files one person can upload; 0 — no limit.
    pub file_quota_bytes: u64,
    /// Free disk space that files never take, bytes.
    pub disk_reserve_bytes: u64,
    /// STUN servers `host:port` for P2P file transfer (spec 03 §3.11).
    pub stun: Vec<String>,
    /// How much streams of calls may take of the channel, kbit/s; `None`: no limit.
    pub call_kbps: Option<u32>,
    /// Names of server administrators; empty — the first registered user.
    pub admins: Vec<String>,
    /// Address of the person who gets reports from the app (spec 03 §3.2.1).
    pub reports_to: Option<String>,
    /// Telegram bot for importing stickers.
    pub telegram_token: Option<String>,
    /// Proxy for requests to Telegram.
    pub telegram_proxy: Option<String>,
    /// Fetch Telegram packs for other servers.
    pub telegram_share: bool,
    /// Users may publish extensions (spec 03 §3.13).
    pub extensions: bool,
    /// Servers to start getting to know the network from.
    pub seeds: Vec<String>,
    /// `None`: calls are off.
    pub livekit: Option<LivekitConfig>,
    pub federation: FederationConfig,
    /// Accept account mirrors of other servers (spec 09 §9.3).
    pub mirrors: bool,
    /// `Some`: this server is a relay for servers on PCs (spec 10 §10.4).
    pub relay: Option<RelayConfig>,
    /// Address of the relay this server works through (a server on a PC).
    pub relay_via: Option<String>,
    /// `Some(port)`: try direct access through the router (spec 10 §10.3); the port is the local
    /// HTTPS port, 0 — pick a free one.
    pub direct: Option<u16>,
    /// Publish a signed server list (spec 02 §2.4).
    pub directory: bool,
    /// Setting values as they were read: the administrator's choices go on top of them.
    raw: BTreeMap<&'static str, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayConfig {
    /// Relay domain: servers behind it have addresses `pc-….<domain>`.
    pub domain: String,
    /// How many tunnels at once.
    pub max: usize,
}

#[derive(Debug, thiserror::Error)]
#[error("setting {env}: {reason}")]
pub struct ConfigError {
    pub env: &'static str,
    pub reason: String,
}

impl Config {
    /// Reads settings from environment variables.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Reads settings through a lookup function (a map in tests).
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let get = |p: Param| lookup(p.env).unwrap_or_else(|| p.default.to_owned());
        let bad = |p: Param, reason: &str| ConfigError {
            env: p.env,
            reason: reason.to_owned(),
        };

        let registration = match get(REGISTRATION).trim() {
            "open" => RegistrationMode::Open,
            "invite" => RegistrationMode::Invite,
            "closed" => RegistrationMode::Closed,
            _ => return Err(bad(REGISTRATION, "open, invite or closed expected")),
        };
        let invite_code = Some(get(INVITE_CODE).trim().to_owned()).filter(|s| !s.is_empty());
        if registration == RegistrationMode::Invite && invite_code.is_none() {
            return Err(bad(INVITE_CODE, "the invite mode needs an invite code"));
        }
        let domain = get(DOMAIN).trim().to_ascii_lowercase();
        if domain.is_empty() || domain.contains(['@', '/', ' ']) {
            return Err(bad(DOMAIN, "a domain like example.org expected"));
        }

        let file_max_mb: u64 = get(FILE_MAX_MB)
            .trim()
            .parse()
            .ok()
            .filter(|&n| (1..=10_240).contains(&n))
            .ok_or_else(|| bad(FILE_MAX_MB, "a number from 1 to 10240 expected"))?;

        let file_quota_mb: u64 = get(FILE_QUOTA_MB)
            .trim()
            .parse()
            .ok()
            .filter(|&n| n <= 1_048_576)
            .ok_or_else(|| bad(FILE_QUOTA_MB, "a number from 0 to 1048576 expected"))?;

        let disk_reserve_mb: u64 = get(DISK_RESERVE_MB)
            .trim()
            .parse()
            .ok()
            .filter(|&n| n <= 1_048_576)
            .ok_or_else(|| bad(DISK_RESERVE_MB, "a number from 0 to 1048576 expected"))?;

        let stun: Vec<String> = get(STUN)
            .split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        if stun
            .iter()
            .any(|s| s.contains(['/', ' ', '@']) || !s.contains(':') || s.len() > 253)
        {
            return Err(bad(STUN, "a comma-separated list of host:port expected"));
        }

        let lk_url = get(LIVEKIT_URL).trim().trim_end_matches('/').to_owned();
        let lk_key = get(LIVEKIT_KEY).trim().to_owned();
        let lk_secret = get(LIVEKIT_SECRET).trim().to_owned();
        let livekit = if lk_url.is_empty() {
            None
        } else if !(lk_url.starts_with("wss://") || lk_url.starts_with("ws://")) {
            return Err(bad(LIVEKIT_URL, "an address like wss://… expected"));
        } else if lk_key.is_empty() || lk_secret.is_empty() {
            return Err(bad(LIVEKIT_KEY, "calls need the LiveKit key and secret"));
        } else {
            Some(LivekitConfig {
                url: lk_url,
                key: lk_key,
                secret: lk_secret,
            })
        };

        let call_mbit: u32 = get(CALL_MBIT)
            .trim()
            .parse()
            .ok()
            .filter(|n| *n <= 1_000_000)
            .ok_or_else(|| bad(CALL_MBIT, "a number from 0 to 1000000 expected"))?;

        let on_off = |p: Param| match get(p).trim() {
            "on" | "1" | "true" | "yes" => Ok(true),
            "off" | "0" | "false" | "no" => Ok(false),
            _ => Err(bad(p, "on or off expected")),
        };
        let domains = |p: Param| -> Result<Vec<String>, ConfigError> {
            let list: Vec<String> = get(p)
                .split(',')
                .map(|d| d.trim().to_ascii_lowercase())
                .filter(|d| !d.is_empty())
                .collect();
            if list.iter().any(|d| d.contains(['@', '/', ' '])) {
                return Err(bad(p, "comma-separated domains expected"));
            }
            Ok(list)
        };
        let federation = FederationConfig {
            enabled: on_off(FEDERATION)?,
            deny: domains(FEDERATION_DENY)?,
            allow: domains(FEDERATION_ALLOW)?,
            trusted: domains(TRUSTED)?,
            publish_peers: on_off(FEDERATION_PEERS)?,
        };

        let relay = if on_off(RELAY)? {
            let d = get(RELAY_DOMAIN).trim().to_ascii_lowercase();
            let domain = if d.is_empty() { domain.clone() } else { d };
            if domain.contains(['@', '/', ' ', ':']) {
                return Err(bad(RELAY_DOMAIN, "a domain expected"));
            }
            let max = get(RELAY_MAX)
                .trim()
                .parse()
                .map_err(|_| bad(RELAY_MAX, "a number expected"))?;
            Some(RelayConfig { domain, max })
        } else {
            None
        };
        let relay_via =
            Some(get(RELAY_VIA).trim().trim_end_matches('/').to_owned()).filter(|s| !s.is_empty());
        if relay_via
            .as_deref()
            .is_some_and(|v| !v.starts_with("https://") && !v.starts_with("http://"))
        {
            return Err(bad(RELAY_VIA, "an address like https://… expected"));
        }
        let direct = if on_off(DIRECT)? {
            if relay_via.is_none() {
                return Err(bad(DIRECT, "works only together with KOKSHA_RELAY_VIA"));
            }
            Some(
                get(DIRECT_PORT)
                    .trim()
                    .parse()
                    .map_err(|_| bad(DIRECT_PORT, "a port number expected"))?,
            )
        } else {
            None
        };

        let admins = get(ADMINS)
            .split(',')
            .map(|a| a.trim().to_ascii_lowercase())
            .filter(|a| !a.is_empty())
            .collect();
        let reports_to = match get(REPORTS_TO).trim().to_ascii_lowercase() {
            s if s.is_empty() => None,
            s => {
                let (name, at) = split_address(&s).unwrap_or((&s, &domain));
                normalize_username(name)
                    .filter(|_| !at.contains(['/', ' ']))
                    .map(|name| Some(address(&name, at)))
                    .ok_or_else(|| bad(REPORTS_TO, "a name or an address name@domain expected"))?
            }
        };
        let telegram_token = Some(get(TELEGRAM_TOKEN).trim().to_owned()).filter(|t| !t.is_empty());
        if telegram_token.as_deref().is_some_and(|t| {
            !t.contains(':')
                || !t
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || ":_-".contains(c))
        }) {
            return Err(bad(TELEGRAM_TOKEN, "a token like 123456:AA… expected"));
        }

        let telegram_proxy = Some(get(TELEGRAM_PROXY).trim().to_owned()).filter(|t| !t.is_empty());
        if telegram_proxy.as_deref().is_some_and(|p| {
            !["socks5://", "socks5h://", "http://", "https://"]
                .iter()
                .any(|s| p.starts_with(s))
                || p.contains(char::is_whitespace)
        }) {
            return Err(bad(TELEGRAM_PROXY, "socks5h://… or http://… expected"));
        }
        let raw = PARAMS
            .iter()
            .filter_map(|p| lookup(p.env).map(|v| (p.env, v)))
            .collect();

        Ok(Self {
            raw,
            telegram_proxy,
            telegram_share: on_off(TELEGRAM_SHARE)?,
            extensions: on_off(EXTENSIONS)?,
            seeds: domains(SEEDS)?,
            bind: get(BIND)
                .parse()
                .map_err(|_| bad(BIND, "address:port expected"))?,
            data_dir: PathBuf::from(get(DATA_DIR)),
            server_name: get(SERVER_NAME),
            domain,
            public_url: get(PUBLIC_URL).trim().trim_end_matches('/').to_owned(),
            registration,
            invite_code,
            file_max_bytes: file_max_mb * 1024 * 1024,
            file_quota_bytes: file_quota_mb * 1024 * 1024,
            disk_reserve_bytes: disk_reserve_mb * 1024 * 1024,
            stun,
            call_kbps: (call_mbit > 0).then_some(call_mbit * 1000),
            admins,
            reports_to,
            telegram_token,
            livekit,
            federation,
            mirrors: on_off(MIRRORS)?,
            relay,
            relay_via,
            direct,
            directory: on_off(DIRECTORY)?,
        })
    }

    /// The value of a setting as it was given (or the default).
    pub fn value(&self, p: Param) -> &str {
        self.raw.get(p.env).map_or(p.default, String::as_str)
    }

    /// The same settings with the administrator's choices on top ([`Param::panel`]). The rest
    /// (addresses, data directory, calls) stays as it was.
    pub fn with_overrides(&self, over: &BTreeMap<String, String>) -> Result<Self, ConfigError> {
        let allowed = |k: &str| PARAMS.iter().any(|p| p.panel && p.env == k);
        let new = Self::from_lookup(|k| {
            over.get(k)
                .filter(|_| allowed(k))
                .or_else(|| self.raw.get(k))
                .cloned()
        })?;
        Ok(Self {
            bind: self.bind,
            data_dir: self.data_dir.clone(),
            domain: self.domain.clone(),
            public_url: self.public_url.clone(),
            admins: self.admins.clone(),
            livekit: self.livekit.clone(),
            relay_via: self.relay_via.clone(),
            direct: self.direct,
            ..new
        })
    }

    /// Default settings with data in the given directory (for tests).
    pub fn for_tests(data_dir: PathBuf) -> Self {
        let mut c = Self::from_lookup(|_| None).expect("default values are valid");
        c.data_dir = data_dir;
        c.domain = "test.local".into();
        // Tests do not depend on the free space of the machine.
        c.disk_reserve_bytes = 0;
        // Tests do not use the real network.
        c.seeds = Vec::new();
        c
    }
}

/// An `.env` template with all settings and explanations.
pub fn env_template() -> String {
    PARAMS
        .iter()
        .map(|p| format!("# {}\n{}={}\n", p.help, p.env, p.default))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        let c = Config::from_lookup(|_| None).expect("defaults");
        assert_eq!(c.bind.port(), 3000);
        assert_eq!(c.registration, RegistrationMode::Open);
    }

    #[test]
    fn bad_registration_is_reported() {
        let err = Config::from_lookup(|k| (k == REGISTRATION.env).then(|| "maybe".into()))
            .expect_err("error");
        assert_eq!(err.env, REGISTRATION.env);
    }

    #[test]
    fn invite_mode_needs_code() {
        let err = Config::from_lookup(|k| (k == REGISTRATION.env).then(|| "invite".into()))
            .expect_err("error");
        assert_eq!(err.env, INVITE_CODE.env);
    }

    #[test]
    fn livekit_needs_key_and_secret() {
        let err =
            Config::from_lookup(|k| (k == LIVEKIT_URL.env).then(|| "wss://lk.example".into()))
                .expect_err("error");
        assert_eq!(err.env, LIVEKIT_KEY.env);
        let ok = Config::from_lookup(|k| match k {
            "KOKSHA_LIVEKIT_URL" => Some("wss://lk.example/".into()),
            "KOKSHA_LIVEKIT_KEY" => Some("key".into()),
            "KOKSHA_LIVEKIT_SECRET" => Some("secret".into()),
            _ => None,
        })
        .expect("ok");
        assert_eq!(ok.livekit.expect("livekit").url, "wss://lk.example");
    }

    #[test]
    fn direct_needs_relay_via() {
        let err =
            Config::from_lookup(|k| (k == DIRECT.env).then(|| "on".into())).expect_err("error");
        assert_eq!(err.env, DIRECT.env);
        let ok = Config::from_lookup(|k| match k {
            "KOKSHA_DIRECT" => Some("on".into()),
            "KOKSHA_DIRECT_PORT" => Some("8443".into()),
            "KOKSHA_RELAY_VIA" => Some("https://relay.example".into()),
            _ => None,
        })
        .expect("ok");
        assert_eq!(ok.direct, Some(8443));
    }

    #[test]
    fn reports_go_to_a_name_here_or_to_an_address() {
        let to = |v: &str| {
            Config::from_lookup(|k| match k {
                _ if k == REPORTS_TO.env => Some(v.into()),
                _ if k == DOMAIN.env => Some("home.test".into()),
                _ => None,
            })
            .map(|c| c.reports_to)
        };
        assert_eq!(to(" ").expect("empty"), None);
        assert_eq!(to("Alex").expect("name").as_deref(), Some("alex@home.test"));
        assert_eq!(
            to("alex@x.test").expect("address").as_deref(),
            Some("alex@x.test")
        );
        assert!(to("a b").is_err() && to("alex@x@y").is_err());
    }

    #[test]
    fn overrides_change_only_panel_settings() {
        let c = Config::from_lookup(|k| (k == SERVER_NAME.env).then(|| "Home".into())).expect("ok");
        let over = BTreeMap::from([
            (FILE_MAX_MB.env.to_owned(), "7".to_owned()),
            (DOMAIN.env.to_owned(), "evil.example".to_owned()),
        ]);
        let n = c.with_overrides(&over).expect("ok");
        assert_eq!(n.file_max_bytes, 7 * 1024 * 1024);
        assert_eq!(n.server_name, "Home");
        assert_eq!(n.domain, c.domain);
        let bad = BTreeMap::from([(FILE_MAX_MB.env.to_owned(), "many".to_owned())]);
        assert!(c.with_overrides(&bad).is_err());
    }

    #[test]
    fn template_lists_every_param() {
        let t = env_template();
        for p in PARAMS {
            assert!(t.contains(p.env));
        }
    }
}
