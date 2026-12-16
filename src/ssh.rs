//! One long-lived SSH connection per VPS. The remote side is a small POSIX script
//! that waits for a line and answers with one sample, so checking a server costs a
//! few bytes instead of a new process and a new connection.

use crate::config::Config;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

const SCRIPT: &str = include_str!("sample.sh");
const TIMEOUT: Duration = Duration::from_secs(25);
const SSH: &str = "/usr/bin/ssh";

pub struct Session {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    buffer: Vec<u8>,
}

impl Session {
    pub fn open(config: &Config) -> Result<Session, String> {
        let mut command = Command::new(SSH);
        for option in [
            "BatchMode=yes",
            "ConnectTimeout=8",
            "ServerAliveInterval=30",
            "ServerAliveCountMax=2",
            "ControlMaster=no",
            "ControlPath=none",
            "ClearAllForwardings=yes",
            "LogLevel=ERROR",
        ] {
            command.args(["-o", option]);
        }
        command.arg("-T").args(arguments(config)?).arg("sh -s");
        Session::start(command)
    }

    fn start(mut command: Command) -> Result<Session, String> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut session = Session { child, stdin, stdout, buffer: Vec::new() };
        // Wait for READY before asking for anything: some shells read ahead from stdin
        // and would take the first request as part of the script.
        session.send(SCRIPT)?;
        session.read_until("READY")?;
        Ok(session)
    }

    /// `full` adds disks, systemd and Docker, which are slower to collect.
    pub fn sample(&mut self, full: bool) -> Result<String, String> {
        self.send(if full { "full\n" } else { "fast\n" })?;
        self.read_until("END")
    }

    fn send(&mut self, text: &str) -> Result<(), String> {
        match self.stdin.write_all(text.as_bytes()) {
            Ok(()) => Ok(()),
            Err(_) => Err(self.failure()),
        }
    }

    /// Returns everything printed before a line equal to `marker`.
    fn read_until(&mut self, marker: &str) -> Result<String, String> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some((start, end)) = find_line(&self.buffer, marker) {
                let text = String::from_utf8_lossy(&self.buffer[..start]).into_owned();
                self.buffer.drain(..end);
                return Ok(text);
            }
            if !readable(self.stdout.as_raw_fd(), deadline) {
                return Err(format!("El servidor no respondió en {} s.", TIMEOUT.as_secs()));
            }
            let mut chunk = [0; 8192];
            match self.stdout.read(&mut chunk) {
                Ok(0) | Err(_) => return Err(self.failure()),
                Ok(n) => self.buffer.extend_from_slice(&chunk[..n]),
            }
        }
    }

    /// The connection ended: the reason is whatever ssh wrote to stderr.
    fn failure(&mut self) -> String {
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut text = Vec::new();
        if let Some(mut stderr) = self.child.stderr.take() {
            let mut chunk = [0; 2048];
            while readable(stderr.as_raw_fd(), deadline) {
                match stderr.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => text.extend_from_slice(&chunk[..n]),
                }
            }
        }
        let text = String::from_utf8_lossy(&text);
        text.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("Se cerró la conexión.").to_string()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn readable(fd: RawFd, deadline: Instant) -> bool {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let mut poll = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        match unsafe { libc::poll(&mut poll, 1, left.as_millis() as i32) } {
            0 => return false,
            -1 if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => continue,
            result => return result > 0,
        }
    }
}

fn find_line(buffer: &[u8], marker: &str) -> Option<(usize, usize)> {
    let mut start = 0;
    for line in buffer.split_inclusive(|b| *b == b'\n') {
        let end = start + line.len();
        if line.strip_suffix(b"\n") == Some(marker.as_bytes()) {
            return Some((start, end));
        }
        start = end;
    }
    None
}

/// Validated arguments shared by the monitor and the interactive session.
pub fn arguments(config: &Config) -> Result<Vec<String>, String> {
    let (host, user, key) = (config.host.trim(), config.user.trim(), config.key_path.trim());
    let valid = |value: &str, symbols: &str| {
        !value.is_empty()
            && !value.starts_with('-')
            && value.chars().all(|c| c.is_ascii_alphanumeric() || symbols.contains(c))
    };
    if !valid(host, ".-_:[]%") {
        return Err("El host SSH no es válido.".into());
    }
    if !valid(user, "._-") {
        return Err("El usuario SSH no es válido.".into());
    }
    let port = config.port.trim().parse::<u16>().ok().filter(|p| *p > 0);
    let port = port.ok_or("El puerto SSH debe ser un número entre 1 y 65535.")?;
    if key.contains(char::is_control) {
        return Err("La ruta de la clave SSH no es válida.".into());
    }
    let mut arguments = vec!["-p".to_string(), port.to_string()];
    if !key.is_empty() {
        arguments.extend(["-o".into(), "IdentitiesOnly=yes".into(), "-i".into(), expand_tilde(key)]);
    }
    arguments.extend(["--".into(), format!("{user}@{host}")]);
    Ok(arguments)
}

