use std::io::{self, BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use ssh_dash_core::ssh_client;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TunnelSide {
    Local,
    Remote,
}

impl TunnelSide {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Local => "Locale (-L)",
            Self::Remote => "Remoto (-R)",
        }
    }

    pub(crate) fn flag(self) -> &'static str {
        match self {
            Self::Local => "-L",
            Self::Remote => "-R",
        }
    }
}

fn tunnel_command(
    alias: &str,
    side: TunnelSide,
    port: u16,
    host: &str,
    destination: u16,
) -> Command {
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let spec = format!("127.0.0.1:{port}:{host}:{destination}");
    let mut command = ssh_client("ssh", false);
    command
        .args([
            "-o",
            "LogLevel=DEBUG1",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "ControlPath=none",
            "-N",
            side.flag(),
            &spec,
            "--",
            alias,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    command
}

pub(crate) struct TunnelProcess {
    child: Child,
    messages: Receiver<String>,
    started: Instant,
    startup: Startup,
}

pub(crate) enum TunnelPoll {
    Starting,
    Active,
    Ended(String),
}

impl TunnelProcess {
    pub(crate) fn start(
        alias: &str,
        side: TunnelSide,
        port: u16,
        host: &str,
        destination: u16,
    ) -> io::Result<Self> {
        let child = tunnel_command(alias, side, port, host, destination).spawn()?;
        let (sender, messages) = mpsc::channel();
        let mut process = Self {
            child,
            messages,
            started: Instant::now(),
            startup: Startup::new(side, port),
        };
        let stderr = process
            .child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("diagnostica OpenSSH non disponibile"))?;
        std::thread::Builder::new()
            .name("ssh-dash-tunnel".to_string())
            .spawn(move || {
                let mut reader = BufReader::new(stderr);
                let mut line = Vec::new();
                while matches!(reader.read_until(b'\n', &mut line), Ok(size) if size > 0) {
                    let text = String::from_utf8_lossy(&line);
                    let text = text.trim();
                    if !text.is_empty()
                        && (!text.starts_with("debug") || is_forwarding_log(text))
                        && sender.send(text.chars().take(500).collect()).is_err()
                    {
                        break;
                    }
                    line.clear();
                }
            })?;
        Ok(process)
    }

    pub(crate) fn poll(&mut self) -> TunnelPoll {
        let disconnected = loop {
            match self.messages.try_recv() {
                Ok(line) => self.startup.observe(&line),
                Err(mpsc::TryRecvError::Disconnected) => break true,
                Err(mpsc::TryRecvError::Empty) => break false,
            }
        };

        match self.child.try_wait() {
            Ok(Some(status)) if disconnected => TunnelPoll::Ended(
                self.startup
                    .failure()
                    .unwrap_or_else(|| format!("Processo SSH terminato ({status})")),
            ),
            Ok(Some(_)) => TunnelPoll::Starting,
            Ok(None) if self.startup.ready => TunnelPoll::Active,
            Ok(None) if self.started.elapsed() < Duration::from_secs(20) => TunnelPoll::Starting,
            Ok(None) => {
                TunnelPoll::Ended(self.startup.failure().unwrap_or_else(|| {
                    "OpenSSH non ha confermato il tunnel entro 20 secondi".into()
                }))
            }
            Err(error) => TunnelPoll::Ended(format!("Impossibile controllare OpenSSH: {error}")),
        }
    }
}

impl Drop for TunnelProcess {
    fn drop(&mut self) {
        if self.child.kill().is_ok() {
            let _ = self.child.wait();
        }
    }
}

fn is_forwarding_log(line: &str) -> bool {
    line.contains("Local forwarding listening on ")
        || line.contains("Entering interactive session.")
        || line.contains("remote forward success for: listen ")
        || line.contains("bind [")
}

struct Startup {
    side: TunnelSide,
    port: u16,
    local_listener: bool,
    ready: bool,
    bind_error: Option<String>,
    last_error: Option<String>,
}

impl Startup {
    fn new(side: TunnelSide, port: u16) -> Self {
        Self {
            side,
            port,
            local_listener: false,
            ready: false,
            bind_error: None,
            last_error: None,
        }
    }

    fn observe(&mut self, line: &str) {
        if self.side == TunnelSide::Local {
            if line.ends_with(&format!(
                "Local forwarding listening on 127.0.0.1 port {}.",
                self.port
            )) {
                self.local_listener = true;
            }
            if line.contains(&format!("bind [127.0.0.1]:{}:", self.port)) {
                self.bind_error = Some(line.to_string());
            }
            if line.ends_with("Entering interactive session.")
                && self.local_listener
                && self.bind_error.is_none()
            {
                self.ready = true;
            }
        } else if let Some((_, rest)) = line.split_once("remote forward success for: listen ") {
            let listen = rest.split(',').next().unwrap_or_default();
            if listen == format!("127.0.0.1:{}", self.port) {
                self.ready = true;
            }
        }
        if !line.starts_with("debug") {
            self.last_error = Some(line.to_string());
        }
    }

    fn failure(&self) -> Option<String> {
        self.bind_error.clone().or_else(|| self.last_error.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::{tunnel_command, Startup, TunnelSide};

    #[test]
    fn command_keeps_alias_and_uses_a_loopback_listener() {
        let command = tunnel_command("saved-alias", TunnelSide::Local, 8080, "2001:db8::1", 2222);
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            &args[args.len() - 5..],
            [
                "-N",
                "-L",
                "127.0.0.1:8080:[2001:db8::1]:2222",
                "--",
                "saved-alias"
            ]
        );
    }

    #[test]
    fn local_tunnel_waits_for_binding_and_surfaces_the_error() {
        let mut status = Startup::new(TunnelSide::Local, 8080);
        status.observe("debug1: Local forwarding listening on 127.0.0.1 port 8080.");
        assert!(!status.ready);
        status.observe("bind [127.0.0.1]:8080: Address already in use");
        status.observe("debug1: Entering interactive session.");
        assert!(!status.ready);
        assert!(status.failure().unwrap().contains("Address already in use"));

        let mut working = Startup::new(TunnelSide::Local, 8080);
        working.observe("debug1: Local forwarding listening on 127.0.0.1 port 8080.");
        working.observe("debug1: Entering interactive session.");
        assert!(working.ready);
    }

    #[test]
    fn remote_tunnel_waits_for_its_forwarding_acknowledgment() {
        let mut status = Startup::new(TunnelSide::Remote, 8080);
        status.observe("debug1: Entering interactive session.");
        status.observe(
            "debug1: remote forward success for: listen 127.0.0.1:9090, connect localhost:22",
        );
        assert!(!status.ready);
        status.observe(
            "debug1: remote forward success for: listen 127.0.0.1:8080, connect localhost:22",
        );
        assert!(status.ready);
    }
}
