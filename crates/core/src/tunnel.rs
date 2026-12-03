use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use tokio::net::TcpStream;

use crate::error::{CoreError, CoreResult};
use crate::model::SshTunnelConfig;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct SshTunnel {
    local_port: u16,
    child: Option<Child>,
}

impl SshTunnel {
    pub async fn open(
        ssh: &SshTunnelConfig,
        remote_host: &str,
        remote_port: u16,
    ) -> CoreResult<Self> {
        if ssh.host.trim().is_empty() {
            return Err(CoreError::SshTunnel(
                "L'hôte SSH ne peut pas être vide.".into(),
            ));
        }

        // Pick an ephemeral free local port
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| CoreError::SshTunnel(format!("Impossible d'allouer un port local: {e}")))?;
        let local_port = listener
            .local_addr()
            .map_err(|e| CoreError::SshTunnel(e.to_string()))?
            .port();
        drop(listener);

        let forward_spec = format!("127.0.0.1:{local_port}:{remote_host}:{remote_port}");
        let target = if ssh.username.trim().is_empty() {
            ssh.host.trim().to_string()
        } else {
            format!("{}@{}", ssh.username.trim(), ssh.host.trim())
        };

        let mut cmd = Command::new("ssh");
        cmd.args([
            "-N",
            "-T",
            "-L",
            &forward_spec,
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=6",
            "-o",
            "ServerAliveInterval=30",
            "-o",
            "ServerAliveCountMax=3",
        ]);

        if ssh.port != 0 && ssh.port != 22 {
            cmd.args(["-p", &ssh.port.to_string()]);
        }

        if let Some(key) = &ssh.identity_file {
            let trimmed = key.trim();
            if !trimmed.is_empty() {
                cmd.args(["-i", trimmed]);
            }
        }

        cmd.arg(&target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd.spawn().map_err(|e| {
            CoreError::SshTunnel(format!(
                "Impossible de lancer OpenSSH (`ssh`): {e}. Vérifie qu'OpenSSH est installé."
            ))
        })?;

        // Wait until the local forwarded port starts accepting TCP connections
        let deadline = Instant::now() + Duration::from_secs(7);
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                let mut err_text = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = std::io::Read::read_to_string(&mut stderr, &mut err_text);
                }
                let detail = err_text.trim();
                return Err(CoreError::SshTunnel(if detail.is_empty() {
                    format!("Le processus SSH s'est arrêté ({status}).")
                } else {
                    detail.to_string()
                }));
            }

            if TcpStream::connect(("127.0.0.1", local_port)).await.is_ok() {
                return Ok(Self {
                    local_port,
                    child: Some(child),
                });
            }

            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CoreError::SshTunnel(format!(
                    "Délai dépassé (7s) lors de l'ouverture du tunnel SSH vers {target}."
                )));
            }

            tokio::time::sleep(Duration::from_millis(120)).await;
        }
    }

    pub fn local_port(&self) -> u16 {
        self.local_port
    }
}

impl Drop for SshTunnel {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