fn expand_tilde(path: &str) -> String {
    match path.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", home()),
        None => path.to_string(),
    }
}

fn home() -> String {
    std::env::var("HOME").unwrap_or_default()
}

/// Opens an interactive session in the configured terminal.
pub fn open_terminal(config: &Config) -> Result<(), String> {
    let arguments = arguments(config)?;
    if let Some(i) = arguments.iter().position(|a| a == "-i")
        && !std::path::Path::new(&arguments[i + 1]).exists()
    {
        return Err(format!("No se encontró la clave privada SSH en {}.", arguments[i + 1]));
    }
    match config.terminal.as_str() {
        "warp" => open_warp(&arguments, config.host.trim()),
        "ghostty" => open_ghostty(&arguments),
        _ => open_apple_terminal(&arguments),
    }
}

fn open_apple_terminal(arguments: &[String]) -> Result<(), String> {
    const APPLESCRIPT: &str = r#"on run argv
        tell application id "com.apple.Terminal"
            activate
            do script (item 1 of argv)
        end tell
    end run"#;
    run("/usr/bin/osascript", &["-e", APPLESCRIPT, "--", &shell_command(arguments)]).map_err(|e| automation_error("Terminal", e))
}

fn open_ghostty(arguments: &[String]) -> Result<(), String> {
    const ID: &str = "com.mitchellh.ghostty";
    // `command` rather than `initial input`, which is lost if the shell is slow to start.
    const APPLESCRIPT: &str = r#"on run argv
        tell application id "com.mitchellh.ghostty"
            activate
            set options to new surface configuration
            set command of options to item 1 of argv
            new window with configuration options
        end tell
    end run"#;
    let running = output("/usr/bin/osascript", &["-e", &format!("application id \"{ID}\" is running")])
        .map_err(|_| "No se encontró Ghostty. Instálalo o elige otra terminal en Ajustes.")?;
    let command = ghostty_command(arguments);
    if running != "true" {
        // Use the window Ghostty opens at launch instead of leaving it empty behind ours.
        return run("/usr/bin/open", &["-b", ID, "--args", &format!("--initial-command={command}")]);
    }
    run("/usr/bin/osascript", &["-e", APPLESCRIPT, "--", &command]).map_err(|e| {
        // The script does not compile against versions without a scripting dictionary.
        if e.contains("-2741") { "Abrir SSH necesita Ghostty 1.3 o posterior.".into() } else { automation_error("Ghostty", e) }
    })
}

/// Most servers do not know Ghostty's own TERM, xterm-ghostty. The local shell at the
/// end keeps the window open, so that the reason of a failed connection can be read.
fn ghostty_command(arguments: &[String]) -> String {
    let script = format!("TERM=xterm-256color {}; exec \"${{SHELL:-/bin/zsh}}\" -l", shell_command(arguments));
    format!("/bin/sh -c {}", quote(&script))
}

fn shell_command(arguments: &[String]) -> String {
    std::iter::once(SSH).chain(arguments.iter().map(String::as_str)).map(quote).collect::<Vec<_>>().join(" ")
}

fn automation_error(app: &str, message: String) -> String {
    if message.contains("-1743") {
        format!("macOS bloqueó {app}. Permite VPS Monitor en Ajustes del Sistema > Privacidad y seguridad > Automatización.")
    } else {
        message
    }
}

fn open_warp(arguments: &[String], host: &str) -> Result<(), String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let directory = format!("{}/.warp/tab_configs", home());
    let path = format!("{directory}/com_vpsmonitor_app_ssh.toml");
    // JSON strings are valid TOML basic strings.
    let toml = |s: &str| serde_json::Value::from(s).to_string();
    let contents = format!(
        "name = \"VPS Monitor SSH\"\ntitle = {}\n\n[[panes]]\nid = \"ssh\"\ntype = \"terminal\"\ncommands = [{}]\nis_focused = true\n",
        toml(host),
        toml(&warp_command(arguments))
    );
    std::fs::create_dir_all(&directory)
        .and_then(|_| std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&path))
        .and_then(|mut file| {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            file.write_all(contents.as_bytes())
        })
        .map_err(|e| format!("No se pudo preparar Warp: {e}"))?;
    run("/usr/bin/open", &["-b", "dev.warp.Warp-Stable", "warp://tab_config/com_vpsmonitor_app_ssh?new_window=true"])
}

