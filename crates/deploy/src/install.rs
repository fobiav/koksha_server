//! The install script (`install.sh`) and the conversation with it.
//!
//! The client connects to a VPS over SSH and feeds `bash -s` with [`Job::script`]: `export
//! INSTALL_…` lines with the chosen options followed by the script. This keeps secrets
//! out of the command line. The script prints `INSTALL_STEP`, `INSTALL_RESULT` and
//! `INSTALL_ERROR` lines, parsed by [`Event::parse`].

use serde::{Deserialize, Serialize};

/// The script itself (one copy for the server and the client).
pub const INSTALL_SCRIPT: &str = include_str!("../install.sh");

/// What to do on the VPS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Install,
    Update,
    Backup,
    Status,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Update => "update",
            Self::Backup => "backup",
            Self::Status => "status",
        }
    }
}

/// How to run the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Docker Compose: the server, Caddy and LiveKit are containers.
    Docker,
    /// A program under systemd; Caddy and LiveKit are packages.
    Systemd,
}

/// Installation options. Simple mode fills in only `domain`, the rest is advanced mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallOptions {
    /// Server domain (addresses are `name@domain`). Without a domain of your own:
    /// `1-2-3-4.sslip.io`.
    pub domain: String,
    pub name: String,
    /// `open`, `invite` or `closed`.
    pub registration: String,
    pub mode: Mode,
    /// HTTPS through Caddy (otherwise the server listens on `port` behind your own proxy).
    pub caddy: bool,
    /// LiveKit for calls.
    pub voice: bool,
    pub port: u16,
    /// Memory limit of the server, for example `150m`.
    pub mem_limit: String,
    /// Check for a new release every night and install it.
    pub auto_update: bool,
    /// Your own Docker image instead of the released program.
    pub image: Option<String>,
    /// URL of the server program; `None`: the latest release (its checksum is verified).
    pub binary_url: Option<String>,
    /// Server settings from advanced mode (`KOKSHA_…` → value), only those not `managed` in
    /// [`crate::params::PARAMS`]. Can be given on update too.
    #[serde(default)]
    pub settings: Vec<(String, String)>,
}

impl InstallOptions {
    /// Simple mode: only the domain.
    pub fn simple(domain: &str) -> Self {
        Self {
            domain: domain.trim().to_ascii_lowercase(),
            name: "Koksha".into(),
            registration: "invite".into(),
            mode: Mode::Docker,
            caddy: true,
            voice: true,
            port: 3000,
            mem_limit: "150m".into(),
            auto_update: true,
            image: None,
            binary_url: None,
            settings: Vec::new(),
        }
    }

    /// Checks advanced settings: known, not `managed`, single-line.
    pub fn check_settings(&self) -> Result<(), String> {
        for (k, v) in &self.settings {
            let param = crate::params::PARAMS.iter().find(|p| p.env == k);
            match param {
                None => return Err(format!("unknown setting {k}")),
                Some(p) if p.managed => return Err(format!("{k} is set by the installer")),
                Some(_) if v.contains(['\n', '\r']) => {
                    return Err(format!("{k}: the value must be a single line"));
                }
                Some(_) => {}
            }
        }
        Ok(())
    }
}

/// A domain without buying one: `1.2.3.4` → `1-2-3-4.sslip.io` (Let's Encrypt issues a certificate
/// for it).
pub fn sslip_domain(ip: &str) -> Option<String> {
    let parts: Vec<&str> = ip.trim().split('.').collect();
    let ok = parts.len() == 4 && parts.iter().all(|p| p.parse::<u8>().is_ok());
    ok.then(|| format!("{}.sslip.io", parts.join("-")))
}

/// One job for the script.
#[derive(Debug, Clone)]
pub struct Job {
    pub action: Action,
    /// Required for `Install`; `None` for the rest (the script takes the saved options).
    pub options: Option<InstallOptions>,
    /// Server directory on the VPS.
    pub root: String,
}

impl Job {
    pub fn new(action: Action, options: Option<InstallOptions>) -> Self {
        Self {
            action,
            options,
            root: "/opt/koksha".into(),
        }
    }

    /// Environment variables for the script.
    pub fn env(&self) -> Vec<(&'static str, String)> {
        let mut env = vec![
            ("INSTALL_ACTION", self.action.as_str().to_owned()),
            ("INSTALL_ROOT", self.root.clone()),
        ];
        if let Some(o) = &self.options {
            let on = |b: bool| if b { "on" } else { "off" }.to_owned();
            env.extend([
                ("INSTALL_DOMAIN", o.domain.clone()),
                ("INSTALL_NAME", o.name.clone()),
                ("INSTALL_REGISTRATION", o.registration.clone()),
                (
                    "INSTALL_MODE",
                    match o.mode {
                        Mode::Docker => "docker",
                        Mode::Systemd => "systemd",
                    }
                    .to_owned(),
                ),
                ("INSTALL_CADDY", on(o.caddy)),
                ("INSTALL_VOICE", on(o.voice)),
                ("INSTALL_PORT", o.port.to_string()),
                ("INSTALL_MEM_LIMIT", o.mem_limit.clone()),
                ("INSTALL_AUTO_UPDATE", on(o.auto_update)),
            ]);
            for (k, v) in [
                ("INSTALL_IMAGE", &o.image),
                ("INSTALL_BINARY_URL", &o.binary_url),
            ] {
                if let Some(v) = v.as_ref().filter(|v| !v.is_empty()) {
                    env.push((k, v.clone()));
                }
            }
        }
        env
    }

