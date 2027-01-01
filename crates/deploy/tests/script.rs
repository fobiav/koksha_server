//! The install script in dry-run mode (`INSTALL_DRY_RUN=1`): no apt, Docker or systemctl, only
//! files in a separate directory and progress lines.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use koksha_deploy::install::{Action, BackedUp, Event, InstallOptions, Installed, Job, Mode};

fn temp_root(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "koksha-install-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("dir");
    dir
}

/// Runs a job like the client does: the text goes to `bash -s`. Returns events and the exit status.
fn run(job: &Job) -> (Vec<Event>, bool) {
    run_script(&job.script())
}

fn run_script(script: &str) -> (Vec<Event>, bool) {
    let mut child = Command::new("bash")
        .arg("-s")
        .env("INSTALL_DRY_RUN", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("bash");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(script.as_bytes())
        .expect("write");
    let out = child.wait_with_output().expect("wait");
    let events = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(Event::parse)
        .collect();
    (events, out.status.success())
}

fn job(action: Action, options: Option<InstallOptions>, root: &Path) -> Job {
    let mut j = Job::new(action, options);
    j.root = root.display().to_string();
    j
}

fn result<T: serde::de::DeserializeOwned>(events: &[Event]) -> T {
    let v = events
        .iter()
        .find_map(|e| match e {
            Event::Result(v) => Some(v.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no result: {events:?}"));
    serde_json::from_value(v).expect("result")
}

fn steps(events: &[Event]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Step(s) => Some(s.as_str()),
            _ => None,
        })
        .collect()
}

fn read(root: &Path, file: &str) -> String {
    std::fs::read_to_string(root.join(file)).unwrap_or_else(|e| panic!("{file}: {e}"))
}

#[test]
fn simple_install_update_backup() {
    let root = temp_root("simple");
    let opts = InstallOptions::simple("1-2-3-4.sslip.io");
    let (events, ok) = run(&job(Action::Install, Some(opts), &root));
    assert!(ok, "{events:?}");
    assert_eq!(
        steps(&events),
        ["check", "deps", "files", "binary", "start", "wait", "done"]
    );
    let done: Installed = result(&events);
    assert_eq!(done.url, "https://1-2-3-4.sslip.io");
    assert_eq!(done.registration, "invite");
    assert_eq!(done.invite.len(), 12);
    assert!(done.calls);

    let env = read(&root, ".env");
    assert!(env.contains("KOKSHA_DOMAIN=1-2-3-4.sslip.io\n"));
    assert!(env.contains("KOKSHA_LIVEKIT_URL=wss://1-2-3-4.sslip.io\n"));
    let compose = read(&root, "docker-compose.yml");
    assert!(compose.contains("image: alpine:3") && compose.contains("./bin:/opt/koksha:ro"));
    assert!(compose.contains("caddy:2-alpine") && compose.contains("livekit/livekit-server"));
    assert!(
        !compose.contains("\"3000:3000\""),
        "the server is reachable only through Caddy"
    );
    let caddy = read(&root, "Caddyfile");
    assert!(caddy.contains("1-2-3-4.sslip.io {") && caddy.contains("@livekit path /rtc* /twirp*"));
    let key = env
        .lines()
        .find_map(|l| l.strip_prefix("KOKSHA_LIVEKIT_KEY="))
        .expect("key");
    assert!(read(&root, "livekit.yaml").contains(&format!("{key}: ")));
    // The limits are raised to 5 MB, and a bigger one of the system is not lowered.
    let limits: Vec<u64> = read(&root, "sysctl.conf")
        .lines()
        .filter_map(|l| l.split_once(" = ")?.1.parse().ok())
        .collect();
    assert!(
        limits.len() == 2 && limits.iter().all(|v| *v >= 5_000_000),
        "{limits:?}"
    );

    // The nightly update is on by default.
    assert!(read(&root, "systemd/koksha-update.timer").contains("OnCalendar="));
    assert!(read(&root, "autoupdate.sh").contains("INSTALL_ACTION=auto"));

    // Update: settings and the invite code stay, installation choices come from install.conf.
    let (events, ok) = run(&job(Action::Update, None, &root));
    assert!(ok, "{events:?}");
    assert_eq!(
        steps(&events),
        ["check", "files", "binary", "start", "wait", "done"]
    );
    let again: Installed = result(&events);
    assert_eq!(again.invite, done.invite);
    assert_eq!(read(&root, ".env"), env);
    assert!(read(&root, "docker-compose.yml").contains("caddy:2-alpine"));

    // Backup: an archive with data and settings.
    std::fs::write(root.join("data/koksha.db"), b"db").expect("db");
    let (events, ok) = run(&job(Action::Backup, None, &root));
    assert!(ok, "{events:?}");
    let b: BackedUp = result(&events);
    assert!(b.backup.ends_with(".tar.gz") && b.size > 0);
    let list = Command::new("tar")
        .args(["-tzf", &b.backup])
        .output()
        .expect("tar");
    let list = String::from_utf8_lossy(&list.stdout);
    assert!(list.contains("data/koksha.db") && list.contains(".env"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn advanced_without_caddy_and_voice() {
    let root = temp_root("adv");
    let mut opts = InstallOptions::simple("chat.example.org");
    opts.caddy = false;
    opts.voice = false;
    opts.auto_update = false;
    opts.port = 8080;
    opts.registration = "open".into();
    opts.settings = vec![
        ("KOKSHA_FILE_MAX_MB".into(), "500".into()),
        ("KOKSHA_NAME".into(), "Our server".into()),
    ];
    let (events, ok) = run(&job(Action::Install, Some(opts.clone()), &root));
    assert!(ok, "{events:?}");
    let done: Installed = result(&events);
    assert_eq!(done.url, "https://chat.example.org");
    assert!(!done.calls && done.invite.is_empty());
    let compose = read(&root, "docker-compose.yml");
    assert!(compose.contains("\"8080:3000\""));
    assert!(!compose.contains("caddy") && !compose.contains("livekit"));
    assert!(!root.join("sysctl.conf").exists());
    assert!(!root.join("Caddyfile").exists());
    assert!(!root.join("autoupdate.sh").exists());
    let example = read(&root, "proxy.Caddyfile");
    assert!(example.contains("chat.example.org {\n") && example.contains("172.17.0.1:8080"));
    let env = read(&root, ".env");
    assert!(env.contains("KOKSHA_FILE_MAX_MB=500\n"));
    assert_eq!(env.matches("KOKSHA_NAME=").count(), 1, "{env}");
    assert!(env.contains("KOKSHA_NAME=Our server\n"));

    // An update with a new setting changes only that one.
    opts.settings = vec![("KOKSHA_FILE_MAX_MB".into(), "50".into())];
    let mut update = job(Action::Update, Some(opts), &root);
    update.options.as_mut().expect("opts").domain = "chat.example.org".into();
    let (events, ok) = run(&update);
    assert!(ok, "{events:?}");
    let env = read(&root, ".env");
    assert!(env.contains("KOKSHA_FILE_MAX_MB=50\n") && !env.contains("=500"));
    assert!(env.contains("KOKSHA_NAME=Our server\n"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn systemd_units() {
    let root = temp_root("systemd");
    let mut opts = InstallOptions::simple("chat.example.org");
    opts.mode = Mode::Systemd;
    opts.binary_url = Some("https://example.org/koksha-server".into());
    let (events, ok) = run(&job(Action::Install, Some(opts), &root));
    assert!(ok, "{events:?}");
    let unit = read(&root, "systemd/koksha.service");
    assert!(unit.contains("MemoryMax=150M"));
    assert!(read(&root, ".env").contains(&format!("KOKSHA_DATA_DIR={}/data", root.display())));
    assert!(root.join("systemd/koksha-livekit.service").exists());
    assert!(read(&root, "Caddyfile").contains("reverse_proxy 127.0.0.1:3000"));
    assert!(!read(&root, "Caddyfile").contains("on_demand"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn relay_gets_on_demand_certificates() {
    let root = temp_root("relay");
    let mut opts = InstallOptions::simple("1-2-3-4.sslip.io");
    opts.settings = vec![("KOKSHA_RELAY".into(), "on".into())];
    let (events, ok) = run(&job(Action::Install, Some(opts), &root));
    assert!(ok, "{events:?}");
    let caddy = read(&root, "Caddyfile");
    assert!(caddy.starts_with("# HTTPS"));
    assert!(caddy.contains("ask http://koksha:3000/relay/v0/allowed"));
    assert!(caddy.contains("https:// {") && caddy.contains("on_demand\n"));
    // The global Caddy block goes before all sites.
    assert!(caddy.find("on_demand_tls") < caddy.find("1-2-3-4.sslip.io {"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn own_image_and_busy_port() {
    let root = temp_root("image");
    let mut opts = InstallOptions::simple("chat.example.org");
    opts.image = Some("registry.example.org/koksha:1".into());
    let (events, ok) = run(&job(Action::Install, Some(opts.clone()), &root));
    assert!(ok, "{events:?}");
    assert!(!steps(&events).contains(&"binary"));
    let compose = read(&root, "docker-compose.yml");
    assert!(compose.contains("image: registry.example.org/koksha:1"));
    assert!(!compose.contains("alpine:3") && !compose.contains("./bin"));

    // A port held by another program stops the installation before any file is written. `ss` is
    // replaced with a script, so the test does not depend on the machine.
    let bin = root.join("fake");
    std::fs::create_dir_all(&bin).expect("dir");
    let ss = bin.join("ss");
    std::fs::write(
        &ss,
        "#!/bin/sh\ncase \"$*\" in *':443'*) echo 'LISTEN 0 1 *:443 *:* users:((\"nginx\",pid=1,fd=3))';; esac\n",
    )
    .expect("ss");
    let chmod = Command::new("chmod").arg("755").arg(&ss).status();
    assert!(chmod.expect("chmod").success());
    let clean = root.join("clean");
    let j = job(Action::Install, Some(opts), &clean);
    let script = format!(
        "export INSTALL_CHECK_PORTS=on PATH='{}':\"$PATH\"\n{}",
        bin.display(),
        j.script()
    );
    let (events, ok) = run_script(&script);
    assert!(!ok);
    assert!(events.iter().any(|e| matches!(
        e,
        Event::Error { step, message } if step == "check" && message.contains("443/tcp") && message.contains("nginx")
    )), "{events:?}");
    assert!(!clean.join(".env").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn errors_are_reported() {
    let root = temp_root("err");
    let (events, ok) = run(&job(
        Action::Install,
        Some(InstallOptions::simple("")),
        &root,
    ));
    assert!(!ok);
    assert!(events.iter().any(
        |e| matches!(e, Event::Error { step, message } if step == "check" && message.contains("domain"))
    ));
    let (events, ok) = run(&job(Action::Update, None, &root.join("none")));
    assert!(!ok);
    assert!(
        events.iter().any(
            |e| matches!(e, Event::Error { message, .. } if message.contains("not installed"))
        )
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// The nightly update for real, with stand-ins for `curl`, `systemctl`, `docker` and `id`. The
/// "server" answers if its program says `good`; starting it changes the database.
#[test]
fn nightly_update_and_return() {
    for mode in [Mode::Systemd, Mode::Docker] {
        let root = temp_root("auto");
        let mut opts = InstallOptions::simple("chat.example.org");
        opts.mode = mode;
        let (events, ok) = run(&job(Action::Install, Some(opts), &root));
        assert!(ok, "{events:?}");
        let release = root.join("published");
        let fake = root.join("fake");
        for dir in [&release, &fake, &root.join("bin")] {
            std::fs::create_dir_all(dir).expect("dir");
        }
        let r = root.display();
        let start = format!("cat {r}/bin/koksha-server >>{r}/data/koksha.db");
        let ready = format!("grep -q good {r}/bin/koksha-server");
        for (name, text) in [
            ("id", "echo 0".to_owned()),
            ("uname", "echo x86_64".to_owned()),
            ("systemctl", format!("[ \"$1\" != start ] || {start}")),
            (
                "docker",
                format!("case \"$*\" in *' start '*) {start};; *' exec '*) {ready};; esac"),
            ),
            (
                "curl",
                format!(
                    "for a; do\ncase \"$a\" in\n*/api/info) {ready}; exit;;\n\
                     http*) f={r}/published/${{a##*/}};;\nesac\n\
                     [ \"$p\" = -o ] && out=$a\np=$a\ndone\n\
                     if [ -n \"$out\" ]; then cp \"$f\" \"$out\"; else cat \"$f\"; fi"
                ),
            ),
        ] {
            let path = fake.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{text}\n")).expect("fake");
            let chmod = Command::new("chmod").arg("755").arg(&path).status();
            assert!(chmod.expect("chmod").success());
        }
        let publish = |text: &str| {
            let file = "koksha-server-linux-x86_64";
            std::fs::write(release.join(file), text).expect("release");
            let sum = Command::new("sha256sum")
                .arg(file)
                .current_dir(&release)
                .output()
                .expect("sha256sum");
            std::fs::write(release.join(format!("{file}.sha256")), sum.stdout).expect("sum");
        };
        let script = format!(
            "export PATH='{}':\"$PATH\" INSTALL_WAIT=0 INSTALL_DRY_RUN=\n{}",
            fake.display(),
            job(Action::Update, None, &root).script().replacen(
                "INSTALL_ACTION='update'",
                "INSTALL_ACTION='auto'",
                1
            )
        );
        std::fs::write(root.join("bin/koksha-server"), "good 1\n").expect("program");
        std::fs::write(root.join("data/koksha.db"), "db\n").expect("db");

        // The new release does not start: the program and the database are as before.
        publish("bad 2\n");
        let (events, ok) = run_script(&script);
        assert!(!ok);
        assert!(
            events.iter().any(|e| matches!(
                e,
                Event::Error { message, .. } if message.contains("previous one is back")
            )),
            "{events:?}"
        );
        assert_eq!(read(&root, "bin/koksha-server"), "good 1\n");
        assert_eq!(read(&root, "data/koksha.db"), "db\ngood 1\n");

        // The same release is not tried again.
        let (events, ok) = run_script(&script);
        assert!(ok, "{events:?}");
        assert_eq!(steps(&events), ["check", "binary"]);

        // The next one works and is installed once.
        publish("good 3\n");
        let (events, ok) = run_script(&script);
        assert!(ok, "{events:?}");
        assert_eq!(
            steps(&events),
            ["check", "binary", "backup", "start", "wait", "done"]
        );
        assert_eq!(read(&root, "bin/koksha-server"), "good 3\n");
        assert_eq!(read(&root, "data/koksha.db"), "db\ngood 1\ngood 3\n");
        let (events, ok) = run_script(&script);
        assert!(ok, "{events:?}");
        assert_eq!(steps(&events), ["check", "binary"]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
