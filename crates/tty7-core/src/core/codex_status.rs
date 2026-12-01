//! Short-lived, read-only observers of the existing local Codex app-server.
//! The official proxy relays the local socket; we use WebSocket framing and
//! only initialize a client and read status, never answering approvals.
//! See https://developers.openai.com/codex/app-server for the protocol.

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_websockets::{ClientBuilder, Limits, Message, WebSocketStream};

use serde_json::{Value, json};

const MAX_FRAME: usize = 1024 * 1024;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const WATCH_TIMEOUT: Duration = Duration::from_secs(30 * 60);

pub(super) fn spawn(body: &str) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut command = Command::new(exe);
    command
        .args(["agent-hook", "codex", "watch-status"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Do not let the hook runner's process-group cleanup kill the watcher.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    if let Ok(mut child) = super::proc::hide_console(&mut command).spawn() {
        let sent = child
            .stdin
            .take()
            .is_some_and(|mut input| input.write_all(body.as_bytes()).is_ok());
        if !sent {
            let _ = child.kill();
            let _ = child.wait();
        }
        // The hook exits immediately; its detached child is reaped by the OS.
    }
}

pub(super) fn watch(body: &str) {
    let Some(event) = super::cli_agent::parse_agent_event_body(body.as_bytes()) else {
        return;
    };
    let (Some(session), Some(_)) = (&event.session_id, &event.prompt) else {
        return;
    };
    let Ok(mut resolved) = serde_json::from_str::<Value>(body) else {
        return;
    };
    resolved["event"] = "waiting-resolved".into();

    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    let resumed = runtime.block_on(async {
        // The official proxy connects only to an existing server and honors
        // this hook's CODEX_HOME. It does not start or reconfigure Codex.
        let mut command = tokio::process::Command::new("codex");
        command
            .args(["app-server", "proxy"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        super::proc::hide_console_tokio(&mut command);
        let mut child = command.spawn()?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("missing proxy output"))?;
        let input = child
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("missing proxy input"))?;
        let result = tokio::time::timeout(WATCH_TIMEOUT, async {
            let (mut socket, _) = tokio::time::timeout(
                STARTUP_TIMEOUT,
                ClientBuilder::new()
                    .uri("ws://localhost/")?
                    .limits(Limits::default().max_payload_len(Some(MAX_FRAME)))
                    .connect_on(tokio::io::join(output, input)),
            )
            .await??;
            observe(&mut socket, session).await
        })
        .await;
        let _ = child.kill().await;
        let _ = child.wait().await;
        result?
    });
    if matches!(resumed, Ok(true)) {
        // Socket only: an observer must never write an OSC into Codex's TUI.
        let _ = crate::client::PaneClient::local().report_agent_event(
            0,
            std::process::id(),
            &resolved.to_string(),
        );
    }
}

async fn send<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    message: Value,
) -> anyhow::Result<()> {
    socket.send(Message::text(message.to_string())).await?;
    Ok(())
}

async fn receive<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
) -> anyhow::Result<Value> {
    while let Some(message) = socket.next().await {
        let message = message?;
        if let Some(text) = message.as_text() {
            return Ok(serde_json::from_str(text)?);
        }
        if message.is_close() {
            break;
        }
    }
    anyhow::bail!("Codex status connection closed")
}

async fn observe<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    session: &str,
) -> anyhow::Result<bool> {
    // Bound the whole initialization/snapshot phase, including servers that
    // stream unrelated notifications but never answer our requests.
    let ready =
        tokio::time::timeout(STARTUP_TIMEOUT, async {
            send(socket, json!({"id": 0, "method": "initialize", "params": {
            "clientInfo": {"name": "tty7_status_observer", "version": env!("CARGO_PKG_VERSION")}
        }})).await?;
            loop {
                let message = receive(socket).await?;
                if message.get("id") == Some(&json!(0)) {
                    if message.get("error").is_some() {
                        return Ok::<_, anyhow::Error>(None);
                    }
                    break;
                }
            }
            send(socket, json!({"method": "initialized"})).await?;
            send(
                socket,
                json!({"id": 1, "method": "thread/read", "params": {
                    "threadId": session, "includeTurns": false
                }}),
            )
            .await?;
            let mut state = StatusWatch::default();
            loop {
                let message = receive(socket).await?;
                let decision = state.update(session, &message);
                if decision.is_some() || state.snapshot {
                    return Ok(Some((state, decision)));
                }
            }
        })
        .await??;
    let Some((mut state, decision)) = ready else {
        return Ok(false);
    };
    if let Some(resolved) = decision {
        return Ok(resolved);
    }
    loop {
        if let Some(resolved) = state.update(session, &receive(socket).await?) {
            return Ok(resolved);
        }
    }
}