    /// Server settings for the script (`INSTALL_SET_…`). Names are checked by
    /// [`InstallOptions::check_settings`].
    fn settings_env(&self) -> Vec<(String, String)> {
        self.options
            .iter()
            .flat_map(|o| &o.settings)
            .map(|(k, v)| (format!("INSTALL_SET_{k}"), v.clone()))
            .collect()
    }

    /// Full text for `bash -s`: options and the script.
    pub fn script(&self) -> String {
        let mut out = String::new();
        for (k, v) in self.env() {
            out.push_str(&format!("export {k}={}\n", shell_quote(&v)));
        }
        for (k, v) in self.settings_env() {
            out.push_str(&format!("export {k}={}\n", shell_quote(&v)));
        }
        out.push_str(INSTALL_SCRIPT);
        out
    }
}

/// A string in single quotes for bash.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Outcome of an installation, update or check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    /// External API address (`https://domain`).
    pub url: String,
    pub domain: String,
    pub registration: String,
    /// Invite code (for `invite`).
    #[serde(default)]
    pub invite: String,
    pub calls: bool,
}

/// Outcome of a backup: an archive on the VPS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackedUp {
    pub backup: String,
    pub size: u64,
}

/// Steps of the script in order (for a progress bar).
pub const STEPS: &[&str] = &[
    "check", "deps", "files", "binary", "start", "wait", "backup", "done",
];

/// A line of script output.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A step has started (one of [`STEPS`]).
    Step(String),
    /// The outcome (JSON: [`Installed`] or [`BackedUp`]).
    Result(serde_json::Value),
    /// An error at a step.
    Error { step: String, message: String },
    /// An ordinary log line.
    Log(String),
}

impl Event {
    pub fn parse(line: &str) -> Self {
        let line = line.trim_end_matches(['\r', '\n']);
        if let Some(step) = line.strip_prefix("INSTALL_STEP ") {
            return Self::Step(step.trim().to_owned());
        }
        if let Some(json) = line.strip_prefix("INSTALL_RESULT ") {
            return match serde_json::from_str(json) {
                Ok(v) => Self::Result(v),
                Err(_) => Self::Log(line.to_owned()),
            };
        }
        if let Some(rest) = line.strip_prefix("INSTALL_ERROR ") {
            let (step, message) = rest.split_once(' ').unwrap_or((rest, ""));
            return Self::Error {
                step: step.to_owned(),
                message: message.to_owned(),
            };
        }
        Self::Log(line.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_and_env() {
        assert_eq!(shell_quote("a'b"), r"'a'\''b'");
        let mut o = InstallOptions::simple("Chat.Example.org ");
        o.image = Some("it's".into());
        let script = Job::new(Action::Install, Some(o)).script();
        assert!(script.starts_with("export INSTALL_ACTION='install'\n"));
        assert!(script.contains("export INSTALL_DOMAIN='chat.example.org'\n"));
        assert!(script.contains(r"export INSTALL_IMAGE='it'\''s'"));
        assert!(!script.contains("export INSTALL_BINARY_URL"));
        assert!(script.ends_with(INSTALL_SCRIPT));
    }

    #[test]
    fn settings_are_checked() {
        let mut o = InstallOptions::simple("a.org");
        o.settings = vec![("KOKSHA_FILE_MAX_MB".into(), "500".into())];
        assert!(o.check_settings().is_ok());
        let s = Job::new(Action::Install, Some(o.clone())).script();
        assert!(s.contains("export INSTALL_SET_KOKSHA_FILE_MAX_MB='500'\n"));
        o.settings = vec![("KOKSHA_DOMAIN".into(), "x".into())];
        assert!(o.check_settings().is_err());
        o.settings = vec![("PATH".into(), "x".into())];
        assert!(o.check_settings().is_err());
        o.settings = vec![("KOKSHA_NAME".into(), "a\nb".into())];
        assert!(o.check_settings().is_err());
    }

    #[test]
    fn sslip() {
        assert_eq!(sslip_domain("1.2.3.4").as_deref(), Some("1-2-3-4.sslip.io"));
        assert_eq!(sslip_domain("1.2.3"), None);
        assert_eq!(sslip_domain("example.org"), None);
    }

    #[test]
    fn events() {
        assert_eq!(
            Event::parse("INSTALL_STEP deps\n"),
            Event::Step("deps".into())
        );
        assert_eq!(
            Event::parse("INSTALL_ERROR wait the server did not answer"),
            Event::Error {
                step: "wait".into(),
                message: "the server did not answer".into()
            }
        );
        let Event::Result(v) = Event::parse(r#"INSTALL_RESULT {"backup":"/x.tar.gz","size":5}"#)
        else {
            panic!("result");
        };
        let b: BackedUp = serde_json::from_value(v).expect("json");
        assert_eq!(b.size, 5);
        assert_eq!(
            Event::parse("Hit:1 http://deb"),
            Event::Log("Hit:1 http://deb".into())
        );
    }
}