/// Warp only recognises SSH sessions typed the usual way: plain `ssh`, no `--`.
fn warp_command(arguments: &[String]) -> String {
    let words = arguments.iter().filter(|a| *a != "--").map(|a| {
        let plain = a.chars().all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
        if plain { a.clone() } else { quote(a) }
    });
    std::iter::once("ssh".to_string()).chain(words).collect::<Vec<_>>().join(" ")
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

fn run(program: &str, arguments: &[&str]) -> Result<(), String> {
    output(program, arguments).map(drop)
}

fn output(program: &str, arguments: &[&str]) -> Result<String, String> {
    let output = Command::new(program).args(arguments).output().map_err(|e| e.to_string())?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_string();
    if output.status.success() { Ok(text(&output.stdout)) } else { Err(text(&output.stderr)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(host: &str) -> Config {
        Config { host: host.into(), key_path: String::new(), ..Config::default() }
    }

    #[test]
    fn builds_arguments() {
        assert_eq!(arguments(&config("2001:db8::1")).unwrap(), ["-p", "22", "--", "root@2001:db8::1"]);
        let with_key = Config { key_path: "/tmp/it's".into(), port: "2222".into(), ..config("h") };
        let arguments = arguments(&with_key).unwrap();
        assert_eq!(arguments[..6], ["-p", "2222", "-o", "IdentitiesOnly=yes", "-i", "/tmp/it's"]);
        assert_eq!(warp_command(&arguments), r"ssh -p 2222 -o IdentitiesOnly=yes -i '/tmp/it'\''s' root@h");
        // Run it with a stand-in for ssh: the quoting has to survive two shells.
        let command = ghostty_command(&arguments).replace(SSH, "/usr/bin/printf").replace("-p", "%s|");
        let output = Command::new("/bin/sh").args(["-c", &command]).env("SHELL", "/usr/bin/true").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout), "2222|-o|IdentitiesOnly=yes|-i|/tmp/it's|--|root@h|");
    }

    #[test]
    fn rejects_unsafe_values() {
        for host in ["", "-oProxyCommand=x", "a;touch /tmp/x", "$(id)", "`id`", "a\nb"] {
            assert!(arguments(&config(host)).is_err(), "{host:?}");
        }
        for port in ["", "abc", "0", "65536"] {
            assert!(arguments(&Config { port: port.into(), ..config("h") }).is_err(), "{port:?}");
        }
    }

    /// The protocol itself, against a local shell. macOS has no /proc, so samples are empty.
    #[test]
    fn answers_several_requests_and_reports_the_end() {
        for shell in ["/bin/sh", "/bin/dash"] {
            let mut command = Command::new(shell);
            command.arg("-s");
            let mut session = Session::start(command).unwrap();
            assert!(!session.sample(false).unwrap().contains("FULL=1"));
            assert!(session.sample(true).unwrap().contains("FULL=1"));
            session.child.kill().unwrap();
            assert!(session.sample(false).is_err());
        }
    }

    #[test]
    fn reports_stderr_when_the_connection_fails() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "echo 'Permission denied' >&2; exit 255"]);
        assert_eq!(Session::start(command).err().unwrap(), "Permission denied");
    }

    /// Opens a real window: VPSMONITOR_TEST_GHOSTTY=1 cargo test ghostty_window
    #[test]
    fn ghostty_window() {
        if std::env::var("VPSMONITOR_TEST_GHOSTTY").is_ok() {
            open_terminal(&Config { terminal: "ghostty".into(), port: "1".into(), ..config("127.0.0.1") }).unwrap();
        }
    }

    /// Set VPSMONITOR_TEST_SSH_HOST and VPSMONITOR_TEST_SSH_KEY to run it.
    #[test]
    fn live_server() {
        let (Ok(host), Ok(key)) = (std::env::var("VPSMONITOR_TEST_SSH_HOST"), std::env::var("VPSMONITOR_TEST_SSH_KEY")) else {
            return;
        };
        let mut session = Session::open(&Config { key_path: key, ..config(&host) }).unwrap();
        let mut metrics = crate::metrics::Metrics::default();
        for full in [true, false, false] {
            let start = Instant::now();
            metrics.update(&session.sample(full).unwrap()).unwrap();
            println!("full={full} {:?}", start.elapsed());
            std::thread::sleep(Duration::from_secs(1));
        }
        println!("{metrics:?}");
        assert!(metrics.memory_total > 0.0 && metrics.cores > 0 && !metrics.disks.is_empty());
    }
}