#[derive(Default)]
struct StatusWatch {
    snapshot: bool,
    saw_notification: bool,
    saw_wait: bool,
}

impl StatusWatch {
    /// None means keep watching; Some(false) means stop without changing tty7.
    fn update(&mut self, session: &str, message: &Value) -> Option<bool> {
        let status = if message.get("id") == Some(&json!(1)) {
            let thread = &message["result"]["thread"];
            if thread["id"].as_str() != Some(session) || !thread["status"].is_object() {
                return Some(false);
            }
            self.snapshot = true;
            // A notification is newer evidence than an in-flight read.
            if self.saw_notification {
                return None;
            }
            &thread["status"]
        } else if message["method"] == "thread/status/changed"
            && message["params"]["threadId"].as_str() == Some(session)
        {
            self.saw_notification = true;
            &message["params"]["status"]
        } else {
            return None;
        };
        match status["type"].as_str() {
            Some("active") => {
                let Some(flags) = status["activeFlags"].as_array() else {
                    return Some(false);
                };
                if flags.iter().any(|flag| {
                    matches!(
                        flag.as_str(),
                        Some("waitingOnApproval" | "waitingOnUserInput")
                    )
                }) {
                    self.saw_wait = true;
                } else if flags.is_empty() && self.saw_wait {
                    return Some(true);
                }
                None
            }
            // Cancellation, completion and unload remain the real hooks' job.
            _ => Some(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active(flags: &[&str]) -> Value {
        json!({"type": "active", "activeFlags": flags})
    }

    fn changed(session: &str, status: Value) -> Value {
        json!({"method": "thread/status/changed", "params": {
            "threadId": session, "status": status
        }})
    }

    fn snapshot(status: Value) -> Value {
        json!({"id": 1, "result": {"thread": {"id": "s", "status": status}}})
    }

    fn replay(initial: Value, updates: Vec<Value>) -> bool {
        let mut state = StatusWatch::default();
        for message in std::iter::once(snapshot(initial)).chain(updates) {
            if let Some(resolved) = state.update("s", &message) {
                return resolved;
            }
        }
        false
    }

    #[test]
    fn approval_resolution_does_not_wait_for_tool_completion() {
        assert!(replay(
            active(&["waitingOnApproval"]),
            vec![
                changed("other", active(&[])),
                changed("s", active(&["waitingOnApproval", "waitingOnUserInput"])),
                changed("s", active(&["waitingOnUserInput"])),
                changed("s", active(&[])),
            ]
        ));
    }

    #[test]
    fn pending_or_unknown_flags_never_resolve_a_wait() {
        for flags in [
            vec!["waitingOnApproval"],
            vec!["waitingOnUserInput"],
            vec!["futureFlag"],
        ] {
            assert!(!replay(
                active(&["waitingOnApproval"]),
                vec![changed("s", active(&flags)), changed("other", active(&[])),]
            ));
        }
    }

    #[test]
    fn initial_active_is_not_evidence_the_permission_hook_has_returned() {
        assert!(!replay(active(&[]), vec![changed("s", active(&[]))]));
        assert!(replay(
            active(&[]),
            vec![
                changed("s", active(&["waitingOnApproval"])),
                changed("s", active(&[])),
            ]
        ));
    }

    #[test]
    fn ended_or_unavailable_threads_do_not_resume() {
        for status in [
            json!({"type": "idle"}),
            json!({"type": "notLoaded"}),
            json!({"type": "systemError"}),
            json!({}),
        ] {
            assert!(!replay(
                active(&["waitingOnApproval"]),
                vec![changed("s", status), changed("s", active(&[])),]
            ));
        }
        assert!(
            !StatusWatch::default()
                .update("s", &json!({"id": 1, "error": {}}))
                .unwrap()
        );
    }

    #[test]
    fn an_old_snapshot_does_not_clear_a_new_wait() {
        let mut state = StatusWatch::default();
        assert_eq!(
            state.update("s", &changed("s", active(&["waitingOnApproval"]))),
            None
        );
        assert_eq!(state.update("s", &snapshot(active(&[]))), None);
        assert!(state.snapshot);
        assert_eq!(state.update("s", &changed("s", active(&[]))), Some(true));
    }

    #[tokio::test]
    async fn official_websocket_transport_and_read_only_handshake() {
        let (client, server) = tokio::io::duplex(16384);
        let server = async {
            let (_, mut socket) = tokio_websockets::ServerBuilder::new()
                .accept(server)
                .await
                .unwrap();
            assert_eq!(receive(&mut socket).await.unwrap()["method"], "initialize");
            send(&mut socket, json!({"id": 0, "result": {}}))
                .await
                .unwrap();
            assert_eq!(receive(&mut socket).await.unwrap()["method"], "initialized");
            assert_eq!(
                receive(&mut socket).await.unwrap(),
                json!({
                    "id": 1, "method": "thread/read", "params": {"threadId": "s", "includeTurns": false}
                })
            );
            send(&mut socket, snapshot(active(&["waitingOnApproval"])))
                .await
                .unwrap();
            // Other clients may still be answering a different approval.
            send(&mut socket, changed("s", active(&["waitingOnApproval"])))
                .await
                .unwrap();
            send(&mut socket, changed("s", active(&[]))).await.unwrap();
        };
        let client = async {
            let (mut socket, _) = ClientBuilder::new()
                .uri("ws://localhost/")
                .unwrap()
                .connect_on(client)
                .await
                .unwrap();
            assert!(observe(&mut socket, "s").await.unwrap());
        };
        tokio::join!(server, client);
    }

    #[tokio::test]
    #[ignore = "requires a running local Codex session and explicit read-only socket access"]
    async fn live_local_codex_read_only_probe() {
        let session = std::env::var("TTY7_TEST_CODEX_SESSION").expect("explicit target session");
        let mut child = tokio::process::Command::new("codex")
            .args(["app-server", "proxy"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let result = tokio::time::timeout(STARTUP_TIMEOUT, async {
            let stream = tokio::io::join(child.stdout.take().unwrap(), child.stdin.take().unwrap());
            let (mut socket, _) = ClientBuilder::new()
                .uri("ws://localhost/")
                .unwrap()
                .connect_on(stream)
                .await
                .unwrap();
            send(
                &mut socket,
                json!({"id": 0, "method": "initialize", "params": {
                    "clientInfo": {"name": "tty7_status_observer", "version": "26.10.0"}
                }}),
            )
            .await
            .unwrap();
            loop {
                let msg = receive(&mut socket).await.unwrap();
                if msg.get("id") == Some(&json!(0)) {
                    assert!(msg.get("error").is_none());
                    break;
                }
            }
            send(&mut socket, json!({"method": "initialized"}))
                .await
                .unwrap();
            send(
                &mut socket,
                json!({"id": 1, "method": "thread/read", "params": {
                    "threadId": session, "includeTurns": false
                }}),
            )
            .await
            .unwrap();
            loop {
                let msg = receive(&mut socket).await.unwrap();
                if msg.get("id") == Some(&json!(1)) {
                    assert_eq!(
                        msg["result"]["thread"]["id"].as_str(),
                        Some(session.as_str())
                    );
                    assert!(msg["result"]["thread"]["status"].is_object());
                    println!("runtime status: {}", msg["result"]["thread"]["status"]);
                    break;
                }
            }
        })
        .await;
        let _ = child.kill().await;
        let _ = child.wait().await;
        result.unwrap();
    }
}
