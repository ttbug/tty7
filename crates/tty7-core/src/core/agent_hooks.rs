use std::io;
use std::io::{IsTerminal as _, Read as _};
use std::path::{Path, PathBuf};

use crate::core::cli_agent::{AGENT_EVENT_SENTINEL, CLIAgent};
use crate::host::Host;

pub const TTY7_ENV_MARKER: &str = "TTY7";

const GROK_HOOK_ENV: &str = "GROK_HOOK_EVENT";

const MAX_STDIN: u64 = 64 * 1024;

pub fn run_agent_hook(agent: &str, event: &str) {
    detach_console();
    let agent = effective_agent(agent, std::env::var_os(GROK_HOOK_ENV).is_some());
    let has_tty7_marker = std::env::var_os(TTY7_ENV_MARKER).is_some();
    // MiniMax's official runner filters custom environment variables. The
    // process ancestry is the fallback proof that its command belongs to a
    // tty7 pane rather than an unrelated terminal.
    let tty7_process_owner = agent == HookAgent::MiniMaxCode.slug()
        && !has_tty7_marker
        && tty7_process_owns_hook_terminal();
    if !hook_runner_enabled(agent, has_tty7_marker, tty7_process_owner) {
        return;
    }
    let mut input = String::new();
    if !std::io::stdin().is_terminal() {
        let _ = std::io::stdin().take(MAX_STDIN).read_to_string(&mut input);
    }
    let input = hook_payload(agent, input, |k| std::env::var(k).ok());
    if agent == "codex" && event == "watch-status" {
        super::codex_status::watch(&input);
        return;
    }
    let Some(event) = effective_event(agent, event, &input) else {
        return;
    };
    let body = build_hook_body(agent, event, &input);
    if report_to_daemon(agent, &body) {
        if agent == "codex" && matches!(event, "permission-request" | "question-asked") {
            super::codex_status::spawn(&body);
        }
        return;
    }
    // A shared Codex app-server can belong to another terminal. Its tty is
    // not the session's, so an unowned report must stay on the socket path.
    if has_tty7_marker || tty7_process_owner {
        write_to_controlling_tty(&hook_sequence(&tty_body(&body)));
    }
}

/// Hand the report to the daemon that owns this pane, over its socket.
///
/// The tty is the channel of last resort. The agent draws on it too, and a
/// tty write is not atomic — on macOS the kernel parks a writer mid-write
/// whenever the output queue is full, which is exactly when an agent is busy
/// redrawing — so the agent's output can land inside the sequence, break it,
/// and leave the rest of it on screen as text. The socket has no such
/// neighbour. It only works where the daemon runs, though: a hook the
/// environment points at no daemon, at a daemon that predates this message,
/// or at a pane it does not run in (see `DaemonPane::report_agent_event`)
/// falls back to the tty.
fn report_to_daemon(agent: &str, body: &str) -> bool {
    let named = std::env::var(crate::daemon::pane::TTY7_PANE_ENV).ok();
    let Some(pane) = hook_report_pane(agent, named.as_deref()) else {
        return false;
    };
    crate::client::PaneClient::local()
        .report_agent_event(pane, std::process::id(), body)
        .is_ok()
}

fn hook_report_pane(agent: &str, named: Option<&str>) -> Option<u64> {
    named
        .and_then(|p| p.trim().parse::<u64>().ok())
        // Zero is not a real pane: ask the daemon to resolve Codex's report
        // by its session/directory when the shared app-server has no pane.
        .or_else(|| (agent == "codex").then_some(0))
}

#[cfg(not(unix))]
fn detach_console() {
    use windows_sys::Win32::System::Console::FreeConsole;
    unsafe {
        FreeConsole();
    }
}

#[cfg(unix)]
fn detach_console() {}

/// The event's payload: what the agent wrote on stdin, or — for jcode, which
/// leaves stdin closed and describes the event in its environment instead —
/// the JSON mirror it exports as `JCODE_HOOK_PAYLOAD` (`session_id`, `cwd`,
/// and the event's own fields).
fn hook_payload(agent: &str, stdin: String, env: impl Fn(&str) -> Option<String>) -> String {
    if agent == "jcode"
        && stdin.trim().is_empty()
        && let Some(payload) = env("JCODE_HOOK_PAYLOAD").filter(|p| !p.trim().is_empty())
    {
        return payload;
    }
    stdin
}

fn effective_agent(agent: &str, ran_by_grok: bool) -> &str {
    if ran_by_grok { "grok" } else { agent }
}

fn hook_runner_enabled(agent: &str, has_tty7_marker: bool, tty7_process_owner: bool) -> bool {
    has_tty7_marker
        || agent == "codex"
        || (agent == HookAgent::MiniMaxCode.slug() && tty7_process_owner)
}

#[cfg(unix)]
fn tty7_process_owns_hook_terminal() -> bool {
    use std::process::Command;

    let mut pid = unsafe { libc::getppid() };
    for _ in 0..16 {
        if pid <= 1 {
            break;
        }
        let Ok(output) = Command::new("ps")
            .args(["-o", "ppid=", "-o", "comm=", "-p", &pid.to_string()])
            .output()
        else {
            return false;
        };
        let line = String::from_utf8_lossy(&output.stdout);
        let Some((parent, name)) = parse_hook_ancestor(&line) else {
            return false;
        };
        if is_tty7_host_exe(name) {
            return true;
        }
        if parent <= 1 || parent == pid {
            break;
        }
        pid = parent;
    }
    false
}

#[cfg(any(unix, test))]
fn parse_hook_ancestor(line: &str) -> Option<(i32, &str)> {
    let (parent, name) = line.trim().split_once(char::is_whitespace)?;
    let name = name.trim_start();
    if name.is_empty() {
        return None;
    }
    Some((parent.parse().ok()?, name))
}

#[cfg(not(unix))]
fn tty7_process_owns_hook_terminal() -> bool {
    let procs = crate::daemon::winproc::snapshot();
    ancestor_pids(&procs).into_iter().any(|pid| {
        procs
            .iter()
            .find(|process| process.pid == pid)
            .is_some_and(|process| is_tty7_host_exe(&process.name))
    })
}

// The tools that stop a turn to ask the user a question: Claude's
// `AskUserQuestion` and Codex's `request_user_input`. Neither goes through a
// permission prompt, so their `PreToolUse` is the only sign the turn is now
// waiting on the user.
use crate::core::pending_prompt::QUESTION_TOOLS;

fn effective_event<'a>(agent: &str, event: &'a str, stdin_json: &str) -> Option<&'a str> {
    if event == "tool-start" {
        let payload = serde_json::from_str::<serde_json::Value>(stdin_json).ok()?;
        let tool = payload.get("tool_name").and_then(|t| t.as_str())?;
        if QUESTION_TOOLS.contains(&tool) {
            return Some("question-asked");
        }
        // A /goal check can send Claude back to work after Stop without
        // another UserPromptSubmit. Only the main session can resume itself.
        return (agent == "claude"
            && !tool.trim().is_empty()
            && payload["session_id"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
            && !is_claude_subagent(&payload))
        .then_some("tool-start");
    }
    // Antigravity has no turn-start event, only `PreInvocation` before every
    // model call. The first call of a turn starts it; later ones are the same
    // turn still working, and must not count as new prompts. `Stop` with
    // `fullyIdle: false` ends one execution loop while more are queued.
    if agent == "antigravity"
        && let Ok(payload) = serde_json::from_str::<serde_json::Value>(stdin_json)
    {
        if event == "prompt-submit"
            && payload
                .get("invocationNum")
                .and_then(|n| n.as_u64())
                .unwrap_or(0)
                > 0
        {
            return Some("tool-complete");
        }
        if event == "stop" && payload.get("fullyIdle").and_then(|v| v.as_bool()) == Some(false) {
            return None;
        }
    }
    // These agents also emit SessionStart after compacting the active turn.
    // Preserve its status until a real turn or session boundary arrives.
    if matches!(agent, "claude" | "qodercli" | "qoderclicn" | "codebuddy")
        && event == "session-start"
        && let Ok(payload) = serde_json::from_str::<serde_json::Value>(stdin_json)
        && payload.get("source").and_then(|value| value.as_str()) == Some("compact")
    {
        return None;
    }
    if matches!(agent, "copilot" | "grok" | "droid" | "gemini") && event == "notification" {
        let blocks = stdin_json.contains("elicitation_dialog")
            || (matches!(agent, "copilot" | "droid") && stdin_json.contains("permission_prompt"))
            // Gemini's only notification kind so far, but naming it keeps a
            // future non-blocking one from being read as a block.
            || (agent == "gemini" && stdin_json.contains("ToolPermission"));
        return blocks.then_some("permission-request");
    }
    Some(event)
}

#[cfg(test)]
fn build_hook_sequence(agent: &str, event: &str, stdin_json: &str) -> Vec<u8> {
    hook_sequence(&build_hook_body(agent, event, stdin_json))
}

/// The report as it goes out on the tty: the body wrapped in the OSC 777
/// notification the daemon's reader looks for.
fn hook_sequence(body: &str) -> Vec<u8> {
    format!("\x1b]777;notify;{AGENT_EVENT_SENTINEL};{body}\x07").into_bytes()
}

fn is_claude_subagent(payload: &serde_json::Value) -> bool {
    payload["agent_id"].as_str().is_some_and(|v| !v.is_empty())
}

/// The report itself, as JSON — see `cli_agent::parse_agent_event_body`.
fn build_hook_body(agent: &str, event: &str, stdin_json: &str) -> String {
    let payload: serde_json::Value =
        serde_json::from_str(stdin_json).unwrap_or(serde_json::json!({}));
    let mut body = serde_json::json!({
        "v": 1,
        "agent": agent,
        "event": event,
    });
    for (key, alias) in [
        ("session_id", "sessionId"),
        // Cursor names it after the conversation; only its `sessionStart`
        // repeats the same id as `session_id`.
        ("session_id", "conversation_id"),
        ("message", "message"),
        ("cwd", "cwd"),
        // Goose spells the working directory its own way.
        ("cwd", "working_dir"),
        // What started a session — see `cli_agent::AgentEvent::source`.
        ("source", "source"),
    ] {
        if let Some(v) = payload
            .get(key)
            .or_else(|| payload.get(alias))
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
        {
            body[key] = serde_json::Value::String(v.to_string());
        }
    }
    if let Some(message) = body.get_mut("message")
        && let Some(text) = message.as_str()
    {
        *message = clip_chars(text, MESSAGE_MAX).into();
    }
    // Antigravity names the session after the conversation, in camelCase.
    // Scoped to it: the alias table is last-write-wins, and another agent's
    // unrelated `conversationId` must not replace its real session id.
    if agent == "antigravity"
        && body.get("session_id").is_none()
        && let Some(id) = payload
            .get("conversationId")
            .or_else(|| payload.get("conversation_id"))
            .or_else(|| payload.get("session_id"))
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
    {
        body["session_id"] = serde_json::Value::String(id.to_string());
    }
    // Cursor puts `cwd` only on its tool events; the rest carry the workspace
    // roots instead, and the first of those is where the session runs.
    // Antigravity's `workspacePaths` is the same list under its own name.
    // A Claude Code subagent's hooks carry its `agent_id`, and a `cwd` that is
    // the subagent's own (its worktree). The pane follows the main session, so
    // those are left out: parallel subagents would otherwise take turns
    // rewriting the pane's directory.
    if agent == "claude" && is_claude_subagent(&payload) {
        body.as_object_mut().map(|o| o.remove("cwd"));
    } else if body.get("cwd").is_none()
        && let Some(root) = payload
            .get("workspace_roots")
            .or_else(|| payload.get("workspacePaths"))
            .and_then(|r| r.as_array())
            .and_then(|r| r.first())
            .and_then(|r| r.as_str())
            .filter(|r| !r.is_empty())
    {
        body["cwd"] = serde_json::Value::String(root.to_string());
    }
    if agent == "claude" {
        claude_readout(event, &payload, &mut body);
        // Keep the Stop readout, but do not announce completion while
        // Claude reports in-flight work. Never forward task contents.
        if event == "stop"
            && payload["background_tasks"]
                .as_array()
                .is_some_and(|tasks| !tasks.is_empty())
        {
            body["event"] = "background-work".into();
        }
    } else if agent == "codex" {
        codex_readout(event, &payload, &mut body);
    }
    if let Some(prompt) =
        crate::core::pending_prompt::from_hook_payload(event, &payload, fresh_prompt_id)
        && let Ok(prompt) = serde_json::to_value(prompt)
    {
        body["prompt"] = prompt;
    }
    body.to_string()
}

/// An id for a prompt whose payload names none. Each hook is a process of
/// its own, so its pid and the time it ran tell two prompts apart, the same
/// question asked twice included.
fn fresh_prompt_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("tty7-{nanos:x}-{:x}", std::process::id())
}

/// The longest body the tty fallback sends with its prompt still in. The
/// daemon drops an OSC payload past 8 KiB (`osc::MAX_PAYLOAD`), the whole
/// event with it, and every byte is one the agent's own drawing can cut in
/// on. A prompt that does not fit is left out; the status still goes through.
const TTY_BODY_MAX: usize = 4 * 1024;

fn tty_body(body: &str) -> std::borrow::Cow<'_, str> {
    if body.len() <= TTY_BODY_MAX {
        return body.into();
    }
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(body) else {
        return body.into();
    };
    if let Some(fields) = value.as_object_mut() {
        fields.remove("prompt");
    }
    value.to_string().into()
}

/// How much of the end of a transcript is read for the latest reply. One
/// assistant entry is a few KiB; this is room for a long tool result after it.
const TRANSCRIPT_TAIL: u64 = 512 * 1024;

/// How long `Stop` waits for its turn's reply to reach the transcript, and
/// how often it looks meanwhile.
const TRANSCRIPT_CATCH_UP: std::time::Duration = std::time::Duration::from_millis(600);
const TRANSCRIPT_POLL: std::time::Duration = std::time::Duration::from_millis(40);

/// What Claude Code says about its settings, for the composer's toolbar:
/// permission mode, model, the effort level.
///
/// Worked out here, in the hook, because the hook runs where the agent runs —
/// on a remote host its transcript and settings are only readable there.
fn claude_readout(event: &str, payload: &serde_json::Value, body: &mut serde_json::Value) {
    claude_readout_with_sources(
        event,
        payload,
        body,
        claude_model_catalogs,
        claude_settings,
        |key| std::env::var(key).ok(),
    );
}

fn claude_readout_with_sources(
    event: &str,
    payload: &serde_json::Value,
    body: &mut serde_json::Value,
    load_catalogs: impl Fn() -> Vec<serde_json::Value>,
    load_settings: impl Fn() -> serde_json::Value,
    env: impl Fn(&str) -> Option<String>,
) {
    let str_of = |v: Option<&serde_json::Value>| {
        v.and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    if let Some(mode) = str_of(payload.get("permission_mode")) {
        body["permission_mode"] = mode.into();
    }
    let payload_model = str_of(payload.get("model"));
    let transcript_path = str_of(payload.get("transcript_path"));
    let mut turn_used_tokens: Option<u64> = None;
    let mut transcript_model: Option<String> = None;
    // A new session names its model. After that only a finished turn says
    // which it is: the model that wrote the reply `Stop` carries. Any other
    // reply in the transcript may be from before a `/model`, or from before
    // a resume under another `--model` — and saying nothing beats that.
    let model = payload_model.clone().or_else(|| {
        if event != "stop" {
            return None;
        }
        let reply = str_of(payload.get("last_assistant_message"))?;
        let path = transcript_path.as_deref()?;
        let prompt_id = str_of(payload.get("prompt_id"));
        let info = turn_reply_info(Path::new(path), &reply, prompt_id.as_deref())?;
        turn_used_tokens = info.used_tokens;
        Some(info.model)
    });
    if let Some(model) = &model {
        body["model"] = model.clone().into();
    }

    let catalogs = std::cell::OnceCell::new();
    let get_catalogs = || catalogs.get_or_init(&load_catalogs);
    let settings = std::cell::OnceCell::new();
    let get_settings = || settings.get_or_init(&load_settings);

    // Claude says the level it is running at, when it says it — and at the
    // end of a turn it says it whenever the model takes one, so a finished
    // turn without it ran on a model that does not: that is reported as an
    // empty level. So is one for a model Claude's own model catalog lists
    // without effort levels. Otherwise the environment wins over the settings
    // file, as it does for Claude — read only for a model this event names,
    // since the file may set it per model.
    let effort = str_of(payload.get("effort").and_then(|e| e.get("level"))).or_else(|| {
        let model = model.as_deref()?;
        if event == "stop" || catalog_says_no_effort(get_catalogs(), model) {
            return Some(String::new());
        }
        env("CLAUDE_CODE_EFFORT_LEVEL")
            .filter(|e| !e.is_empty())
            .or_else(|| configured_effort(get_settings(), Some(model)))
    });
    if let Some(effort) = effort {
        body["effort"] = effort.into();
    }

    let source = str_of(payload.get("source"));
    let should_read_usage = event == "stop"
        || event == "tool-complete"
        || (event == "session-start" && source.as_deref() == Some("resume"));
    if should_read_usage {
        let used = turn_used_tokens.or_else(|| {
            let path = transcript_path.as_deref()?;
            let tail = transcript_tail(Path::new(path), &mut None)?;
            let (m, used) = claude_latest_transcript_usage(&tail)?;
            transcript_model = m;
            Some(used)
        });
        if let Some(used) = used {
            let settings_model = str_of(get_settings().get("model"));
            let env_model = env("ANTHROPIC_MODEL").filter(|s| !s.trim().is_empty());
            let mut candidates: Vec<&str> = Vec::new();
            for c in [
                payload_model.as_deref(),
                model.as_deref(),
                transcript_model.as_deref(),
                settings_model.as_deref(),
                env_model.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                if !candidates.contains(&c) {
                    candidates.push(c);
                }
            }
            if let Some(window) = claude_context_window(get_catalogs(), &candidates, used)
                && window > 0
            {
                body["context_used_tokens"] = used.into();
                body["context_window_tokens"] = window.into();
            }
        }
    }
}

fn non_empty_str(value: Option<&serde_json::Value>) -> Option<String> {
    value
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn codex_config_dir() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".codex")))
}

/// What Codex says about its current model, reasoning effort, and context window usage.
fn codex_readout(event: &str, payload: &serde_json::Value, body: &mut serde_json::Value) {
    let codex_home = codex_config_dir();
    codex_readout_with_home(event, payload, codex_home.as_deref(), body);
}

fn codex_readout_with_home(
    event: &str,
    payload: &serde_json::Value,
    codex_home: Option<&Path>,
    body: &mut serde_json::Value,
) {
    let mut model = non_empty_str(payload.get("model"));
    let mut effort = non_empty_str(payload.get("effort"))
        .or_else(|| non_empty_str(payload.get("effort").and_then(|e| e.get("level"))))
        .or_else(|| non_empty_str(payload.get("reasoning_effort")))
        .or_else(|| non_empty_str(payload.get("model_reasoning_effort")));

    let session_reset = event == "session-start"
        && matches!(
            non_empty_str(payload.get("source")).as_deref(),
            Some("clear" | "startup")
        );
    let want_usage = !session_reset
        && matches!(
            event,
            "stop" | "tool-complete" | "prompt-submit" | "session-start"
        );
    let mut context_usage: Option<(u64, u64)> = None;

    if model.is_none() || effort.is_none() || want_usage {
        let rollout = non_empty_str(payload.get("transcript_path"))
            .map(PathBuf::from)
            .or_else(|| {
                let home = codex_home?;
                let session_id = non_empty_str(body.get("session_id"))?;
                find_codex_rollout(&home.join("sessions"), &format!("-{session_id}"), 0)
            });
        if let Some(tail) = rollout
            .as_deref()
            .and_then(|path| transcript_tail(path, &mut None))
        {
            if (model.is_none() || effort.is_none())
                && let Some((turn_model, turn_effort)) = codex_latest_turn_context(&tail)
            {
                if model.is_none() {
                    model = turn_model;
                }
                if effort.is_none() {
                    effort = turn_effort;
                }
            }
            if want_usage {
                context_usage = codex_latest_context_usage(&tail);
            }
        }
    }

    if event == "session-start"
        && (model.is_none() || effort.is_none())
        && let Some(home) = codex_home
        && let Some((cfg_model, cfg_effort)) = read_codex_config_defaults(&home.join("config.toml"))
    {
        if model.is_none() {
            model = cfg_model;
        }
        if effort.is_none() {
            effort = cfg_effort;
        }
    }

    if let Some(model) = model {
        body["model"] = model.into();
    }
    if let Some(effort) = effort {
        body["effort"] = effort.into();
    }
    if let Some((used, window)) = context_usage
        && window > 0
    {
        body["context_used_tokens"] = used.into();
        body["context_window_tokens"] = window.into();
    }
}

fn find_codex_rollout(dir: &Path, suffix: &str, depth: usize) -> Option<PathBuf> {
    if depth > 4 {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_file() {
            let name = path.file_name().and_then(|n| n.to_str());
            let stem = path.file_stem().and_then(|s| s.to_str());
            let ext = path.extension().and_then(|e| e.to_str());
            if name.is_some_and(|n| n.starts_with("rollout-"))
                && ext == Some("jsonl")
                && stem.is_some_and(|s| s.ends_with(suffix))
            {
                return Some(path);
            }
        } else if file_type.is_dir()
            && depth < 4
            && let Some(found) = find_codex_rollout(&path, suffix, depth + 1)
        {
            return Some(found);
        }
    }
    None
}

fn codex_latest_turn_context(tail: &str) -> Option<(Option<String>, Option<String>)> {
    for line in tail.lines().rev() {
        let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if record.get("type").and_then(|t| t.as_str()) != Some("turn_context") {
            continue;
        }
        let Some(p) = record.get("payload") else {
            continue;
        };
        let model = non_empty_str(p.get("model"));
        let effort = non_empty_str(p.get("effort"))
            .or_else(|| non_empty_str(p.get("reasoning_effort")))
            .or_else(|| non_empty_str(p.pointer("/collaboration_mode/settings/reasoning_effort")));
        return Some((model, effort));
    }
    None
}

/// Latest `(used_tokens, model_context_window)` in a Codex rollout tail.
/// Stops at compaction markers so pre-compaction counts are never resurrected.
fn codex_latest_context_usage(tail: &str) -> Option<(u64, u64)> {
    for line in tail.lines().rev() {
        let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let record_type = record.get("type").and_then(|t| t.as_str());
        if record_type == Some("compacted") {
            return None;
        }
        if record_type != Some("event_msg") {
            continue;
        }
        let Some(payload) = record.get("payload") else {
            continue;
        };
        match payload.get("type").and_then(|t| t.as_str()) {
            Some("context_compacted") => return None,
            Some("token_count") => {
                let Some(info) = payload.get("info").filter(|v| v.is_object()) else {
                    continue;
                };
                let Some(window) = info
                    .get("model_context_window")
                    .and_then(|v| v.as_u64())
                    .filter(|&w| w > 0)
                else {
                    continue;
                };
                let Some(last) = info.get("last_token_usage").filter(|v| v.is_object()) else {
                    continue;
                };
                let used = last
                    .get("total_tokens")
                    .and_then(|v| v.as_u64())
                    .filter(|&n| n > 0)
                    .or_else(|| {
                        let input = last.get("input_tokens").and_then(|v| v.as_u64())?;
                        let output = last
                            .get("output_tokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0);
                        Some(input.saturating_add(output))
                    });
                if let Some(used) = used {
                    return Some((used, window));
                }
            }
            _ => {}
        }
    }
    None
}

fn strip_toml_inline_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if let Some(q) = quote {
            if q == '"' && !escaped && ch == '\\' {
                escaped = true;
                continue;
            }
            if !escaped && ch == q {
                quote = None;
            }
            escaped = false;
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '#' => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn parse_toml_string(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })?;
    let val = inner.trim();
    (!val.is_empty()).then(|| val.to_string())
}

fn read_codex_config_defaults(path: &Path) -> Option<(Option<String>, Option<String>)> {
    let file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len > MAX_CONFIG_BYTES {
        return None;
    }
    let mut buf = Vec::new();
    file.take(MAX_CONFIG_BYTES).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);

    let mut model = None;
    let mut effort = None;
    for raw_line in text.lines() {
        let line = strip_toml_inline_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            break;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "model" if model.is_none() => model = parse_toml_string(val),
            "model_reasoning_effort" if effort.is_none() => effort = parse_toml_string(val),
            _ => {}
        }
        if model.is_some() && effort.is_some() {
            break;
        }
    }
    (model.is_some() || effort.is_some()).then_some((model, effort))
}

/// The effort level Claude's settings give a model: the one set for that
/// model if there is one, the general one otherwise.
fn configured_effort(settings: &serde_json::Value, model: Option<&str>) -> Option<String> {
    let level = |v: Option<&serde_json::Value>| {
        v.and_then(|v| v.get("effortLevel"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let per_model = settings.get("modelSettings");
    model
        .and_then(|m| {
            let per_model = per_model?;
            level(
                per_model
                    .get(m)
                    .or_else(|| per_model.get(m.trim_end_matches("[1m]"))),
            )
        })
        .or_else(|| level(Some(settings)))
}

fn claude_config_dir() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".claude")))
}

fn claude_settings() -> serde_json::Value {
    claude_config_dir()
        .and_then(|d| std::fs::read(d.join("settings.json")).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(serde_json::json!({}))
}

/// The model catalogs Claude Code keeps in its cache, one per account it
/// has signed in with, as parsed JSON. None, if it has not fetched any.
fn claude_model_catalogs() -> Vec<serde_json::Value> {
    let Some(dir) = claude_config_dir().map(|d| d.join("cache").join("model-catalog")) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter(|e| e.metadata().is_ok_and(|m| m.len() <= MAX_CONFIG_BYTES))
        .filter_map(|e| std::fs::read(e.path()).ok())
        .filter_map(|b| serde_json::from_slice(&b).ok())
        .collect()
}

/// Whether Claude's model catalogs list `model` as taking no effort level —
/// Haiku, say. Only a model they list counts, and only when every catalog
/// that lists it agrees: a model they do not know may well take one.
fn catalog_says_no_effort(catalogs: &[serde_json::Value], model: &str) -> bool {
    let model = model.trim_end_matches("[1m]");
    let mut listed = catalogs
        .iter()
        .filter_map(|c| c.pointer("/catalog/config/models")?.as_array())
        .flatten()
        .filter(|m| m.get("id").and_then(|id| id.as_str()) == Some(model))
        .peekable();
    listed.peek().is_some()
        && listed.all(|m| {
            m.pointer("/thinking/effort_options")
                .and_then(|o| o.as_array())
                .is_none_or(|o| o.is_empty())
        })
}

struct ClaudeTurnInfo {
    model: String,
    used_tokens: Option<u64>,
}

/// The model and context usage that wrote `reply` to the prompt `prompt_id`,
/// once the transcript has it as its latest words. Claude Code runs `Stop`
/// before that write is always on disk, so this waits a little for it — reading
/// the tail again only once the transcript has grown.
fn turn_reply_info(path: &Path, reply: &str, prompt_id: Option<&str>) -> Option<ClaudeTurnInfo> {
    let deadline = std::time::Instant::now() + TRANSCRIPT_CATCH_UP;
    let mut read = None;
    loop {
        if let Some(info) =
            transcript_tail(path, &mut read).and_then(|t| reply_info_in(&t, reply, prompt_id))
        {
            return Some(info);
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(TRANSCRIPT_POLL);
    }
}

#[cfg(test)]
fn reply_model_in(jsonl: &str, reply: &str, prompt_id: Option<&str>) -> Option<String> {
    reply_info_in(jsonl, reply, prompt_id).map(|info| info.model)
}

fn claude_message_context_tokens(message: &serde_json::Value) -> Option<u64> {
    let usage = message.get("usage")?.as_object()?;
    let input = usage.get("input_tokens").and_then(|v| v.as_u64());
    let cache_create = usage
        .get("cache_creation_input_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cache_read = usage
        .get("cache_read_input_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if input.is_none() && cache_create == 0 && cache_read == 0 {
        return None;
    }
    Some(
        input
            .unwrap_or(0)
            .saturating_add(cache_create)
            .saturating_add(cache_read),
    )
}

fn claude_latest_transcript_usage(jsonl: &str) -> Option<(Option<String>, u64)> {
    for line in jsonl.lines().rev() {
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let kind = entry.get("type").and_then(|t| t.as_str());
        if kind == Some("system")
            && entry.get("subtype").and_then(|s| s.as_str()) == Some("compact_boundary")
        {
            return None;
        }
        if kind != Some("assistant")
            || entry.get("isSidechain").and_then(|v| v.as_bool()) == Some(true)
        {
            continue;
        }
        let Some(message) = entry.get("message") else {
            continue;
        };
        let model = message
            .get("model")
            .and_then(|m| m.as_str())
            .filter(|m| !m.is_empty() && *m != "<synthetic>");
        if message.get("model").and_then(|m| m.as_str()) == Some("<synthetic>") {
            continue;
        }
        if let Some(used) = claude_message_context_tokens(message) {
            return Some((model.map(str::to_string), used));
        }
    }
    None
}

fn claude_context_window(
    catalogs: &[serde_json::Value],
    candidates: &[&str],
    used_tokens: u64,
) -> Option<u64> {
    let primary = candidates.first().copied()?.trim();
    if primary.is_empty() {
        return None;
    }
    let base_model = primary.trim_end_matches("[1m]");
    // Settings/environment may describe another model than the reply did.
    // Only a matching model's variant can refine its context window.
    let primary_lower = primary.to_ascii_lowercase();
    let primary_base = primary_lower.trim_end_matches("[1m]");
    if candidates.iter().any(|candidate| {
        candidate.trim().to_ascii_lowercase().strip_suffix("[1m]") == Some(primary_base)
    }) {
        return Some(1_000_000);
    }
    for entry in catalogs
        .iter()
        .filter_map(|c| c.pointer("/catalog/config/models")?.as_array())
        .flatten()
        .filter(|m| m.get("id").and_then(|id| id.as_str()) == Some(base_model))
    {
        let from_entry = entry
            .get("context_window")
            .or_else(|| entry.get("contextWindow"))
            .or_else(|| entry.get("max_input_tokens"))
            .or_else(|| entry.get("maxInputTokens"))
            .or_else(|| entry.pointer("/limits/context_window"))
            .or_else(|| entry.pointer("/limits/contextWindow"))
            .or_else(|| entry.pointer("/limits/max_input_tokens"))
            .or_else(|| entry.pointer("/limits/maxInputTokens"))
            .and_then(|v| v.as_u64())
            .filter(|&w| w > 0);
        if let Some(w) = from_entry {
            return Some(w);
        }
    }
    let lower = base_model.to_ascii_lowercase();
    let is_claude_family = lower.contains("claude-")
        || lower.contains("opus")
        || lower.contains("sonnet")
        || lower.contains("haiku")
        || lower.contains("fable");
    if !is_claude_family {
        return None;
    }
    if !lower.contains("haiku") && used_tokens > 200_000 {
        return Some(1_000_000);
    }
    Some(200_000)
}

/// The transcript's last [`TRANSCRIPT_TAIL`] bytes, unless it is still the
/// length `read` last saw — then nothing new is in it.
fn transcript_tail(path: &Path, read: &mut Option<u64>) -> Option<String> {
    use std::io::{Seek as _, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if read.replace(len) == Some(len) {
        return None;
    }
    file.seek(SeekFrom::Start(len.saturating_sub(TRANSCRIPT_TAIL)))
        .ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    Some(String::from_utf8_lossy(&tail).into_owned())
}

/// The model and context usage of the transcript's latest main-thread words,
/// when those words are `reply` and come after the prompt `prompt_id` names —
/// the same words can close an earlier turn too. Subagents' entries are skipped
/// — they may run on a model of their own — and so are the notices Claude Code
/// writes as replies.
fn reply_info_in(jsonl: &str, reply: &str, prompt_id: Option<&str>) -> Option<ClaudeTurnInfo> {
    let mut words = None;
    let mut latest_usage = None;
    let mut prompted = prompt_id.is_none();
    for line in jsonl.lines() {
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let kind = entry.get("type").and_then(|t| t.as_str());
        if kind == Some("system")
            && entry.get("subtype").and_then(|s| s.as_str()) == Some("compact_boundary")
        {
            latest_usage = None;
            continue;
        }
        if kind == Some("user") {
            if prompt_id.is_some() && entry.get("promptId").and_then(|p| p.as_str()) == prompt_id {
                prompted = true;
                words = None;
                latest_usage = None;
            }
            continue;
        }
        if kind != Some("assistant")
            || entry.get("isSidechain").and_then(|v| v.as_bool()) == Some(true)
        {
            continue;
        }
        let Some(message) = entry.get("message") else {
            continue;
        };
        if message.get("model").and_then(|m| m.as_str()) == Some("<synthetic>") {
            continue;
        }
        let entry_usage = claude_message_context_tokens(message);
        if entry_usage.is_some() {
            latest_usage = entry_usage;
        }
        let model = message.get("model").and_then(|m| m.as_str());
        let text: String = message
            .get("content")
            .and_then(|c| c.as_array())
            .into_iter()
            .flatten()
            .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
            .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
            .collect();
        if let Some(model) = model
            && !text.trim().is_empty()
        {
            words = Some((model.to_string(), text, entry_usage));
        }
    }
    let (model, text, entry_usage) = words.filter(|_| prompted)?;
    (text.trim() == reply.trim()).then_some(ClaudeTurnInfo {
        model,
        used_tokens: entry_usage.or(latest_usage),
    })
}

/// How much of an agent's message rides back to the terminal. It only ever
/// fills a status line, and every byte of the sequence is a byte another
/// writer on the same tty can cut in on.
const MESSAGE_MAX: usize = 200;

fn clip_chars(text: &str, max: usize) -> &str {
    text.char_indices()
        .nth(max)
        .map_or(text, |(i, _)| &text[..i])
}

#[cfg(unix)]
fn write_to_controlling_tty(bytes: &[u8]) -> bool {
    if write_dev(std::path::Path::new("/dev/tty"), bytes) {
        return true;
    }
    if let Some(dev) = ancestor_tty_device() {
        return write_dev(&dev, bytes);
    }
    false
}

/// Write `bytes` to the terminal device at `path`.
///
/// The device is opened without waiting. A blocking open of a terminal whose
/// other end has gone — the pane closed while the agent was still running its
/// session-end hook — waits for a carrier that never comes, and on macOS it
/// waits holding the lock every lookup under `/dev` needs: the hook hangs, the
/// agent it belongs to cannot finish exiting, and every new terminal, `ps`
/// and `tty` on the machine hangs behind them. Once open, the device goes back
/// to blocking writes, so a full output queue delays the sequence rather than
/// cutting it short; a terminal with no other end fails the write instead.
#[cfg(unix)]
fn write_dev(path: &std::path::Path, bytes: &[u8]) -> bool {
    use std::io::Write as _;
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let Ok(mut tty) = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
    else {
        return false;
    };
    let fd = tty.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) } < 0 {
        return false;
    }
    tty.write_all(bytes).and_then(|_| tty.flush()).is_ok()
}

#[cfg(unix)]
fn ancestor_tty_device() -> Option<std::path::PathBuf> {
    use std::process::Command;
    let mut pid = unsafe { libc::getppid() };
    for _ in 0..8 {
        if pid <= 1 {
            break;
        }
        let out = Command::new("ps")
            .args(["-o", "tty=", "-o", "ppid=", "-p", &pid.to_string()])
            .output()
            .ok()?;
        let line = String::from_utf8_lossy(&out.stdout);
        let mut fields = line.split_whitespace();
        let tty = fields.next().unwrap_or("");
        let ppid: i32 = fields.next().and_then(|s| s.parse().ok()).unwrap_or(1);
        if !tty.is_empty() && tty != "??" && tty != "?" {
            return Some(std::path::PathBuf::from(format!("/dev/{tty}")));
        }
        pid = ppid;
    }
    None
}

#[cfg(not(unix))]
fn write_to_controlling_tty(bytes: &[u8]) -> bool {
    let procs = crate::daemon::winproc::snapshot();
    let ancestors = ancestor_pids(&procs);

    let name_of = |pid: u32| {
        procs
            .iter()
            .find(|p| p.pid == pid)
            .map(|p| p.name.to_ascii_lowercase())
    };
    let shell = ancestors.iter().copied().find(|&pid| {
        procs
            .iter()
            .find(|p| p.pid == pid)
            .and_then(|p| name_of(p.parent))
            .is_some_and(|n| is_tty7_host_exe(&n))
    });

    if let Some(pid) = shell {
        if attach_and_write(pid, bytes) {
            return true;
        }
    }

    let mut any = false;
    for pid in ancestors {
        any |= attach_and_write(pid, bytes);
    }
    any
}

fn is_tty7_host_exe(name: &str) -> bool {
    let name = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    matches!(name, "tty7" | "tty7-app" | "tty7-server")
        || crate::daemon::install::asset::dialect_from_path(name).is_some()
}

#[cfg(not(unix))]
fn attach_and_write(pid: u32, bytes: &[u8]) -> bool {
    use windows_sys::Win32::System::Console::{AttachConsole, FreeConsole};
    unsafe {
        FreeConsole();
        if AttachConsole(pid) == 0 {
            return false;
        }
    }
    let ok = write_conout(bytes);
    unsafe {
        FreeConsole();
    }
    ok
}

#[cfg(not(unix))]
fn write_conout(bytes: &[u8]) -> bool {
    use std::io::Write as _;
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("CONOUT$")
    {
        Ok(mut out) => out.write_all(bytes).and_then(|_| out.flush()).is_ok(),
        Err(_) => false,
    }
}

#[cfg(not(unix))]
fn ancestor_pids(procs: &[crate::daemon::winproc::Proc]) -> Vec<u32> {
    let parent_of = |pid: u32| procs.iter().find(|p| p.pid == pid).map(|p| p.parent);
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut cur = std::process::id();
    seen.insert(cur);
    for _ in 0..16 {
        match parent_of(cur) {
            Some(parent) if parent != 0 && seen.insert(parent) => {
                out.push(parent);
                cur = parent;
            }
            _ => break,
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum HookAgent {
    Claude,
    Codex,
    TraeCode,
    Copilot,
    OpenCode,
    Pi,
    Grok,
    OhMyPi,
    Gemini,
    Droid,
    Qwen,
    Goose,
    Kimi,
    QoderCLI,
    Crush,
    CommandCode,
    MiniMaxCode,
    CodeBuddy,
    Cursor,
    PrimeAgent,
    Antigravity,
    QoderCLICn,
    Empryo,
    Jcode,
    Muse,
}

impl HookAgent {
    pub const ALL: [HookAgent; 25] = [
        HookAgent::Claude,
        HookAgent::Codex,
        HookAgent::TraeCode,
        HookAgent::Copilot,
        HookAgent::OpenCode,
        HookAgent::Pi,
        HookAgent::Grok,
        HookAgent::OhMyPi,
        HookAgent::Gemini,
        HookAgent::Droid,
        HookAgent::Qwen,
        HookAgent::Goose,
        HookAgent::Kimi,
        HookAgent::QoderCLI,
        HookAgent::QoderCLICn,
        HookAgent::Crush,
        HookAgent::CommandCode,
        HookAgent::MiniMaxCode,
        HookAgent::CodeBuddy,
        HookAgent::Cursor,
        HookAgent::PrimeAgent,
        HookAgent::Antigravity,
        HookAgent::Empryo,
        HookAgent::Jcode,
        HookAgent::Muse,
    ];

    /// The hooks behind a detected agent process, if it has any.
    ///
    /// Process detection knows far more agents than hooks do — the ones with no
    /// arm here report status some other way, or not at all. The match is
    /// exhaustive on purpose: a newly detected agent has to say which it is.
    pub fn of_detected(agent: CLIAgent) -> Option<HookAgent> {
        match agent {
            CLIAgent::Claude => Some(HookAgent::Claude),
            CLIAgent::Codex => Some(HookAgent::Codex),
            CLIAgent::TraeCode => Some(HookAgent::TraeCode),
            CLIAgent::Copilot => Some(HookAgent::Copilot),
            CLIAgent::OpenCode => Some(HookAgent::OpenCode),
            CLIAgent::Pi => Some(HookAgent::Pi),
            CLIAgent::Grok => Some(HookAgent::Grok),
            CLIAgent::OhMyPi => Some(HookAgent::OhMyPi),
            CLIAgent::PrimeAgent => Some(HookAgent::PrimeAgent),
            CLIAgent::Antigravity => Some(HookAgent::Antigravity),
            CLIAgent::Empryo => Some(HookAgent::Empryo),
            CLIAgent::Jcode => Some(HookAgent::Jcode),
            CLIAgent::Muse => Some(HookAgent::Muse),
            CLIAgent::Gemini => Some(HookAgent::Gemini),
            CLIAgent::Droid => Some(HookAgent::Droid),
            CLIAgent::Qwen => Some(HookAgent::Qwen),
            CLIAgent::Goose => Some(HookAgent::Goose),
            CLIAgent::Kimi => Some(HookAgent::Kimi),
            CLIAgent::QoderCLI => Some(HookAgent::QoderCLI),
            CLIAgent::QoderCLICn => Some(HookAgent::QoderCLICn),
            CLIAgent::Crush => Some(HookAgent::Crush),
            CLIAgent::CommandCode => Some(HookAgent::CommandCode),
            CLIAgent::MiniMaxCode => Some(HookAgent::MiniMaxCode),
            CLIAgent::CodeBuddy => Some(HookAgent::CodeBuddy),
            CLIAgent::Cursor => Some(HookAgent::Cursor),
            CLIAgent::Aider
            | CLIAgent::Amp
            | CLIAgent::Auggie
            | CLIAgent::Hermes
            | CLIAgent::Vibe => None,
        }
    }

    /// The events this agent's hooks merge into a shared JSON config, if that
    /// is how it takes them. `None` means the agent owns a generated file
    /// or a native Plugin package instead.
    fn hook_map_events(self) -> Option<&'static [(&'static str, &'static str)]> {
        match self {
            HookAgent::Claude => Some(CLAUDE_HOOK_EVENTS),
            HookAgent::Codex => Some(CODEX_HOOK_EVENTS),
            HookAgent::TraeCode => Some(TRAE_CODE_HOOK_EVENTS),
            HookAgent::Gemini => Some(GEMINI_HOOK_EVENTS),
            HookAgent::Droid => Some(DROID_HOOK_EVENTS),
            HookAgent::Qwen => Some(QWEN_HOOK_EVENTS),
            HookAgent::QoderCLI | HookAgent::QoderCLICn => Some(QODER_HOOK_EVENTS),
            HookAgent::Empryo => Some(EMPRYO_HOOK_EVENTS),
            HookAgent::Jcode => Some(JCODE_HOOK_EVENTS),
            HookAgent::Crush => Some(CRUSH_HOOK_EVENTS),
            HookAgent::CommandCode => Some(COMMANDCODE_HOOK_EVENTS),
            HookAgent::CodeBuddy => Some(CODEBUDDY_HOOK_EVENTS),
            HookAgent::Cursor => Some(CURSOR_HOOK_EVENTS),
            HookAgent::Copilot
            | HookAgent::OpenCode
            | HookAgent::Pi
            | HookAgent::Grok
            | HookAgent::OhMyPi
            | HookAgent::PrimeAgent
            | HookAgent::Antigravity
            | HookAgent::Goose
            | HookAgent::Kimi
            | HookAgent::MiniMaxCode
            | HookAgent::Muse => None,
        }
    }

    /// The events this agent's hooks merge into a shared TOML config, if that
    /// is how it takes them — the third strategy, for the agents whose hooks
    /// live as `[[hooks]]` entries in a config file the user also hand-edits.
    fn toml_hook_events(self) -> Option<&'static [(&'static str, &'static str)]> {
        match self {
            HookAgent::Kimi => Some(KIMI_HOOK_EVENTS),
            _ => None,
        }
    }

    /// Whether this agent's hook-map entries carry `command` and `matcher` at
    /// the top level rather than nesting a `hooks` array of `{type, command}`
    /// objects inside the matcher. Claude's shape is the latter; Crush flattened
    /// it, and still calls itself Claude-Code-compatible on the wire. Cursor's
    /// `hooks.json` was flat from the start.
    fn flat_hook_map(self) -> bool {
        matches!(self, HookAgent::Crush | HookAgent::Cursor)
    }

    /// The `name` tty7's hook-map entries carry, for an agent that shows one.
    /// Gemini CLI prints `Executing Hook: <name>` above its input while a hook
    /// runs, and falls back to the whole command — the quoted path of the
    /// tty7 binary and its arguments — for a hook without a name.
    fn hook_entry_name(self) -> Option<&'static str> {
        match self {
            HookAgent::Gemini => Some("tty7"),
            _ => None,
        }
    }

    /// The schema version a hook map has to declare at its root, if the agent
    /// demands one. Cursor ignores a `hooks.json` without `"version": 1`, so a
    /// file tty7 creates — or finds without one — gets it; one the user already
    /// versioned is left alone.
    fn hook_map_version(self) -> Option<u64> {
        match self {
            HookAgent::Cursor => Some(1),
            _ => None,
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            HookAgent::Claude => "claude",
            HookAgent::Codex => "codex",
            HookAgent::TraeCode => "traecli",
            HookAgent::Copilot => "copilot",
            HookAgent::OpenCode => "opencode",
            HookAgent::Pi => "pi",
            HookAgent::Grok => "grok",
            HookAgent::OhMyPi => "omp",
            HookAgent::PrimeAgent => "prime-agent",
            HookAgent::Antigravity => "antigravity",
            HookAgent::Empryo => "empryo",
            HookAgent::Jcode => "jcode",
            HookAgent::Muse => "muse",
            HookAgent::Gemini => "gemini",
            HookAgent::Droid => "droid",
            HookAgent::Qwen => "qwen",
            HookAgent::Goose => "goose",
            HookAgent::Kimi => "kimi",
            HookAgent::QoderCLI => "qodercli",
            HookAgent::Crush => "crush",
            HookAgent::CommandCode => "command-code",
            HookAgent::MiniMaxCode => "minimax-code",
            HookAgent::CodeBuddy => "codebuddy",
            HookAgent::Cursor => "cursor",
            HookAgent::QoderCLICn => "qoderclicn",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            HookAgent::Claude => "Claude Code",
            HookAgent::Codex => "Codex",
            HookAgent::TraeCode => "TraeCode",
            HookAgent::Copilot => "Copilot CLI",
            HookAgent::OpenCode => "OpenCode",
            HookAgent::Pi => "Pi",
            HookAgent::Grok => "Grok Build",
            HookAgent::OhMyPi => "Oh My Pi",
            HookAgent::PrimeAgent => "Prime Agent",
            HookAgent::Antigravity => "Antigravity",
            HookAgent::Empryo => "Empryo",
            HookAgent::Jcode => "jcode",
            HookAgent::Muse => "Muse Code",
            HookAgent::Gemini => "Gemini",
            HookAgent::Droid => "Droid",
            HookAgent::Qwen => "Qwen Code",
            HookAgent::Goose => "Goose",
            HookAgent::Kimi => "Kimi Code",
            HookAgent::QoderCLI => "Qoder CLI",
            HookAgent::Crush => "Crush",
            HookAgent::CommandCode => "Command Code",
            HookAgent::MiniMaxCode => "MiniMax Code",
            HookAgent::CodeBuddy => "CodeBuddy",
            HookAgent::Cursor => "Cursor CLI",
            HookAgent::QoderCLICn => "Qoder CN CLI",
        }
    }

    pub fn target_display(self, target: &HookTarget) -> String {
        let path = if self == HookAgent::MiniMaxCode {
            target.minimax_plugin_root()
        } else {
            self.target_path(target)
        };
        target.abbreviate_home(&path)
    }

    fn target_path(self, target: &HookTarget) -> PathBuf {
        match self {
            HookAgent::Claude => target.claude_settings_path(),
            HookAgent::Codex => target.codex_hooks_path(),
            HookAgent::TraeCode => target.traecli_hooks_path(),
            HookAgent::Copilot => target.under_home(&[".copilot", "hooks", OWNED_FILE_STEM_JSON]),
            HookAgent::OpenCode => target.under(
                &target.xdg_config_dir(),
                &["opencode", "plugins", OWNED_FILE_STEM_JS],
            ),
            HookAgent::Pi => target.under_home(&[".pi", "agent", "extensions", "tty7", "index.ts"]),
            HookAgent::PrimeAgent => {
                target.under_home(&[".prime", "agent", "extensions", "tty7", "index.ts"])
            }
            HookAgent::Antigravity => target.under_home(&[".gemini", "config", "hooks.json"]),
            HookAgent::Empryo => target.under_home(&[".empryo", "hooks.json"]),
            HookAgent::Jcode => target.jcode_config_path(),
            HookAgent::Muse => target.under_home(&[
                ".local",
                "share",
                "tty7",
                "agent-hooks",
                "muse",
                ".muse-plugin",
                "plugin.json",
            ]),
            HookAgent::Grok => target.under_home(&[".grok", "hooks", OWNED_FILE_STEM_JSON]),
            HookAgent::OhMyPi => {
                target.under_home(&[".omp", "agent", "extensions", "tty7", "index.ts"])
            }
            HookAgent::Gemini => target.gemini_settings_path(),
            HookAgent::Droid => target.under_home(&[".factory", "settings.json"]),
            HookAgent::Qwen => target.under_home(&[".qwen", "settings.json"]),
            // The Open Plugins layout, which Goose implements rather than
            // inventing its own: any `.agents/plugins/<name>/hooks/hooks.json`
            // is picked up at startup.
            HookAgent::Goose => {
                target.under_home(&[".agents", "plugins", "tty7", "hooks", "hooks.json"])
            }
            HookAgent::Kimi => target.kimi_config_path(),
            HookAgent::QoderCLI => target.qoder_settings_path(),
            HookAgent::QoderCLICn => target.qoder_cn_settings_path(),
            HookAgent::Crush => target.crush_settings_path(),
            // Claude's hook shape in a fixed home path; the docs name no
            // config-dir override for it.
            HookAgent::CommandCode => target.under_home(&[".commandcode", "settings.json"]),
            HookAgent::MiniMaxCode => target.minimax_plugin_manifest_path(),
            HookAgent::CodeBuddy => target.codebuddy_settings_path(),
            // The user-level file; Cursor merges it under any project one.
            HookAgent::Cursor => target.under_home(&[".cursor", "hooks.json"]),
        }
    }

    fn marker(self) -> String {
        format!("agent-hook {}", self.slug())
    }
}

const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;

const MINIMAX_PLUGIN_NAME: &str = "tty7-agent-hooks";
const MINIMAX_PLUGIN_VERSION: &str = "1.0.0";
const MINIMAX_PLUGIN_AUTHOR: &str = "tty7";
const MINIMAX_PLUGIN_DESCRIPTION: &str =
    "tty7 lifecycle status hooks for MiniMax Code. Generated by tty7.";
const MINIMAX_PLUGIN_ICON: &[u8] = include_bytes!("../../../../assets/logo@256.png");
const MINIMAX_PLUGIN_MANIFEST_TEMP: &str = ".plugin.json.tty7.tmp";
const MINIMAX_PLUGIN_HOOKS_MARKER: &str = "tty7-agent-hooks-v1";
const MINIMAX_PLUGIN_HOOKS_TEMP: &str = ".tty7-hooks.json.tmp";
const MINIMAX_PLUGIN_ICON_TEMP: &str = ".tty7-icon.png.tmp";

pub struct HookTarget<'a> {
    host: &'a dyn Host,
    home: PathBuf,
    exe: PathBuf,
}

impl<'a> HookTarget<'a> {
    pub fn local(host: &'a dyn Host) -> Option<HookTarget<'a>> {
        Self::local_for_exe(host, std::env::current_exe().ok()?)
    }

    /// Build a local target for a known tty7 hook runner.
    ///
    /// Most callers use [`Self::local`]. The standalone CLI is the exception:
    /// it diagnoses hooks but never executes them, so it supplies the
    /// `tty7-app` it would launch instead of comparing configs to `tty7`.
    pub fn local_for_exe(host: &'a dyn Host, exe: PathBuf) -> Option<HookTarget<'a>> {
        Some(HookTarget {
            host,
            home: home_dir()?,
            exe,
        })
    }

    pub fn remote(host: &'a dyn Host, home: PathBuf) -> HookTarget<'a> {
        use crate::daemon::install::asset;
        let dialect = crate::daemon::install::RemoteProtocol::of_this_build();
        let home_str = home.to_string_lossy();
        // A Windows server reports its home natively (`C:\Users\me`), and the
        // hook command runs there, so the binary is named the way that
        // machine's installer put it — and spelled natively again.
        let binary = match asset::sftp_path_from_windows(&home_str) {
            Some(sftp_home) => {
                let installed = asset::remote_paths_on(
                    asset::RemotePlatform::Windows,
                    &sftp_home,
                    dialect.control,
                    dialect.protocol,
                )
                .binary;
                asset::windows_native_path(&installed).unwrap_or(installed)
            }
            None => asset::remote_paths(&home_str, dialect.control, dialect.protocol).binary,
        };
        HookTarget {
            host,
            home,
            exe: PathBuf::from(binary),
        }
    }

    fn is_local(&self) -> bool {
        self.host.id().is_local()
    }

    fn under(&self, base: &Path, parts: &[&str]) -> PathBuf {
        let mut p = base.to_path_buf();
        for part in parts {
            p = self.host.join(&p, part);
        }
        p
    }

    fn under_home(&self, parts: &[&str]) -> PathBuf {
        self.under(&self.home, parts)
    }

    fn minimax_data_dir(&self) -> PathBuf {
        let primary = std::env::var_os("MINIMAX_DATA_DIR");
        let legacy = std::env::var_os("MAVIS_DATA_DIR");
        minimax_data_dir_for(
            &self.home,
            self.is_local(),
            primary.as_deref(),
            legacy.as_deref(),
        )
    }

    fn minimax_plugin_root(&self) -> PathBuf {
        self.under(&self.minimax_data_dir(), &["plugins", MINIMAX_PLUGIN_NAME])
    }

    fn minimax_plugin_manifest_path(&self) -> PathBuf {
        self.under(
            &self.minimax_plugin_root(),
            &[".minimax-plugin", "plugin.json"],
        )
    }

    fn minimax_plugin_hooks_path(&self) -> PathBuf {
        self.under(&self.minimax_plugin_root(), &["hooks", "tty7.json"])
    }

    fn minimax_plugin_icon_path(&self) -> PathBuf {
        self.under(&self.minimax_plugin_root(), &["icon.png"])
    }

    fn minimax_plugin_manifest_temp_path(&self) -> PathBuf {
        self.under(
            &self.minimax_plugin_root(),
            &[".minimax-plugin", MINIMAX_PLUGIN_MANIFEST_TEMP],
        )
    }

    fn minimax_plugin_hooks_temp_path(&self) -> PathBuf {
        self.under(&self.minimax_plugin_root(), &[MINIMAX_PLUGIN_HOOKS_TEMP])
    }

    fn minimax_plugin_icon_temp_path(&self) -> PathBuf {
        self.under(&self.minimax_plugin_root(), &[MINIMAX_PLUGIN_ICON_TEMP])
    }

    fn minimax_plugin_guard_paths(&self) -> [PathBuf; 11] {
        let data_dir = self.minimax_data_dir();
        let plugins = self.under(&data_dir, &["plugins"]);
        let root = self.minimax_plugin_root();
        [
            data_dir,
            plugins,
            root.clone(),
            self.under(&root, &[".minimax-plugin"]),
            self.under(&root, &["hooks"]),
            self.minimax_plugin_manifest_path(),
            self.minimax_plugin_manifest_temp_path(),
            self.minimax_plugin_hooks_path(),
            self.minimax_plugin_icon_path(),
            self.minimax_plugin_hooks_temp_path(),
            self.minimax_plugin_icon_temp_path(),
        ]
    }

    fn claude_settings_path(&self) -> PathBuf {
        if self.is_local()
            && let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty())
        {
            return PathBuf::from(dir).join("settings.json");
        }
        self.under_home(&[".claude", "settings.json"])
    }

    /// Codex keeps its whole home, `hooks.json` included, in `CODEX_HOME`
    /// when that is set. Local-only, like the other overrides.
    fn codex_hooks_path(&self) -> PathBuf {
        if self.is_local()
            && let Some(dir) = std::env::var_os("CODEX_HOME").filter(|d| !d.is_empty())
        {
            return PathBuf::from(dir).join("hooks.json");
        }
        self.under_home(&[".codex", "hooks.json"])
    }

    /// Gemini CLI roots its user-level `.gemini` directory, settings included,
    /// at `GEMINI_CLI_HOME` in place of the user's home when that is set.
    /// Local-only, like the other overrides.
    fn gemini_settings_path(&self) -> PathBuf {
        if self.is_local()
            && let Some(dir) = std::env::var_os("GEMINI_CLI_HOME").filter(|d| !d.is_empty())
        {
            return PathBuf::from(dir).join(".gemini").join("settings.json");
        }
        self.under_home(&[".gemini", "settings.json"])
    }

    fn xdg_config_dir(&self) -> PathBuf {
        if self.is_local()
            && let Some(dir) = std::env::var_os("XDG_CONFIG_HOME").filter(|d| !d.is_empty())
        {
            return PathBuf::from(dir);
        }
        self.under_home(&[".config"])
    }

    fn jcode_config_path(&self) -> PathBuf {
        if self.is_local()
            && let Some(dir) = std::env::var_os("JCODE_HOME").filter(|d| !d.is_empty())
        {
            return PathBuf::from(dir).join("config.toml");
        }
        self.under_home(&[".jcode", "config.toml"])
    }

    fn kimi_config_path(&self) -> PathBuf {
        if self.is_local()
            && let Some(dir) = std::env::var_os("KIMI_CODE_HOME").filter(|d| !d.is_empty())
        {
            return PathBuf::from(dir).join("config.toml");
        }
        self.under_home(&[".kimi-code", "config.toml"])
    }

    fn qoder_settings_path(&self) -> PathBuf {
        if self.is_local()
            && let Some(dir) = std::env::var_os("QODER_CONFIG_DIR").filter(|d| !d.is_empty())
        {
            return PathBuf::from(dir).join("settings.json");
        }
        self.under_home(&[".qoder", "settings.json"])
    }

    /// The China build keeps its settings in `~/.qoder-cn`. It resolves the
    /// directory the same way the global build does, under a `-cn` name:
    /// `QODERCN_CONFIG_DIR` wins, otherwise the home falls back through
    /// `QODERCN_CLI_HOME` and `GEMINI_CLI_HOME` before the user's own, with
    /// `.qoder-cn` as the directory name. Only the first is honoured here —
    /// local-only, like every other override, so a local env var must not
    /// redirect a remote machine's hooks.
    fn qoder_cn_settings_path(&self) -> PathBuf {
        if self.is_local()
            && let Some(dir) = std::env::var_os("QODERCN_CONFIG_DIR").filter(|d| !d.is_empty())
        {
            return PathBuf::from(dir).join("settings.json");
        }
        self.under_home(&[".qoder-cn", "settings.json"])
    }

    /// The global `crush.json`. Crush resolves it through `CRUSH_GLOBAL_CONFIG`
    /// when set, otherwise `$XDG_CONFIG_HOME/crush/crush.json` (and `~/.config`
    /// when that is unset) — which is exactly what [`Self::xdg_config_dir`]
    /// answers. The override is local-only: a local env var must not redirect a
    /// remote machine's hooks.
    fn crush_settings_path(&self) -> PathBuf {
        if self.is_local()
            && let Some(dir) = std::env::var_os("CRUSH_GLOBAL_CONFIG").filter(|d| !d.is_empty())
        {
            return PathBuf::from(dir).join("crush.json");
        }
        self.under(&self.xdg_config_dir(), &["crush", "crush.json"])
    }

    /// CodeBuddy moves its whole home, `settings.json` included, to
    /// `CODEBUDDY_CONFIG_DIR` when that is set and not blank. Local-only, like
    /// the other overrides.
    fn codebuddy_settings_path(&self) -> PathBuf {
        if self.is_local()
            && let Some(dir) = std::env::var_os("CODEBUDDY_CONFIG_DIR")
                .filter(|d| !d.to_string_lossy().trim().is_empty())
        {
            return PathBuf::from(dir).join("settings.json");
        }
        self.under_home(&[".codebuddy", "settings.json"])
    }

    fn traecli_hooks_path(&self) -> PathBuf {
        if self.is_local() {
            if let Some(dir) = std::env::var_os("TRAECLI_HOME").filter(|d| !d.is_empty()) {
                return PathBuf::from(dir).join("hooks.json");
            }
            if let Some(dir) = std::env::var_os("TRAE_HOME").filter(|d| !d.is_empty()) {
                return PathBuf::from(dir).join("cli").join("hooks.json");
            }
        }
        self.under_home(&[".trae", "cli", "hooks.json"])
    }

    fn hook_command(&self, agent: HookAgent, event: &str) -> String {
        if let Some(exe) = self.hook_command_exe() {
            return format!("{exe} agent-hook {} {event}", agent.slug());
        }
        format!(
            "\"{}\" agent-hook {} {event}",
            self.exe.display(),
            agent.slug()
        )
    }

    /// A shell-safe executable path for generated hook commands.
    ///
    /// On Windows, Codex runs hook commands through the session's shell, which
    /// is frequently PowerShell. `pwsh -Command` drops the quotes around a
    /// path containing spaces, so the usual `"C:\Program Files\..."` form is
    /// parsed as `C:\Program` and fails — and even a quoted path without
    /// spaces is a syntax error in PowerShell (invoking a quoted path requires
    /// the `&` call operator). When the executable resolves by its bare file
    /// name from PATH, we can emit the name without any quoting, which every
    /// shell (`cmd.exe`, PowerShell, bash) executes correctly.
    ///
    /// Returns `None` when the executable is not resolvable by name from PATH,
    /// or when the first PATH match is a different binary; callers then fall
    /// back to the quoted full path.
    fn hook_command_exe(&self) -> Option<String> {
        #[cfg(windows)]
        if self.is_local() {
            if let Some(name) = path_resolvable_name(&self.exe) {
                return Some(name);
            }
        }
        None
    }

    fn read(&self, p: &Path) -> io::Result<String> {
        let bytes = self.host.read_file(p, MAX_CONFIG_BYTES)?;
        String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    fn write(&self, p: &Path, bytes: &[u8]) -> anyhow::Result<()> {
        if let Some(parent) = p.parent() {
            self.host.create_dir(parent, true)?;
        }
        if self.is_local() {
            crate::core::config::write_atomic(p, bytes)?;
        } else {
            self.host.write_file(p, bytes)?;
        }
        Ok(())
    }

    fn abbreviate_home(&self, path: &Path) -> String {
        match path.strip_prefix(&self.home) {
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => path.display().to_string(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HooksState {
    NotInstalled,
    Installed,
    Outdated,
}

pub fn hooks_state(target: &HookTarget, agent: HookAgent) -> HooksState {
    if agent == HookAgent::MiniMaxCode {
        return minimax_plugin_state(target);
    }
    let path = agent.target_path(target);
    if agent == HookAgent::Muse {
        return muse_hooks_state(target);
    }
    if agent == HookAgent::Antigravity {
        return named_hook_set_state(target, &path, &antigravity_hook_set(target));
    }
    if agent == HookAgent::Jcode {
        return jcode_hooks_state(target, &path);
    }
    if let Some(events) = agent.toml_hook_events() {
        return toml_hooks_state(target, &path, agent, events);
    }
    if let Some(events) = agent.hook_map_events() {
        return hook_map_state(target, &path, agent, events);
    }
    let Some(expected) = owned_file_content(target, agent) else {
        return HooksState::NotInstalled;
    };
    owned_file_state(target, &path, &expected, &agent.marker())
}

/// What an install or uninstall actually did.
///
/// These land in a note the user reads in Settings, and this crate cannot
/// reach `src/ui/i18n`, which owns every user-visible string. Returning a
/// sentence from here meant a Chinese or Japanese UI reported "Installed" in
/// English; returning the outcome lets the caller word it in the user's
/// language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookOutcome {
    Installed,
    /// Installed on a remote, where `codex features enable hooks` still has to
    /// be run once by hand.
    InstalledEnableCodexThere,
    /// Bundle prepared on a remote; its own Muse CLI must install and approve it.
    MuseInstallManually(String),
    /// Installed, but running `codex features enable hooks` here failed.
    InstalledCodexEnableFailed(String),
    Removed,
    /// The agent has no config file at all.
    NothingInstalled,
    /// The config is there, but holds no tty7 hooks.
    NoTty7Hooks,
}

pub fn install_hooks(target: &HookTarget, agent: HookAgent) -> anyhow::Result<HookOutcome> {
    if agent == HookAgent::MiniMaxCode {
        minimax_plugin_install(target)?;
        return Ok(HookOutcome::Installed);
    }
    let path = agent.target_path(target);
    if agent == HookAgent::Muse {
        return muse_hooks_install(target, &path);
    }
    if agent == HookAgent::Antigravity {
        named_hook_set_install(target, &path, antigravity_hook_set(target))?;
        return Ok(HookOutcome::Installed);
    }
    if agent == HookAgent::Jcode {
        jcode_hooks_install(target, &path)?;
        return Ok(HookOutcome::Installed);
    }
    if let Some(events) = agent.toml_hook_events() {
        toml_hooks_install(target, &path, agent, events)?;
        return Ok(HookOutcome::Installed);
    }
    if let Some(events) = agent.hook_map_events() {
        hook_map_install(target, &path, agent, events)?;
        if agent != HookAgent::Codex {
            return Ok(HookOutcome::Installed);
        }
        if !target.is_local() {
            return Ok(HookOutcome::InstalledEnableCodexThere);
        }
        return Ok(match enable_codex_hooks_feature() {
            Ok(()) => HookOutcome::Installed,
            Err(e) => HookOutcome::InstalledCodexEnableFailed(e.to_string()),
        });
    }
    let content = owned_file_content(target, agent)
        .ok_or_else(|| anyhow::anyhow!("{agent:?} has no owned file"))?;
    owned_file_install(target, &path, &content, &agent.marker())?;
    Ok(HookOutcome::Installed)
}

pub fn uninstall_hooks(target: &HookTarget, agent: HookAgent) -> anyhow::Result<HookOutcome> {
    if agent == HookAgent::MiniMaxCode {
        return minimax_plugin_uninstall(target);
    }
    let path = agent.target_path(target);
    if agent == HookAgent::Muse {
        return muse_hooks_uninstall(target, &path);
    }
    if agent == HookAgent::Antigravity {
        return named_hook_set_uninstall(target, &path);
    }
    if agent == HookAgent::Jcode {
        return jcode_hooks_uninstall(target, &path);
    }
    if agent.toml_hook_events().is_some() {
        return toml_hooks_uninstall(target, &path, agent);
    }
    match agent.hook_map_events() {
        Some(_) => hook_map_uninstall(target, &path, agent),
        None => owned_file_uninstall(target, &path, &agent.marker()),
    }
}

pub fn refresh_hooks(target: &HookTarget) -> usize {
    let mut refreshed = 0;
    for agent in HookAgent::ALL {
        if hooks_state(target, agent) != HooksState::Outdated {
            continue;
        }
        match install_hooks(target, agent) {
            Ok(summary) => {
                refreshed += 1;
                log::info!(
                    "refreshed stale {} hooks at {}: {summary:?}",
                    agent.display_name(),
                    agent.target_display(target)
                );
            }
            Err(e) => log::warn!(
                "could not refresh stale {} hooks: {e}",
                agent.display_name()
            ),
        }
    }
    refreshed
}

pub fn refresh_remote_hooks(host: &dyn Host, home: PathBuf) -> usize {
    if home_dir().is_some_and(|ours| ours == home) {
        return 0;
    }
    refresh_hooks(&HookTarget::remote(host, home))
}

pub fn refresh_hooks_at_launch() -> usize {
    if cfg!(debug_assertions) {
        return 0;
    }
    let host = crate::host::local::LocalHost::new();
    let Some(target) = HookTarget::local(&*host) else {
        return 0;
    };
    refresh_hooks(&target)
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
    #[cfg(not(unix))]
    {
        std::env::var_os("USERPROFILE").map(PathBuf::from)
    }
}

fn minimax_data_dir_for(
    home: &Path,
    local: bool,
    primary: Option<&std::ffi::OsStr>,
    legacy: Option<&std::ffi::OsStr>,
) -> PathBuf {
    if local {
        if let Some(dir) = primary.filter(|dir| !dir.is_empty()) {
            return PathBuf::from(dir);
        }
        if let Some(dir) = legacy.filter(|dir| !dir.is_empty()) {
            return PathBuf::from(dir);
        }
    }
    let mut path = home.to_path_buf();
    path.push(".minimax");
    path
}

const OWNED_FILE_STEM_JSON: &str = "tty7.json";
const OWNED_FILE_STEM_JS: &str = "tty7.js";

/// `PermissionRequest` fires the moment the permission dialog opens; the
/// `Notification` that also reports it can trail by seconds, and stays as the
/// fallback for older Claude builds that do not know the event. A hook that
/// prints nothing leaves the decision to the dialog. `PreToolUse` reports
/// questions and detects work resuming after a Stop.
const CLAUDE_HOOK_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session-start"),
    ("UserPromptSubmit", "prompt-submit"),
    ("PermissionRequest", "permission-request"),
    ("PreToolUse", "tool-start"),
    ("Notification", "notification"),
    ("PostToolUse", "tool-complete"),
    ("PostToolUseFailure", "tool-complete"),
    ("Stop", "stop"),
    ("SessionEnd", "session-end"),
];

/// Codex's `PermissionRequest` answered with no output falls through to its
/// own approval prompt, so it reports the wait without deciding anything.
/// `PostToolUse` is what takes the pane off waiting once the approved tool has
/// run, and `PreToolUse` catches `request_user_input` (see
/// [`QUESTION_TOOLS`]), which Codex runs without asking for approval.
const CODEX_HOOK_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session-start"),
    ("UserPromptSubmit", "prompt-submit"),
    ("PermissionRequest", "permission-request"),
    ("PreToolUse", "tool-start"),
    ("PostToolUse", "tool-complete"),
    ("Stop", "stop"),
];

const TRAE_CODE_HOOK_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session-start"),
    ("UserPromptSubmit", "prompt-submit"),
    ("PermissionRequest", "permission-request"),
    ("PostToolUse", "tool-complete"),
    ("Stop", "stop"),
    ("SessionEnd", "session-end"),
];

/// Gemini names the turn boundaries after the agent rather than the user, and
/// omitting `matcher` matches everything (`hookPlanner.ts`, `!entry.matcher`),
/// so the bare entries [`hook_map_install`] already writes are enough.
const GEMINI_HOOK_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session-start"),
    ("BeforeAgent", "prompt-submit"),
    ("Notification", "notification"),
    ("AfterTool", "tool-complete"),
    ("AfterAgent", "stop"),
    ("SessionEnd", "session-end"),
];

/// Empryo uses Claude-compatible lifecycle hooks in ~/.empryo/hooks.json.
const EMPRYO_HOOK_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session-start"),
    ("UserPromptSubmit", "prompt-submit"),
    ("PostToolUse", "tool-complete"),
    ("Stop", "stop"),
    ("StopFailure", "stop"),
    ("SessionEnd", "session-end"),
];

const DROID_HOOK_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session-start"),
    ("UserPromptSubmit", "prompt-submit"),
    ("Notification", "notification"),
    ("PostToolUse", "tool-complete"),
    ("Stop", "stop"),
    ("SessionEnd", "session-end"),
];

/// Qwen is the only agent here with a first-class permission event, so it needs
/// none of the notification sniffing in [`effective_event`] — and it gets no
/// `Notification` hook at all, which would only muddy a status the dedicated
/// event already reports precisely.
const QWEN_HOOK_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session-start"),
    ("UserPromptSubmit", "prompt-submit"),
    ("PermissionRequest", "permission-request"),
    ("PostToolUse", "tool-complete"),
    ("Stop", "stop"),
    ("SessionEnd", "session-end"),
];

/// jcode's lifecycle keys under `[hooks]` in its `config.toml`, each holding
/// one command or an ordered list of them. jcode runs these as detached
/// observers and describes the event in `JCODE_HOOK_*` environment variables
/// rather than on stdin — see [`hook_payload`].
const JCODE_HOOK_EVENTS: &[(&str, &str)] = &[
    ("turn_start", "prompt-submit"),
    ("turn_end", "stop"),
    ("session_start", "session-start"),
    ("session_end", "session-end"),
    ("post_tool", "tool-complete"),
];

/// Kimi Code's hooks live as `[[hooks]]` entries in its main `config.toml` —
/// the same file that holds the user's providers and models — so they go
/// through the TOML merge strategy rather than a JSON map or an owned file.
/// Like Qwen it has a first-class permission event, so it needs no
/// `Notification` hook and none of the sniffing in [`effective_event`].
///
/// `Stop` alone does not cover every way a turn ends here: Kimi's own event
/// reference says `Stop` "does not fire on interrupts, so this event fires
/// instead" of `Interrupt`, and a turn that dies on an error reports
/// `StopFailure`. Without those two an <kbd>Esc</kbd> or a failed turn would
/// leave the pane on "working" forever and `tty7 wait` would only ever time
/// out, so both report the same end-of-turn as `Stop` does. All three are
/// observation-only events, and a doubled `stop` is idempotent.
const KIMI_HOOK_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session-start"),
    ("UserPromptSubmit", "prompt-submit"),
    ("PermissionRequest", "permission-request"),
    ("PostToolUse", "tool-complete"),
    ("Stop", "stop"),
    ("Interrupt", "stop"),
    ("StopFailure", "stop"),
    ("SessionEnd", "session-end"),
];

const GROK_HOOK_TIMEOUT_SECS: u32 = 10;

const GROK_HOOK_EVENTS: &[(&str, &str, Option<&str>)] = &[
    ("SessionStart", "session-start", None),
    ("UserPromptSubmit", "prompt-submit", None),
    ("Notification", "notification", Some("elicitation_dialog")),
    ("PostToolUse", "tool-complete", None),
    ("Stop", "stop", None),
    ("SessionEnd", "session-end", None),
];

const QODER_HOOK_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session-start"),
    ("UserPromptSubmit", "prompt-submit"),
    ("PermissionRequest", "permission-request"),
    // An authorized MCP tool can still pause for user input mid-call.
    ("Elicitation", "question-asked"),
    ("PostToolUse", "tool-complete"),
    ("Stop", "stop"),
    ("StopFailure", "stop"),
    ("SessionEnd", "session-end"),
];

/// CodeBuddy's hooks are Claude Code's, file layout and event names alike, but
/// like Qoder it has a first-class `PermissionRequest`, so it takes Qoder's
/// table rather than Claude's `Notification` sniffing. A turn that dies on an
/// API error reports `StopFailure` instead of `Stop`; without it the pane
/// would stay on working.
const CODEBUDDY_HOOK_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session-start"),
    ("UserPromptSubmit", "prompt-submit"),
    ("PermissionRequest", "permission-request"),
    // An authorized MCP tool can still pause for user input mid-call.
    ("Elicitation", "question-asked"),
    ("PostToolUse", "tool-complete"),
    ("Stop", "stop"),
    ("StopFailure", "stop"),
    ("SessionEnd", "session-end"),
];

/// Crush currently fires exactly one hook, `PreToolUse`, before every
/// top-level tool call and before its permission check. Its payload still
/// carries `session_id` and `cwd`, which is what resume needs.
///
/// It maps to `tool-complete`, not `prompt-submit`: with no `Stop` to follow,
/// a turn started here would never end, and a pane stuck on working asks
/// before every close and holds the tray and `tty7 wait` on a turn long over.
/// `tool-complete` records the session and bumps the activity counter while
/// leaving the status alone. When Crush ships `UserPromptSubmit`/`Stop` and
/// friends, they slot in here.
const CRUSH_HOOK_EVENTS: &[(&str, &str)] = &[("PreToolUse", "tool-complete")];

/// Command Code mirrors Claude's nested `hooks` map in
/// `~/.commandcode/settings.json`, but ships only four events:
/// SessionStart, PreToolUse, PostToolUse and Stop. There is no
/// UserPromptSubmit and no SessionEnd. PreToolUse is therefore the first
/// observable boundary of a new agent turn: treating it as prompt-submit
/// moves a pane out of Done before the tool runs. A text-only turn still has
/// no start event, but a tool-using turn no longer spends its whole run
/// labelled complete. PostToolUse keeps the activity counter moving until
/// Stop closes the turn.
const COMMANDCODE_HOOK_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session-start"),
    ("PreToolUse", "prompt-submit"),
    ("PostToolUse", "tool-complete"),
    ("Stop", "stop"),
];

/// MiniMax Code loads these entries from a native multi-file Plugin package.
/// Its public hook contract has explicit turn, permission and session events,
/// so there is no need to infer permissions from a generic notification.
const MINIMAX_HOOK_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session-start"),
    ("UserPromptSubmit", "prompt-submit"),
    ("PermissionRequest", "permission-request"),
    ("PostToolUse", "tool-complete"),
    ("Stop", "stop"),
    ("SessionEnd", "session-end"),
];

fn minimax_plugin_state(target: &HookTarget) -> HooksState {
    if minimax_reject_plugin_symlinks(target).is_err() {
        return HooksState::NotInstalled;
    }
    let manifest_path = target.minimax_plugin_manifest_path();
    let Ok(manifest) = minimax_read_text(target, &manifest_path) else {
        return HooksState::NotInstalled;
    };
    if !minimax_manifest_is_ours(&manifest) {
        return HooksState::NotInstalled;
    }

    let Ok(expected_manifest) = minimax_plugin_manifest() else {
        return HooksState::Outdated;
    };
    let Ok(expected_hooks) = minimax_plugin_hooks(target) else {
        return HooksState::Outdated;
    };
    let hooks = minimax_read_text(target, &target.minimax_plugin_hooks_path()).ok();
    let icon = minimax_read_bytes(target, &target.minimax_plugin_icon_path()).ok();
    if manifest == expected_manifest
        && hooks.as_deref() == Some(expected_hooks.as_str())
        && icon.as_deref() == Some(MINIMAX_PLUGIN_ICON)
    {
        HooksState::Installed
    } else {
        HooksState::Outdated
    }
}

fn minimax_plugin_install(target: &HookTarget) -> anyhow::Result<()> {
    minimax_reject_plugin_symlinks(target)?;
    let root = target.minimax_plugin_root();
    let manifest_path = target.minimax_plugin_manifest_path();
    let hooks_path = target.minimax_plugin_hooks_path();
    let icon_path = target.minimax_plugin_icon_path();
    let manifest_temp_path = target.minimax_plugin_manifest_temp_path();
    let hooks_temp_path = target.minimax_plugin_hooks_temp_path();
    let icon_temp_path = target.minimax_plugin_icon_temp_path();
    let manifest = minimax_plugin_manifest()?;
    let hooks = minimax_plugin_hooks(target)?;

    let root_exists = match target.host.stat(&root) {
        Ok(meta) => {
            if !meta.is_dir {
                return Err(anyhow::anyhow!(
                    "{} exists but is not a directory; not touching it",
                    root.display()
                ));
            }
            true
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(anyhow::anyhow!("read {}: {e}", root.display())),
    };

    let manifest_owned = match minimax_read_text(target, &manifest_path) {
        Ok(manifest) if !minimax_manifest_is_ours(&manifest) => {
            return Err(anyhow::anyhow!(
                "{} exists but wasn't written by tty7; not touching it",
                manifest_path.display()
            ));
        }
        Ok(_) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound && root_exists => {
            if !minimax_partial_package_is_ours(target, &hooks, &manifest)? {
                return Err(anyhow::anyhow!(
                    "{} exists without a tty7 manifest; not touching it",
                    root.display()
                ));
            }
            false
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(anyhow::anyhow!("read {}: {e}", manifest_path.display())),
    };

    match minimax_read_text(target, &hooks_path) {
        Ok(hooks) if !minimax_hooks_contain_ownership_marker(&hooks) => {
            return Err(anyhow::anyhow!(
                "{} exists but wasn't written by tty7; not touching it",
                hooks_path.display()
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(anyhow::anyhow!("read {}: {e}", hooks_path.display())),
    }

    let result = (|| {
        // Keep every package file behind a completed temporary write. This is
        // particularly important for remote hosts, where Host::write_file is
        // a direct server-side write and can otherwise leave a truncated
        // hooks or icon file that blocks the next install.
        minimax_publish_file(target, &hooks_path, &hooks_temp_path, hooks.as_bytes())?;
        minimax_publish_file(target, &icon_path, &icon_temp_path, MINIMAX_PLUGIN_ICON)?;
        minimax_publish_file(
            target,
            &manifest_path,
            &manifest_temp_path,
            manifest.as_bytes(),
        )?;
        Ok(())
    })();
    if result.is_err() {
        for path in [&hooks_temp_path, &icon_temp_path, &manifest_temp_path] {
            let _ = target.host.remove(path, false);
        }
        if !manifest_owned {
            minimax_cleanup_partial_package(target, &hooks);
        }
    }
    result
}

fn minimax_plugin_uninstall(target: &HookTarget) -> anyhow::Result<HookOutcome> {
    minimax_reject_plugin_symlinks(target)?;
    let root = target.minimax_plugin_root();
    let manifest_path = target.minimax_plugin_manifest_path();
    let hooks_path = target.minimax_plugin_hooks_path();
    let icon_path = target.minimax_plugin_icon_path();
    let hooks_temp_path = target.minimax_plugin_hooks_temp_path();
    let icon_temp_path = target.minimax_plugin_icon_temp_path();
    let manifest_temp_path = target.minimax_plugin_manifest_temp_path();

    match target.host.stat(&root) {
        Ok(meta) if !meta.is_dir => {
            return Err(anyhow::anyhow!(
                "{} is not a directory; not touching it",
                root.display()
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(HookOutcome::NothingInstalled);
        }
        Err(e) => return Err(anyhow::anyhow!("read {}: {e}", root.display())),
    }

    let manifest = match minimax_read_text(target, &manifest_path) {
        Ok(manifest) => manifest,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(HookOutcome::NothingInstalled);
        }
        Err(e) => return Err(anyhow::anyhow!("read {}: {e}", manifest_path.display())),
    };
    if !minimax_manifest_is_ours(&manifest) {
        return Err(anyhow::anyhow!(
            "{} wasn't written by tty7; not touching it",
            manifest_path.display()
        ));
    }

    let hooks = match minimax_read_text(target, &hooks_path) {
        Ok(hooks) => Some(hooks),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(anyhow::anyhow!("read {}: {e}", hooks_path.display())),
    };
    if hooks
        .as_deref()
        .is_some_and(|text| !minimax_hooks_contain_ownership_marker(text))
    {
        return Err(anyhow::anyhow!(
            "{} wasn't written by tty7; not touching it",
            hooks_path.display()
        ));
    }

    let remove_icon = minimax_read_bytes(target, &icon_path)
        .ok()
        .is_some_and(|bytes| bytes == MINIMAX_PLUGIN_ICON);

    if hooks.is_some() {
        target.host.remove(&hooks_path, false)?;
    }
    target.host.remove(&manifest_path, false)?;
    for path in [&hooks_temp_path, &icon_temp_path, &manifest_temp_path] {
        let _ = target.host.remove(path, false);
    }
    if remove_icon {
        target.host.remove(&icon_path, false)?;
    }

    for dir in [
        target.under(&root, &["hooks"]),
        target.under(&root, &[".minimax-plugin"]),
        root,
    ] {
        let _ = target.host.remove(&dir, false);
    }
    Ok(HookOutcome::Removed)
}

fn minimax_publish_file(
    target: &HookTarget,
    final_path: &Path,
    temp_path: &Path,
    bytes: &[u8],
) -> anyhow::Result<()> {
    if let Some(parent) = final_path.parent() {
        target.host.create_dir(parent, true)?;
    }
    // This path is already tty7's managed staging file. Calling
    // HookTarget::write here would wrap it in config::write_atomic on local
    // hosts and create a second, untracked temporary file.
    target.host.write_file(temp_path, bytes)?;
    match target.host.stat(final_path) {
        Ok(_) => target.host.remove(final_path, false)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(anyhow::anyhow!("read {}: {e}", final_path.display())),
    }
    target.host.rename(temp_path, final_path)?;
    Ok(())
}

fn minimax_reject_plugin_symlinks(target: &HookTarget) -> anyhow::Result<()> {
    for path in target.minimax_plugin_guard_paths() {
        minimax_reject_symlink(target, &path)?;
    }
    Ok(())
}

fn minimax_partial_package_is_ours(
    target: &HookTarget,
    expected_hooks: &str,
    expected_manifest: &str,
) -> anyhow::Result<bool> {
    let root = target.minimax_plugin_root();
    let mut has_hook_marker = false;
    let mut has_unverified_file = false;
    for entry in target.host.read_dir(&root, None)? {
        if entry.is_symlink {
            return Ok(false);
        }
        match entry.name.as_str() {
            ".minimax-plugin" => {
                if !entry.is_dir {
                    return Ok(false);
                }
                for item in target
                    .host
                    .read_dir(&target.under(&root, &[".minimax-plugin"]), None)?
                {
                    if item.is_symlink || item.is_dir || item.name != MINIMAX_PLUGIN_MANIFEST_TEMP {
                        return Ok(false);
                    }
                    match minimax_read_text(target, &target.minimax_plugin_manifest_temp_path()) {
                        Ok(text) if text == expected_manifest => {}
                        Ok(_) => has_unverified_file = true,
                        Err(_) => return Ok(false),
                    }
                }
            }
            "hooks" => {
                if !entry.is_dir {
                    return Ok(false);
                }
                let hooks_dir = target.under(&root, &["hooks"]);
                let entries = target.host.read_dir(&hooks_dir, None)?;
                if entries.len() > 1
                    || entries
                        .iter()
                        .any(|item| item.is_symlink || item.is_dir || item.name != "tty7.json")
                {
                    return Ok(false);
                }
                match minimax_read_text(target, &target.minimax_plugin_hooks_path()) {
                    Ok(text) if minimax_hooks_are_owned(&text, expected_hooks) => {
                        has_hook_marker = true;
                    }
                    Ok(_) => has_unverified_file = true,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(_) => return Ok(false),
                }
            }
            "icon.png" => {
                if entry.is_dir {
                    return Ok(false);
                }
                if minimax_read_bytes(target, &target.minimax_plugin_icon_path())
                    .ok()
                    .as_deref()
                    != Some(MINIMAX_PLUGIN_ICON)
                {
                    has_unverified_file = true;
                }
            }
            MINIMAX_PLUGIN_HOOKS_TEMP => {
                if entry.is_dir {
                    return Ok(false);
                }
                match minimax_read_bytes(target, &target.minimax_plugin_hooks_temp_path()) {
                    Ok(bytes)
                        if std::str::from_utf8(&bytes)
                            .is_ok_and(|text| minimax_hooks_are_owned(text, expected_hooks)) =>
                    {
                        has_hook_marker = true;
                    }
                    // A first write may stop before even the marker is complete.
                    // Accept an exact prefix at this reserved staging path,
                    // but do not use it to claim ownership of other files.
                    Ok(bytes) if expected_hooks.as_bytes().starts_with(&bytes) => {}
                    Ok(_) => has_unverified_file = true,
                    Err(_) => return Ok(false),
                }
            }
            MINIMAX_PLUGIN_ICON_TEMP => {
                if entry.is_dir {
                    return Ok(false);
                }
                has_unverified_file = true;
            }
            _ => return Ok(false),
        }
    }
    Ok(!has_unverified_file || has_hook_marker)
}

fn minimax_cleanup_partial_package(target: &HookTarget, expected_hooks: &str) {
    let hook_owned = minimax_read_text(target, &target.minimax_plugin_hooks_path())
        .ok()
        .is_some_and(|text| minimax_hooks_are_owned(&text, expected_hooks));
    let temp_hook_owned = minimax_read_text(target, &target.minimax_plugin_hooks_temp_path())
        .ok()
        .is_some_and(|text| minimax_hooks_are_owned(&text, expected_hooks));
    if hook_owned || temp_hook_owned {
        let _ = target
            .host
            .remove(&target.minimax_plugin_hooks_path(), false);
        let _ = target
            .host
            .remove(&target.minimax_plugin_icon_path(), false);
    }
    for path in [
        target.minimax_plugin_hooks_temp_path(),
        target.minimax_plugin_icon_temp_path(),
    ] {
        let _ = target.host.remove(&path, false);
    }
    if target
        .host
        .stat(&target.minimax_plugin_manifest_path())
        .is_ok()
    {
        let _ = target
            .host
            .remove(&target.minimax_plugin_manifest_path(), false);
    }
    for dir in [
        target.under(&target.minimax_plugin_root(), &["hooks"]),
        target.under(&target.minimax_plugin_root(), &[".minimax-plugin"]),
        target.minimax_plugin_root(),
    ] {
        let _ = target.host.remove(&dir, false);
    }
}

fn minimax_hooks_contain_ownership_marker(text: &str) -> bool {
    text.contains(MINIMAX_PLUGIN_HOOKS_MARKER) || text.contains(&HookAgent::MiniMaxCode.marker())
}

fn minimax_hooks_are_owned(text: &str, expected_hooks: &str) -> bool {
    text == expected_hooks || minimax_hooks_contain_ownership_marker(text)
}

fn minimax_plugin_manifest() -> anyhow::Result<String> {
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "schemaVersion": 1,
        "name": MINIMAX_PLUGIN_NAME,
        "displayName": "tty7 Agent Hooks",
        "version": MINIMAX_PLUGIN_VERSION,
        "description": MINIMAX_PLUGIN_DESCRIPTION,
        "author": MINIMAX_PLUGIN_AUTHOR,
        "icon": "icon.png",
        "category": "Other",
        "exampleQueries": [],
        "apps": [],
        "mcpServers": [],
        "skills": [],
        "hooks": ["hooks/tty7.json"],
        "hostBindings": []
    }))?)
}

fn minimax_plugin_hooks(target: &HookTarget) -> anyhow::Result<String> {
    let mut hooks = serde_json::Map::new();
    for (hook_event, tty7_event) in MINIMAX_HOOK_EVENTS {
        hooks.insert(
            (*hook_event).to_string(),
            serde_json::json!([{
                "hooks": [{
                    "type": "command",
                    "command": target.hook_command(HookAgent::MiniMaxCode, tty7_event)
                }]
            }]),
        );
    }
    let mut package = serde_json::Map::new();
    package.insert(
        "_tty7".to_string(),
        serde_json::Value::String(MINIMAX_PLUGIN_HOOKS_MARKER.to_string()),
    );
    package.insert("hooks".to_string(), serde_json::Value::Object(hooks));
    Ok(serde_json::to_string_pretty(&serde_json::Value::Object(
        package,
    ))?)
}

fn minimax_manifest_is_ours(text: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return false;
    };
    value.get("name").and_then(|v| v.as_str()) == Some(MINIMAX_PLUGIN_NAME)
        && value.get("author").and_then(|v| v.as_str()) == Some(MINIMAX_PLUGIN_AUTHOR)
        && value.get("description").and_then(|v| v.as_str()) == Some(MINIMAX_PLUGIN_DESCRIPTION)
}

fn minimax_reject_symlink(target: &HookTarget, path: &Path) -> anyhow::Result<()> {
    match target.host.stat(path) {
        Ok(meta) if meta.is_symlink => Err(anyhow::anyhow!(
            "{} is a symlink; not touching it",
            path.display()
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(anyhow::anyhow!("read {}: {e}", path.display())),
    }
}

fn minimax_read_text(target: &HookTarget, path: &Path) -> io::Result<String> {
    minimax_reject_symlink(target, path).map_err(|e| io::Error::other(e.to_string()))?;
    target.read(path)
}

fn minimax_read_bytes(target: &HookTarget, path: &Path) -> io::Result<Vec<u8>> {
    minimax_reject_symlink(target, path).map_err(|e| io::Error::other(e.to_string()))?;
    target.host.read_file(path, MAX_CONFIG_BYTES)
}

/// Cursor's `hooks.json` events, camel-cased and flat (see
/// [`HookAgent::flat_hook_map`]). The payloads name the session
/// `conversation_id`, which [`build_hook_sequence`] reads as the session id.
///
/// The interactive `cursor-agent` TUI — what runs in a tty7 pane — fires the
/// editor's turn hooks: `beforeSubmitPrompt` opens a turn and `stop` closes
/// it, with a status of `completed`, `aborted` or `error`. `postToolUse` is
/// plain tool activity. Print mode (`cursor-agent -p`) sends neither
/// `beforeSubmitPrompt` nor `stop` (a known gap per Cursor staff, 2026-08),
/// so a `-p` run records its session but shows no status.
///
/// None of these are Cursor's permission hooks, which would block the agent
/// on the empty stdout `tty7 agent-hook` prints.
const CURSOR_HOOK_EVENTS: &[(&str, &str)] = &[
    ("sessionStart", "session-start"),
    ("beforeSubmitPrompt", "prompt-submit"),
    ("postToolUse", "tool-complete"),
    ("stop", "stop"),
    ("sessionEnd", "session-end"),
];

fn hook_map_state(
    target: &HookTarget,
    path: &Path,
    agent: HookAgent,
    events: &[(&str, &str)],
) -> HooksState {
    let Ok(text) = target.read(path) else {
        return HooksState::NotInstalled;
    };
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&text) else {
        return HooksState::NotInstalled;
    };
    let marker = agent.marker();
    let (mut any, mut complete) = (false, true);
    // A file without the version Cursor demands is ignored by it, hooks and
    // all. Only a missing one counts: install never overwrites the user's.
    if agent.hook_map_version().is_some() && root.get("version").is_none() {
        complete = false;
    }
    for (hook_event, tty7_event) in events {
        let ours = root
            .get("hooks")
            .and_then(|h| h.get(hook_event))
            .and_then(|e| e.as_array())
            .and_then(|list| list.iter().find_map(|m| marker_hook(m, &marker)));
        match ours {
            Some(hook) => {
                any = true;
                let command = hook.get("command").and_then(|c| c.as_str());
                let name = hook.get("name").and_then(|n| n.as_str());
                if command != Some(target.hook_command(agent, tty7_event).as_str())
                    || name != agent.hook_entry_name()
                {
                    complete = false;
                }
            }
            None => complete = false,
        }
    }
    match (any, complete) {
        (false, _) => HooksState::NotInstalled,
        (true, true) => HooksState::Installed,
        (true, false) => HooksState::Outdated,
    }
}

fn hook_map_install(
    target: &HookTarget,
    path: &Path,
    agent: HookAgent,
    events: &[(&str, &str)],
) -> anyhow::Result<()> {
    let mut root: serde_json::Value = match target.read(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| {
            anyhow::anyhow!(
                "{} is not valid JSON ({e}); not touching it",
                path.display()
            )
        })?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => serde_json::json!({}),
        Err(e) => return Err(anyhow::anyhow!("read {}: {e}", path.display())),
    };
    if !root.is_object() {
        return Err(anyhow::anyhow!(
            "{} is not a JSON object; not touching it",
            path.display()
        ));
    }

    if let Some(version) = agent.hook_map_version() {
        root.as_object_mut()
            .unwrap()
            .entry("version")
            .or_insert_with(|| serde_json::json!(version));
    }

    let hooks = root
        .as_object_mut()
        .unwrap()
        .entry("hooks")
        .or_insert_with(|| serde_json::json!({}));
    if !hooks.is_object() {
        return Err(anyhow::anyhow!(
            "\"hooks\" in {} is not an object; not touching it",
            path.display()
        ));
    }

    let marker = agent.marker();
    for (hook_event, tty7_event) in events {
        let command = target.hook_command(agent, tty7_event);
        let entries = hooks
            .as_object_mut()
            .unwrap()
            .entry(*hook_event)
            .or_insert_with(|| serde_json::json!([]));
        let Some(list) = entries.as_array_mut() else {
            continue;
        };
        list.retain(|matcher| marker_command(matcher, &marker).is_none());
        if agent.flat_hook_map() {
            list.push(serde_json::json!({ "command": command }));
        } else {
            let mut hook = serde_json::json!({ "type": "command", "command": command });
            if let Some(name) = agent.hook_entry_name() {
                hook["name"] = serde_json::Value::String(name.to_string());
            }
            list.push(serde_json::json!({ "hooks": [hook] }));
        }
    }

    target.write(path, serde_json::to_string_pretty(&root)?.as_bytes())
}

fn hook_map_uninstall(
    target: &HookTarget,
    path: &Path,
    agent: HookAgent,
) -> anyhow::Result<HookOutcome> {
    let text = match target.read(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(HookOutcome::NothingInstalled);
        }
        Err(e) => return Err(anyhow::anyhow!("read {}: {e}", path.display())),
    };
    let mut root: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
        anyhow::anyhow!(
            "{} is not valid JSON ({e}); not touching it",
            path.display()
        )
    })?;

    let marker = agent.marker();
    let mut removed = 0;
    if let Some(hooks) = root.get_mut("hooks").and_then(|h| h.as_object_mut()) {
        for entries in hooks.values_mut() {
            if let Some(list) = entries.as_array_mut() {
                let before = list.len();
                list.retain(|matcher| marker_command(matcher, &marker).is_none());
                removed += before - list.len();
            }
        }
        hooks.retain(|_, entries| entries.as_array().is_none_or(|list| !list.is_empty()));
    }
    if removed == 0 {
        return Ok(HookOutcome::NoTty7Hooks);
    }
    target.write(path, serde_json::to_string_pretty(&root)?.as_bytes())?;
    Ok(HookOutcome::Removed)
}

/// The tty7 command an entry in a hook map carries, if it is one of ours.
///
/// Two shapes reach here. Claude and its imitators nest it at
/// `entry.hooks[].command`; Crush lifts `command` to the entry itself, the
/// same level as its `matcher`. Both are one list under `hooks.<Event>`, so
/// the state reader, the installer and the uninstaller all stay shared.
fn marker_command<'a>(entry: &'a serde_json::Value, marker: &str) -> Option<&'a str> {
    marker_hook(entry, marker)?.get("command")?.as_str()
}

/// The object that holds tty7's command in an entry of a hook map — the
/// entry itself when it is flat, else the hook nested in it — so the state
/// reader can check the fields beside the command too.
fn marker_hook<'a>(entry: &'a serde_json::Value, marker: &str) -> Option<&'a serde_json::Value> {
    let ours = |h: &serde_json::Value| {
        h.get("command")
            .and_then(|c| c.as_str())
            .is_some_and(|c| c.contains(marker))
    };
    if ours(entry) {
        return Some(entry);
    }
    entry
        .get("hooks")
        .and_then(|h| h.as_array())?
        .iter()
        .find(|h| ours(h))
}

const MUSE_PLUGIN_ID: &str = "tty7-presence";
const MUSE_HOOK_EVENTS: &[(&str, &str, &str)] = &[
    ("session-start", "SessionStart", "session-start"),
    ("prompt-submit", "UserPromptSubmit", "prompt-submit"),
    (
        "permission-request",
        "PermissionRequest",
        "permission-request",
    ),
    ("tool-complete", "PostToolUse", "tool-complete"),
    ("stop", "Stop", "stop"),
    ("stop-failure", "StopFailure", "stop"),
    ("interrupt", "Interrupt", "stop"),
    ("session-end", "SessionEnd", "session-end"),
];

fn muse_plugin_manifest(target: &HookTarget) -> serde_json::Value {
    let hooks: Vec<_> = MUSE_HOOK_EVENTS
        .iter()
        .map(|(id, event, tty7_event)| {
            serde_json::json!({
                "id": id, "event": event,
                "command": [target.exe.to_string_lossy(), "agent-hook", "muse", tty7_event],
                "timeoutMs": 5000, "async": *event == "Interrupt",
            })
        })
        .collect();
    serde_json::json!({
        "schemaVersion": 1, "name": MUSE_PLUGIN_ID, "displayName": "tty7 presence",
        "version": "1.0.0", "description": "tty7 agent-hook muse presence",
        "compat": {"source": "native", "manifestDir": ".muse-plugin"},
        "capabilities": {"hooks": hooks},
    })
}

/// Muse's native CLI owns its cache and approval records; do not write those directly.
fn muse_cli(args: &[String]) -> anyhow::Result<serde_json::Value> {
    let mut cmd = std::process::Command::new("muse");
    cmd.env("MUSE_NO_AUTO_UPDATE", "1")
        .args(["plugins"])
        .args(args)
        .arg("--json");
    // Settings and `tty7 doctor` both wait on this; a Muse that hangs (a
    // login prompt, a stuck update check) must not take either down with it.
    let out = crate::core::proc::output_within(
        crate::core::proc::hide_console(&mut cmd),
        std::time::Duration::from_secs(30),
    )?;
    if !out.status.success() {
        anyhow::bail!(
            "muse plugins {} failed ({}): {}",
            args.first().map(String::as_str).unwrap_or(""),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn muse_inspected_state(target: &HookTarget, inspected: &serde_json::Value) -> HooksState {
    if inspected["plugin"]["id"] != MUSE_PLUGIN_ID {
        return HooksState::NotInstalled;
    }
    let expected = muse_plugin_manifest(target);
    let complete = inspected["active"] == true
        && inspected["valid"] == true
        && expected["capabilities"]["hooks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|hook| {
                let declared = inspected["plugin"]["capabilities"]["hooks"]
                    .as_array()
                    .is_some_and(|hooks| {
                        hooks.iter().any(|installed| {
                            installed["id"] == hook["id"]
                                && installed["event"] == hook["event"]
                                && installed["command"] == hook["command"]
                                && installed["async"] == hook["async"]
                        })
                    });
                let approved =
                    inspected["runtime_capabilities"]
                        .as_array()
                        .is_some_and(|entries| {
                            entries.iter().any(|entry| {
                                entry["candidate"]["kind"] == "hook"
                                    && entry["candidate"]["capability_id"] == hook["id"]
                                    && entry["status"] == "trusted_enabled"
                            })
                        });
                declared && approved
            });
    if complete {
        HooksState::Installed
    } else {
        HooksState::Outdated
    }
}

fn muse_hooks_state(target: &HookTarget) -> HooksState {
    // A source bundle alone is not an installed plugin. Host has no remote exec API.
    if !target.is_local() {
        return HooksState::NotInstalled;
    }
    muse_cli(&["inspect".into(), MUSE_PLUGIN_ID.into()])
        .map(|value| muse_inspected_state(target, &value))
        .unwrap_or(HooksState::NotInstalled)
}

fn muse_install_commands(bundle: &Path) -> String {
    format!(
        "muse plugins install \"{}\" --scope user && muse plugins approve {MUSE_PLUGIN_ID} && muse plugins enable {MUSE_PLUGIN_ID}",
        bundle.display()
    )
}

fn muse_install_with(
    target: &HookTarget,
    path: &Path,
    mut run: impl FnMut(&[String]) -> anyhow::Result<serde_json::Value>,
) -> anyhow::Result<HookOutcome> {
    let bundle = path
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| anyhow::anyhow!("invalid Muse bundle path"))?;
    let content = serde_json::to_string_pretty(&muse_plugin_manifest(target))?;
    owned_file_install(target, path, &content, &HookAgent::Muse.marker())?;
    if !target.is_local() {
        return Ok(HookOutcome::MuseInstallManually(muse_install_commands(
            bundle,
        )));
    }
    run(&[
        "install".into(),
        bundle.to_string_lossy().into_owned(),
        "--scope".into(),
        "user".into(),
    ])?;
    run(&["approve".into(), MUSE_PLUGIN_ID.into()])?;
    run(&["enable".into(), MUSE_PLUGIN_ID.into()])?;
    let inspected = run(&["inspect".into(), MUSE_PLUGIN_ID.into()])?;
    if muse_inspected_state(target, &inspected) != HooksState::Installed {
        anyhow::bail!("Muse plugin was not activated; inspect {MUSE_PLUGIN_ID} before retrying");
    }
    Ok(HookOutcome::Installed)
}

fn muse_hooks_install(target: &HookTarget, path: &Path) -> anyhow::Result<HookOutcome> {
    muse_install_with(target, path, muse_cli)
}

fn muse_hooks_uninstall(target: &HookTarget, path: &Path) -> anyhow::Result<HookOutcome> {
    if !target.is_local() {
        return Ok(HookOutcome::MuseInstallManually(format!(
            "muse plugins remove {MUSE_PLUGIN_ID}"
        )));
    }
    if muse_hooks_state(target) != HooksState::NotInstalled {
        muse_cli(&["remove".into(), MUSE_PLUGIN_ID.into()])?;
    }
    owned_file_uninstall(target, path, &HookAgent::Muse.marker())
}

/// jcode accepts either one command or an ordered list (HookCommands).
fn jcode_commands(item: &toml_edit::Item) -> anyhow::Result<Vec<String>> {
    if let Some(command) = item.as_str() {
        return Ok(vec![command.to_owned()]);
    }
    if let Some(array) = item.as_array() {
        return array
            .iter()
            .map(|value| {
                value.as_str().map(str::to_owned).ok_or_else(|| {
                    anyhow::anyhow!("jcode hook commands must be strings; not touching it")
                })
            })
            .collect();
    }
    anyhow::bail!("jcode hook must be a string or an array of strings; not touching it")
}

fn set_jcode_commands(table: &mut toml_edit::Table, key: &str, commands: &[String]) {
    match commands {
        [] => {
            table.remove(key);
        }
        [command] => {
            table[key] = toml_edit::value(command.clone());
        }
        _ => {
            let mut array = toml_edit::Array::new();
            for command in commands {
                array.push(command.as_str());
            }
            table[key] = toml_edit::value(array);
        }
    }
}

fn jcode_hooks_state(target: &HookTarget, path: &Path) -> HooksState {
    let Ok(text) = target.read(path) else {
        return HooksState::NotInstalled;
    };
    let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
        return HooksState::NotInstalled;
    };
    let Some(table) = doc.get("hooks").and_then(|item| item.as_table()) else {
        return HooksState::NotInstalled;
    };
    let marker = HookAgent::Jcode.marker();
    let commands: Vec<_> = JCODE_HOOK_EVENTS
        .iter()
        .map(|(key, _)| {
            table
                .get(*key)
                .map(jcode_commands)
                .transpose()
                .ok()
                .flatten()
                .unwrap_or_default()
        })
        .collect();
    let ours = commands
        .iter()
        .flatten()
        .any(|command| command.contains(&marker));
    let complete = JCODE_HOOK_EVENTS
        .iter()
        .zip(&commands)
        .all(|((_, event), list)| {
            let expected = target.hook_command(HookAgent::Jcode, event);
            let marked: Vec<_> = list
                .iter()
                .filter(|command| command.contains(&marker))
                .collect();
            marked.len() == 1 && marked[0] == &expected
        });
    if complete {
        HooksState::Installed
    } else if ours {
        HooksState::Outdated
    } else {
        HooksState::NotInstalled
    }
}

fn jcode_hooks_install(target: &HookTarget, path: &Path) -> anyhow::Result<()> {
    let mut doc: toml_edit::DocumentMut = match target.read(path) {
        Ok(text) => text.parse().map_err(|e| {
            anyhow::anyhow!(
                "{} is not valid TOML ({e}); not touching it",
                path.display()
            )
        })?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => toml_edit::DocumentMut::new(),
        Err(e) => return Err(anyhow::anyhow!("read {}: {e}", path.display())),
    };
    let hooks = doc.entry("hooks").or_insert(toml_edit::table());
    let table = hooks.as_table_mut().ok_or_else(|| {
        anyhow::anyhow!("{} hooks is not a table; not touching it", path.display())
    })?;
    let marker = HookAgent::Jcode.marker();
    for (key, event) in JCODE_HOOK_EVENTS {
        let mut commands = table
            .get(*key)
            .map(jcode_commands)
            .transpose()?
            .unwrap_or_default();
        commands.retain(|command| !command.contains(&marker));
        commands.push(target.hook_command(HookAgent::Jcode, event));
        set_jcode_commands(table, key, &commands);
    }
    target.write(path, doc.to_string().as_bytes())
}

fn jcode_hooks_uninstall(target: &HookTarget, path: &Path) -> anyhow::Result<HookOutcome> {
    let text = match target.read(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(HookOutcome::NothingInstalled),
        Err(e) => return Err(anyhow::anyhow!("read {}: {e}", path.display())),
    };
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| {
        anyhow::anyhow!(
            "{} is not valid TOML ({e}); not touching it",
            path.display()
        )
    })?;
    let Some(table) = doc.get_mut("hooks").and_then(|v| v.as_table_mut()) else {
        return Ok(HookOutcome::NoTty7Hooks);
    };
    let marker = HookAgent::Jcode.marker();
    let mut removed = false;
    for (key, _) in JCODE_HOOK_EVENTS {
        let Some(item) = table.get(*key) else {
            continue;
        };
        let mut commands = jcode_commands(item)?;
        let before = commands.len();
        commands.retain(|command| !command.contains(&marker));
        if commands.len() != before {
            set_jcode_commands(table, key, &commands);
            removed = true;
        }
    }
    if !removed {
        return Ok(HookOutcome::NoTty7Hooks);
    }
    target.write(path, doc.to_string().as_bytes())?;
    Ok(HookOutcome::Removed)
}

fn toml_hooks_state(
    target: &HookTarget,
    path: &Path,
    agent: HookAgent,
    events: &[(&str, &str)],
) -> HooksState {
    let Ok(text) = target.read(path) else {
        return HooksState::NotInstalled;
    };
    let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
        return HooksState::NotInstalled;
    };
    let marker = agent.marker();
    let marked: Vec<&toml_edit::Table> = doc
        .get("hooks")
        .and_then(|h| h.as_array_of_tables())
        .into_iter()
        .flatten()
        .filter(|entry| toml_command_is_marked(entry, &marker))
        .collect();
    if marked.is_empty() {
        return HooksState::NotInstalled;
    }
    // Every marked entry counts towards the total, `event` or no `event`: a
    // hand-edit that drops the key leaves an entry that is ours and is broken,
    // which is exactly what Outdated means. Reporting NotInstalled instead
    // would hide it from `refresh_hooks`, which only ever revisits Outdated.
    let complete = marked.len() == events.len()
        && events.iter().all(|(hook_event, tty7_event)| {
            let command = target.hook_command(agent, tty7_event);
            marked.iter().any(|entry| {
                entry.get("event").and_then(|e| e.as_str()) == Some(*hook_event)
                    && entry.get("command").and_then(|c| c.as_str()) == Some(command.as_str())
            })
        });
    if complete {
        HooksState::Installed
    } else {
        HooksState::Outdated
    }
}

fn toml_hooks_install(
    target: &HookTarget,
    path: &Path,
    agent: HookAgent,
    events: &[(&str, &str)],
) -> anyhow::Result<()> {
    let mut doc: toml_edit::DocumentMut = match target.read(path) {
        Ok(text) => text.parse().map_err(|e| {
            anyhow::anyhow!(
                "{} is not valid TOML ({e}); not touching it",
                path.display()
            )
        })?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => toml_edit::DocumentMut::new(),
        Err(e) => return Err(anyhow::anyhow!("read {}: {e}", path.display())),
    };

    // `hooks = []` and no `hooks` key at all say the same thing, but toml_edit
    // keeps an empty inline array and an array of tables apart. Promote the
    // one to the other rather than refusing over a difference that carries no
    // configuration and that the user cannot see.
    if doc
        .get("hooks")
        .and_then(|h| h.as_array())
        .is_some_and(|a| a.is_empty())
    {
        doc.remove("hooks");
    }

    let hooks = doc.entry("hooks").or_insert(toml_edit::Item::ArrayOfTables(
        toml_edit::ArrayOfTables::new(),
    ));
    let Some(list) = hooks.as_array_of_tables_mut() else {
        return Err(anyhow::anyhow!(
            "\"hooks\" in {} is not an array of tables; not touching it",
            path.display()
        ));
    };

    let marker = agent.marker();
    list.retain(|entry| !toml_command_is_marked(entry, &marker));
    for (hook_event, tty7_event) in events {
        let mut entry = toml_edit::Table::new();
        entry["event"] = toml_edit::value(*hook_event);
        entry["command"] = toml_edit::value(target.hook_command(agent, tty7_event));
        list.push(entry);
    }

    target.write(path, doc.to_string().as_bytes())
}

fn toml_hooks_uninstall(
    target: &HookTarget,
    path: &Path,
    agent: HookAgent,
) -> anyhow::Result<HookOutcome> {
    let text = match target.read(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(HookOutcome::NothingInstalled);
        }
        Err(e) => return Err(anyhow::anyhow!("read {}: {e}", path.display())),
    };
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| {
        anyhow::anyhow!(
            "{} is not valid TOML ({e}); not touching it",
            path.display()
        )
    })?;

    let marker = agent.marker();
    let mut removed = 0;
    if let Some(list) = doc
        .get_mut("hooks")
        .and_then(|h| h.as_array_of_tables_mut())
    {
        let before = list.len();
        list.retain(|entry| !toml_command_is_marked(entry, &marker));
        removed = before - list.len();
        if list.is_empty() {
            doc.remove("hooks");
        }
    }
    if removed == 0 {
        return Ok(HookOutcome::NoTty7Hooks);
    }
    target.write(path, doc.to_string().as_bytes())?;
    Ok(HookOutcome::Removed)
}

fn toml_command_is_marked(entry: &toml_edit::Table, marker: &str) -> bool {
    entry
        .get("command")
        .and_then(|c| c.as_str())
        .is_some_and(|c| c.contains(marker))
}

/// Returns the bare file name of `exe` when resolving that name from PATH
/// yields the same binary. Returns `None` when the name does not resolve, or
/// when an earlier PATH entry contains a different file with the same name
/// (a bare-name command would then invoke the wrong binary).
#[cfg(windows)]
fn path_resolvable_name(exe: &Path) -> Option<String> {
    let name = exe.file_name()?.to_str()?;
    let path_var = std::env::var_os("PATH")?;
    let exe_canonical = std::fs::canonicalize(exe).ok()?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        let Ok(candidate_canonical) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        if same_windows_path(&candidate_canonical, &exe_canonical) {
            return Some(name.to_string());
        }
        return None;
    }
    None
}

#[cfg(windows)]
fn same_windows_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy()
        .eq_ignore_ascii_case(&b.to_string_lossy())
}

fn enable_codex_hooks_feature() -> Result<(), String> {
    let candidates = [
        PathBuf::from("/opt/homebrew/bin/codex"),
        PathBuf::from("/usr/local/bin/codex"),
    ]
    .into_iter()
    .chain(home_dir().map(|h| h.join(".local/bin/codex")))
    .find(|p| p.exists());
    let program = candidates.unwrap_or_else(|| PathBuf::from("codex"));
    let mut cmd = std::process::Command::new(&program);
    cmd.args(["features", "enable", "hooks"]);
    match crate::core::proc::hide_console(&mut cmd).output() {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => Err(format!(
            "codex exited with {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )),
        Err(e) => Err(format!("{}: {e}", program.display())),
    }
}

/// The key tty7's entry lives under in Antigravity's `hooks.json`.
///
/// Antigravity names every hook set at the root of the file —
/// `{"<name>": {"<Event>": [...]}}` — rather than grouping handlers under a
/// shared `hooks` object the way Claude does, so tty7 owns one named set and
/// never has to pick its commands out of the user's lists.
const ANTIGRAVITY_HOOK_SET: &str = "tty7";

/// Antigravity CLI's lifecycle events, mapped onto tty7's.
///
/// `SessionStart` captures the conversation id on startup. `PreInvocation` fires
/// before every model call of a turn, so `effective_event` keeps only the first
/// one as the turn start; `Stop` fires when the execution loop ends. The
/// `PreToolUse` gate is left alone: it must answer with a `decision`, and an
/// empty reply from a status hook has no business deciding anything.
fn antigravity_hook_set(target: &HookTarget) -> serde_json::Value {
    let handler = |event: &str| {
        serde_json::json!({
            "type": "command",
            "command": target.hook_command(HookAgent::Antigravity, event),
            "timeout": 5,
        })
    };
    serde_json::json!({
        "SessionStart": [handler("session-start")],
        "PreInvocation": [handler("prompt-submit")],
        "PostToolUse": [{ "matcher": "*", "hooks": [handler("tool-complete")] }],
        "Stop": [handler("stop")],
    })
}

fn read_json_object(target: &HookTarget, path: &Path) -> anyhow::Result<Option<serde_json::Value>> {
    let text = match target.read(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(anyhow::anyhow!("read {}: {e}", path.display())),
    };
    if text.trim().is_empty() {
        return Ok(Some(serde_json::json!({})));
    }
    let root: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
        anyhow::anyhow!(
            "{} is not valid JSON ({e}); not touching it",
            path.display()
        )
    })?;
    if !root.is_object() {
        return Err(anyhow::anyhow!(
            "{} is not a JSON object; not touching it",
            path.display()
        ));
    }
    Ok(Some(root))
}

fn named_hook_set_state(
    target: &HookTarget,
    path: &Path,
    expected: &serde_json::Value,
) -> HooksState {
    match read_json_object(target, path) {
        Ok(Some(root)) => match root.get(ANTIGRAVITY_HOOK_SET) {
            None => HooksState::NotInstalled,
            Some(set) if set == expected => HooksState::Installed,
            Some(_) => HooksState::Outdated,
        },
        _ => HooksState::NotInstalled,
    }
}

fn named_hook_set_install(
    target: &HookTarget,
    path: &Path,
    set: serde_json::Value,
) -> anyhow::Result<()> {
    let mut root = read_json_object(target, path)?.unwrap_or_else(|| serde_json::json!({}));
    root.as_object_mut()
        .unwrap()
        .insert(ANTIGRAVITY_HOOK_SET.to_string(), set);
    target.write(path, serde_json::to_string_pretty(&root)?.as_bytes())
}

fn named_hook_set_uninstall(target: &HookTarget, path: &Path) -> anyhow::Result<HookOutcome> {
    let Some(mut root) = read_json_object(target, path)? else {
        return Ok(HookOutcome::NothingInstalled);
    };
    if root
        .as_object_mut()
        .unwrap()
        .remove(ANTIGRAVITY_HOOK_SET)
        .is_none()
    {
        return Ok(HookOutcome::NoTty7Hooks);
    }
    target.write(path, serde_json::to_string_pretty(&root)?.as_bytes())?;
    Ok(HookOutcome::Removed)
}

fn owned_file_content(target: &HookTarget, agent: HookAgent) -> Option<String> {
    match agent {
        HookAgent::Copilot => copilot_hooks_json(target),
        HookAgent::OpenCode => opencode_plugin_js(target),
        HookAgent::Pi | HookAgent::OhMyPi | HookAgent::PrimeAgent => pi_extension_ts(target, agent),
        HookAgent::Grok => grok_hooks_json(target),
        HookAgent::Goose => goose_hooks_json(target),
        HookAgent::Claude
        | HookAgent::Codex
        | HookAgent::TraeCode
        | HookAgent::Gemini
        | HookAgent::Droid
        | HookAgent::Qwen
        | HookAgent::QoderCLI
        | HookAgent::QoderCLICn
        | HookAgent::Crush
        | HookAgent::Kimi
        | HookAgent::CommandCode
        | HookAgent::MiniMaxCode
        | HookAgent::CodeBuddy
        | HookAgent::Cursor
        | HookAgent::Antigravity
        | HookAgent::Empryo
        | HookAgent::Jcode
        | HookAgent::Muse => None,
    }
}

fn owned_file_state(target: &HookTarget, path: &Path, expected: &str, marker: &str) -> HooksState {
    let Ok(contents) = target.read(path) else {
        return HooksState::NotInstalled;
    };
    if contents == expected {
        HooksState::Installed
    } else if contents.contains(marker) {
        HooksState::Outdated
    } else {
        HooksState::NotInstalled
    }
}

fn owned_file_install(
    target: &HookTarget,
    path: &Path,
    content: &str,
    marker: &str,
) -> anyhow::Result<()> {
    if let Ok(existing) = target.read(path)
        && !existing.contains(marker)
    {
        return Err(anyhow::anyhow!(
            "{} exists but wasn't written by tty7; not touching it",
            path.display()
        ));
    }
    target.write(path, content.as_bytes())
}

fn owned_file_uninstall(
    target: &HookTarget,
    path: &Path,
    marker: &str,
) -> anyhow::Result<HookOutcome> {
    let contents = match target.read(path) {
        Ok(c) => c,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(HookOutcome::NothingInstalled);
        }
        Err(e) => return Err(anyhow::anyhow!("read {}: {e}", path.display())),
    };
    if !contents.contains(marker) {
        return Err(anyhow::anyhow!(
            "{} wasn't written by tty7; not touching it",
            path.display()
        ));
    }
    target.host.remove(path, false)?;
    // Take the directories tty7 generated with it, innermost first, stopping at
    // the one named after tty7. `remove` is not recursive, so a directory still
    // holding someone else's file simply survives the attempt. Goose nests one
    // level deeper than the rest (`.../tty7/hooks/hooks.json`), which is why
    // this walks rather than checking a single parent.
    let mut dir = path.parent();
    while let Some(d) = dir {
        if d.file_name().is_some_and(|n| n == "tty7") {
            let _ = target.host.remove(d, false);
            break;
        }
        if !d
            .parent()
            .and_then(|p| p.file_name())
            .is_some_and(|n| n == "tty7")
        {
            break;
        }
        let _ = target.host.remove(d, false);
        dir = d.parent();
    }
    Ok(HookOutcome::Removed)
}

fn copilot_hooks_json(target: &HookTarget) -> Option<String> {
    let hook = |event: &str, timeout: u32| {
        serde_json::json!([{
            "type": "command",
            "bash": target.hook_command(HookAgent::Copilot, event),
            "timeoutSec": timeout,
        }])
    };
    let root = serde_json::json!({
        "version": 1,
        "hooks": {
            "sessionStart": hook("session-start", 5),
            "userPromptSubmitted": hook("prompt-submit", 5),
            "agentStop": hook("stop", 10),
            "sessionEnd": hook("session-end", 5),
            "notification": hook("notification", 5),
        }
    });
    serde_json::to_string_pretty(&root).ok()
}

fn grok_hooks_json(target: &HookTarget) -> Option<String> {
    let mut hooks = serde_json::Map::new();
    for (event, sentinel, matcher) in GROK_HOOK_EVENTS {
        let mut group = serde_json::json!({
            "hooks": [{
                "type": "command",
                "command": target.hook_command(HookAgent::Grok, sentinel),
                "timeout": GROK_HOOK_TIMEOUT_SECS,
            }]
        });
        if let Some(matcher) = matcher {
            group["matcher"] = serde_json::Value::String((*matcher).to_string());
        }
        hooks.insert((*event).to_string(), serde_json::json!([group]));
    }
    serde_json::to_string_pretty(&serde_json::json!({ "hooks": hooks })).ok()
}

/// Goose has no permission hook — `PreToolUse` fires on every call, approved or
/// not, so there is nothing here that could report a blocked turn. The four
/// events it does have still carry the pane from idle to working to done.
const GOOSE_HOOK_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session-start"),
    ("UserPromptSubmit", "prompt-submit"),
    ("PostToolUse", "tool-complete"),
    ("Stop", "stop"),
    ("SessionEnd", "session-end"),
];

fn goose_hooks_json(target: &HookTarget) -> Option<String> {
    let mut hooks = serde_json::Map::new();
    for (event, sentinel) in GOOSE_HOOK_EVENTS {
        hooks.insert(
            (*event).to_string(),
            serde_json::json!([{
                "hooks": [{
                    "type": "command",
                    "command": target.hook_command(HookAgent::Goose, sentinel),
                }]
            }]),
        );
    }
    serde_json::to_string_pretty(&serde_json::json!({ "hooks": hooks })).ok()
}

/// The OpenCode plugin bridge — one file that both plugin loaders accept.
///
/// OpenCode 1.x (since 1.3.4) takes a default export `{ id, server }`, and
/// OpenCode 2.x takes `{ id, setup }` (or `{ id, effect }`) and rejects
/// anything else with "Plugin must export a default definition with an id
/// and an effect or setup function" (#999). Each loader ignores the key the
/// other one reads, so a default export carrying all three loads on both.
/// The named `Tty7Presence` export is the same 1.x factory, for 1.x builds
/// older than 1.3.4 that call every export; newer loaders never look at it.
///
/// The two majors differ in more than the export: 2.x hands `setup` no Bun
/// `$` and no `event` hook — events come from `ctx.event.subscribe()`, with
/// their fields under `data` rather than `properties`, and permission prompts
/// arrive as `permission.asked`. Both feed one tracker, so the session-id,
/// subagent and busy/idle rules are written once.
///
/// The emitter is spawned directly (no shell): `sh` is not there on Windows,
/// and 2.x may run on Node rather than Bun.
fn opencode_plugin_js(target: &HookTarget) -> Option<String> {
    let exe = serde_json::to_string(&target.exe.display().to_string()).ok()?;
    Some(
        r#"// tty7 agent-hook opencode bridge — generated by tty7, do not edit.
// Bridges OpenCode plugin events onto `tty7 agent-hook opencode <event>`,
// which is inert outside tty7 (gated on the TTY7 env var).
// Loads on OpenCode 1.x (default `{ id, server }`) and 2.x (`{ id, setup }`).
import { spawn } from "node:child_process"

const EXE = __EXE__

// Spawned directly, not through a shell: there is no `sh` on Windows.
function run(event, sessionId) {
  return new Promise((resolve) => {
    try {
      const payload = sessionId ? JSON.stringify({ session_id: sessionId }) : ""
      const child = spawn(EXE, ["agent-hook", "opencode", event], {
        stdio: [payload ? "pipe" : "ignore", "ignore", "ignore"],
        windowsHide: true,
      })
      child.on("error", () => resolve())
      child.on("close", () => resolve())
      if (payload) {
        child.stdin.on("error", () => {})
        child.stdin.end(payload)
      }
    } catch {
      resolve()
    }
  })
}

// One pane's view of the event stream, shared by both plugin APIs.
function presence() {
  let sessionId = ""
  let announced = ""
  // A subagent runs in a child session on the *same* event stream, and its
  // status events are indistinguishable from the pane's own — only session
  // creation names a parent. Remember the children, so a task tool cannot
  // hand the pane the wrong session to resume, nor call the pane done when
  // only the subagent is.
  const children = new Set()
  // Every event carries the session id, so a pane that restarts can resume
  // the same session with `opencode --session`.
  const emit = (event) => run(event, sessionId)
  // The session id is only known once opencode creates the session; the
  // session-start report rides on the first event that names one, so a
  // restored pane can reattach to it.
  const capture = async (id) => {
    if (id && !children.has(id)) sessionId = id
    if (sessionId && sessionId !== announced) {
      announced = sessionId
      await emit("session-start")
    }
  }
  const ACTION = {
    "session.status.busy": "prompt-submit",
    "session.status.idle": "stop",
    "session.idle": "stop",
    "permission.asked": "permission-request",
    "permission.replied": "prompt-submit",
  }
  // `fields` is 1.x's `event.properties` or 2.x's `event.data`.
  const observe = async (type, fields) => {
    const info = fields.info
    // 1.x: `session.created`/`session.updated` carry the whole session.
    if (info?.id && info.parentID) children.add(info.id)
    // 2.x: `session.created` names the session and its parent directly.
    if (type === "session.created" && fields.sessionID && fields.parentID) children.add(fields.sessionID)
    if (fields.sessionID && children.has(fields.sessionID)) return
    await capture(fields.sessionID)
    const key = type === "session.status" ? `session.status.${fields.status?.type}` : type
    const action = ACTION[key]
    if (action) await emit(action)
  }
  return { emit, capture, observe }
}

// OpenCode 1.x: a factory returning hooks, run in the TUI's own process.
const server = async () => {
  if (!process.env["TTY7"]) return {}
  const pane = presence()
  return {
    dispose: async () => {
      await pane.emit("session-end")
    },
    "tool.execute.before": async (input) => {
      await pane.capture(input?.sessionID)
      await pane.emit("prompt-submit")
    },
    "permission.ask": async (input) => {
      await pane.capture(input?.sessionID)
      await pane.emit("permission-request")
    },
    event: async ({ event }) => {
      await pane.observe(event.type, event.properties ?? {})
    },
  }
}

// OpenCode 2.x: `setup` subscribes to the event stream and returns cleanup.
const setup = async (ctx) => {
  if (!process.env["TTY7"]) return
  // By default 2.x runs plugins in one background service shared by every
  // opencode on the machine: its sessions are not this pane's, and the
  // emitter it spawns has no way back to the pane's terminal. Only a server
  // the TUI started for itself (`--standalone`, or `opencode serve` run in
  // the pane) belongs to one pane.
  if (process.argv.includes("--service")) return
  if (typeof ctx?.event?.subscribe !== "function") return
  const pane = presence()
  const abort = new AbortController()
  // Not awaited: setup has to return for the plugin to finish loading.
  ;(async () => {
    try {
      for await (const event of ctx.event.subscribe({ signal: abort.signal })) {
        if (event?.type) await pane.observe(event.type, event.data ?? {})
      }
    } catch {}
  })()
  return async () => {
    abort.abort()
    await pane.emit("session-end")
  }
}

export const Tty7Presence = server

export default { id: "tty7", server, setup }
"#
        .replace("__EXE__", &exe),
    )
}

/// The Pi extension bridge, shared with Oh My Pi.
///
/// Oh My Pi is a fork of Pi and kept the extension contract intact — same
/// default-exported factory, same four lifecycle events, same
/// `ctx.sessionManager.getSessionId()`. Only the package it is imported from
/// and the slug the emitter is called with differ, so one template serves both
/// rather than two copies drifting apart.
fn pi_extension_ts(target: &HookTarget, agent: HookAgent) -> Option<String> {
    let (slug, package) = match agent {
        // Pi moved from `@mariozechner/` to `@earendil-works/`. Current Pi
        // resolves both names for extensions, and the import is type-only, so
        // it is erased before an older Pi that knows only the old name runs it.
        HookAgent::Pi => ("pi", "@earendil-works/pi-coding-agent"),
        HookAgent::OhMyPi => ("omp", "@oh-my-pi/pi-coding-agent"),
        HookAgent::PrimeAgent => ("prime-agent", "@earendil-works/pi-coding-agent"),
        _ => return None,
    };
    let exe = serde_json::to_string(&target.exe.display().to_string()).ok()?;
    Some(format!(
        r#"/* tty7 agent-hook {slug} bridge — generated by tty7, do not edit. */
import type {{ ExtensionAPI }} from "{package}";
import {{ spawnSync }} from "node:child_process";

const EXE = {exe};

/** The slice of Pi's handler context we read — structural, so this bridge does
 *  not depend on the context type staying exported. */
type SessionCtx = {{ sessionManager?: {{ getSessionId?(): string | undefined }} }};

function emit(event: string, ctx?: SessionCtx): void {{
  try {{
    let payload = "";
    try {{
      const id = ctx?.sessionManager?.getSessionId?.();
      if (id) payload = JSON.stringify({{ session_id: id }});
    }} catch {{}}
    const args = ["agent-hook", "{slug}", event];
    // Nothing to send → leave stdin closed rather than handing the emitter a
    // pipe it has to read to EOF.
    if (payload) {{
      spawnSync(EXE, args, {{ input: payload, stdio: ["pipe", "ignore", "ignore"] }});
    }} else {{
      spawnSync(EXE, args, {{ stdio: ["ignore", "ignore", "ignore"] }});
    }}
  }} catch {{}}
}}

export default function (pi: ExtensionAPI) {{
  if (!process.env["TTY7"]) return;
  // Extension load = the agent is running in this pane. No context here yet,
  // so the id rides on session_start instead.
  emit("session-start");
  // What the pane showed before a UI prompt put it on "waiting", so closing
  // the prompt can put it back.
  let turn = "session-start";
  // Whether this build says when a run is over for good. agent_end also ends
  // each attempt an automatic retry, a compaction or a queued message picks
  // up again, and reading that as "done" calls the pane finished while it
  // still works. Pi's agent_settled comes once the run is really over, and a
  // build that sends it shows so the first time it does. Nothing earlier
  // tells: on() returns nothing in Pi or Oh My Pi, and a build that takes the
  // name without ever sending it must still end its turns on agent_end.
  let settles = false;
  pi.on("agent_start", (_event, ctx) => emit((turn = "prompt-submit"), ctx));
  pi.on("agent_end", (_event, ctx) => {{
    if (!settles) emit((turn = "stop"), ctx);
  }});
  pi.on("session_shutdown", (_event, ctx) => emit("session-end", ctx));
  // Last, and guarded: the three above already worked, so a Pi build that
  // rejects this event name must not take them — or the whole extension —
  // down with it.
  try {{
    pi.on("session_start", (_event, ctx) => emit("session-start", ctx));
  }} catch {{}}
  // Pi-only: Oh My Pi may not expose the UI-prompt hooks, so each one is
  // guarded on its own — a fork that rejects the event name must not take the
  // rest of the bridge down with it. Without these the pane never reports
  // "waiting for you" while a dialog is open, and the event vocabulary already
  // carries question-asked / permission-request for exactly that.
  try {{
    pi.on("ui_prompt_start", (event, ctx) => {{
      emit(event.kind === "confirm" ? "permission-request" : "question-asked", ctx);
    }});
  }} catch {{}}
  // The dialog closed: restore what it interrupted. Not a blanket
  // prompt-submit — Pi also prompts while idle (/model, a command's select),
  // and that would leave a finished pane reading "working" with no turn to
  // ever end it.
  try {{
    pi.on("ui_prompt_end", (_event, ctx) => emit(turn, ctx));
  }} catch {{}}
  try {{
    pi.on("agent_settled" as any, (_event: unknown, ctx: SessionCtx) => {{
      settles = true;
      emit((turn = "stop"), ctx);
    }});
  }} catch {{}}
  // Oh My Pi asks before running a tool through events of its own rather
  // than Pi's UI-prompt pair, and announces its retries — which follow an
  // agent_end — where Pi does not.
  try {{
    pi.on("tool_approval_requested" as any, (_event: unknown, ctx: SessionCtx) =>
      emit("permission-request", ctx),
    );
    pi.on("tool_approval_resolved" as any, (_event: unknown, ctx: SessionCtx) => emit(turn, ctx));
    pi.on("auto_retry_start" as any, (_event: unknown, ctx: SessionCtx) =>
      emit((turn = "prompt-submit"), ctx),
    );
  }} catch {{}}
}}
"#
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hook whose pane closed under it gives up instead of waiting on the
    /// terminal's other end for good.
    #[cfg(unix)]
    #[test]
    fn a_terminal_with_its_other_end_gone_fails_the_write_at_once() {
        // Both ends are opened close-on-exec from the start: the other tests
        // spawn processes on threads of their own, and a child that inherited
        // the pane's end would keep it open after it is closed here, so the
        // write would go through.
        let flags = libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC;
        let master = unsafe { libc::posix_openpt(flags) };
        assert!(master >= 0);
        assert_eq!(unsafe { libc::grantpt(master) }, 0);
        assert_eq!(unsafe { libc::unlockpt(master) }, 0);
        let name = unsafe { std::ffi::CStr::from_ptr(libc::ptsname(master)) }
            .to_string_lossy()
            .into_owned();
        let path = std::ffi::CString::new(name.clone()).unwrap();
        let slave = unsafe { libc::open(path.as_ptr(), flags) };
        assert!(slave >= 0);
        // The agent still holds its end; the pane's is gone.
        unsafe { libc::close(master) };

        // A child another test forked a moment ago still holds a copy of the
        // pane's end until it gets to exec, and a write in that moment goes
        // through; one made once it has let go fails. None may wait.
        let mut wrote = Ok(true);
        for _ in 0..50 {
            let (tx, rx) = std::sync::mpsc::channel();
            let name = name.clone();
            std::thread::spawn(move || {
                let _ = tx.send(write_dev(std::path::Path::new(&name), b"x"));
            });
            wrote = rx.recv_timeout(std::time::Duration::from_secs(5));
            if wrote != Ok(true) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        unsafe { libc::close(slave) };
        assert_eq!(wrote, Ok(false));
    }

    /// The turn's reply names the model: a subagent's entry after it and
    /// Claude Code's own synthetic notices are not the conversation's, and
    /// the thinking entry before the words carries none.
    #[test]
    fn the_readout_takes_the_model_that_wrote_the_turns_reply() {
        let jsonl = [
            r#"{"type":"assistant","message":{"model":"claude-haiku-4-5","content":[{"type":"text","text":"Earlier."}]}}"#,
            r#"{"type":"user","promptId":"p2","message":{"content":"hi"}}"#,
            r#"{"type":"assistant","message":{"model":"claude-opus-5-5","content":[{"type":"thinking","thinking":""}]}}"#,
            r#"{"type":"assistant","message":{"model":"claude-opus-5-5","content":[{"type":"text","text":"Hi there!\n"}]}}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"model":"claude-haiku-4-5","content":[{"type":"text","text":"Hi there!"}]}}"#,
            r#"{"type":"assistant","message":{"model":"<synthetic>","content":[{"type":"text","text":"No response requested."}]}}"#,
            "not json",
        ]
        .join("\n");
        assert_eq!(
            reply_model_in(&jsonl, "Hi there!", Some("p2")).as_deref(),
            Some("claude-opus-5-5")
        );
        assert_eq!(
            reply_model_in(&jsonl, "Hi there!", None).as_deref(),
            Some("claude-opus-5-5")
        );
        assert_eq!(reply_model_in("", "Hi there!", Some("p2")), None);
    }

    /// Until the reply is written, the transcript's latest words are the
    /// previous turn's — possibly under another model, possibly the very
    /// same words — and say nothing.
    #[test]
    fn a_transcript_behind_the_turn_names_no_model() {
        let jsonl = [
            r#"{"type":"user","promptId":"p1","message":{"content":"say hi"}}"#,
            r#"{"type":"assistant","message":{"model":"claude-haiku-4-5","content":[{"type":"text","text":"Hi!"}]}}"#,
        ]
        .join("\n");
        assert_eq!(reply_model_in(&jsonl, "Hello.", Some("p1")), None);
        assert_eq!(reply_model_in(&jsonl, "Hi!", Some("p2")), None);
        let asked =
            jsonl + "\n" + r#"{"type":"user","promptId":"p2","message":{"content":"say hi"}}"#;
        assert_eq!(reply_model_in(&asked, "Hi!", Some("p2")), None);
    }

    #[test]
    fn the_readout_rides_the_hook_sequence() {
        let dir = std::env::temp_dir().join(format!("tty7-readout-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join("t.jsonl");
        std::fs::write(
            &transcript,
            r#"{"type":"assistant","message":{"model":"claude-opus-5-5","content":[{"type":"text","text":"Done."}]}}"#,
        )
        .unwrap();
        let stdin = |extra: serde_json::Value| {
            let mut payload = serde_json::json!({
                "session_id": "s",
                "permission_mode": "plan",
                "transcript_path": transcript,
            });
            payload
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            payload.to_string()
        };
        let readout = |event: &str, stdin: &str| {
            let seq = build_hook_sequence("claude", event, stdin);
            crate::core::cli_agent::parse_agent_event(
                seq.strip_prefix(b"\x1b]")
                    .unwrap()
                    .strip_suffix(b"\x07")
                    .unwrap(),
            )
            .unwrap()
            .readout
        };
        let stop = readout(
            "stop",
            &stdin(serde_json::json!({
                "last_assistant_message": "Done.",
                "effort": { "level": "xhigh" },
            })),
        );
        let submit = readout("prompt-submit", &stdin(serde_json::json!({})));
        let no_effort = readout(
            "stop",
            &stdin(serde_json::json!({ "last_assistant_message": "Done." })),
        );
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(stop.permission_mode.as_deref(), Some("plan"));
        assert_eq!(stop.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(
            stop.effort.as_deref(),
            Some("xhigh"),
            "the level Claude reports is the one it runs at"
        );
        assert_eq!(
            (submit.model, submit.effort),
            (None, None),
            "before its reply a turn says nothing of the model it runs on"
        );
        assert_eq!(
            no_effort.effort.as_deref(),
            Some(""),
            "a turn that ends without a level ran on a model that takes none"
        );
    }

    #[test]
    fn a_model_the_catalog_lists_without_effort_levels_takes_none() {
        let catalog = serde_json::json!({
            "version": 2,
            "catalog": { "config": { "models": [
                {
                    "id": "claude-opus-5-5",
                    "thinking": {
                        "type": "effort",
                        "effort_options": [{ "id": "low" }, { "id": "high" }],
                    },
                },
                { "id": "claude-haiku-4-5-20251001", "thinking": { "type": "none" } },
            ] } },
        });
        let catalogs = [catalog];
        assert!(catalog_says_no_effort(
            &catalogs,
            "claude-haiku-4-5-20251001"
        ));
        assert!(!catalog_says_no_effort(&catalogs, "claude-opus-5-5"));
        assert!(!catalog_says_no_effort(&catalogs, "claude-opus-5-5[1m]"));
        assert!(
            !catalog_says_no_effort(&catalogs, "claude-new-model"),
            "a model the catalog does not know may take a level"
        );
        assert!(!catalog_says_no_effort(&[], "claude-haiku-4-5-20251001"));
    }

    #[test]
    fn an_effort_set_for_the_model_wins_over_the_general_one() {
        let settings = serde_json::json!({
            "effortLevel": "high",
            "modelSettings": { "claude-opus-5-5": { "effortLevel": "medium" } },
        });
        assert_eq!(
            configured_effort(&settings, Some("claude-opus-5-5")).as_deref(),
            Some("medium")
        );
        assert_eq!(
            configured_effort(&settings, Some("claude-opus-5-5[1m]")).as_deref(),
            Some("medium")
        );
        assert_eq!(
            configured_effort(&settings, Some("claude-sonnet-5-5")).as_deref(),
            Some("high")
        );
        assert_eq!(configured_effort(&settings, None).as_deref(), Some("high"));
        assert_eq!(configured_effort(&serde_json::json!({}), None), None);
    }

    #[test]
    fn other_agents_carry_no_readout() {
        let stdin = r#"{"session_id":"s","permission_mode":"plan"}"#;
        let seq = build_hook_sequence("codex", "stop", stdin);
        let ev = crate::core::cli_agent::parse_agent_event(
            seq.strip_prefix(b"\x1b]")
                .unwrap()
                .strip_suffix(b"\x07")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(ev.readout, Default::default());
    }

    #[test]
    fn codex_readout_reads_direct_payload_model_and_effort() {
        let mut body = serde_json::json!({ "v": 1, "agent": "codex", "event": "prompt-submit" });
        let payload = serde_json::json!({
            "model": "gpt-5.4",
            "reasoning_effort": "high",
            "permission_mode": "plan",
        });
        codex_readout_with_home("prompt-submit", &payload, None, &mut body);
        assert_eq!(body.get("model").and_then(|v| v.as_str()), Some("gpt-5.4"));
        assert_eq!(body.get("effort").and_then(|v| v.as_str()), Some("high"));
        assert!(body.get("permission_mode").is_none());

        let mut body_obj = serde_json::json!({ "v": 1, "agent": "codex", "event": "stop" });
        let payload_obj = serde_json::json!({
            "model": "gpt-5.4",
            "effort": { "level": "xhigh" },
        });
        codex_readout_with_home("stop", &payload_obj, None, &mut body_obj);
        assert_eq!(
            body_obj.get("effort").and_then(|v| v.as_str()),
            Some("xhigh")
        );
    }

    #[test]
    fn codex_readout_uses_latest_rollout_turn_context() {
        let dir = tempfile::tempdir().unwrap();
        let rollout_dir = dir.path().join("sessions/2026/12/01");
        std::fs::create_dir_all(&rollout_dir).unwrap();
        let rollout = rollout_dir.join("rollout-2026-12-01T10-00-00-abc-123.jsonl");
        std::fs::write(
            &rollout,
            concat!(
                r#"{"type":"turn_context","payload":{"model":"gpt-5.1","effort":"low"}}"#,
                "\n",
                r#"{"type":"turn_context","payload":{"model":"gpt-5.4","collaboration_mode":{"settings":{"reasoning_effort":"xhigh"}}}}"#,
                "\n",
            ),
        )
        .unwrap();
        let mut body = serde_json::json!({
            "v": 1,
            "agent": "codex",
            "event": "stop",
            "session_id": "abc-123",
        });
        codex_readout_with_home("stop", &serde_json::json!({}), Some(dir.path()), &mut body);
        assert_eq!(body.get("model").and_then(|v| v.as_str()), Some("gpt-5.4"));
        assert_eq!(body.get("effort").and_then(|v| v.as_str()), Some("xhigh"));
    }

    #[test]
    fn codex_readout_falls_back_to_top_level_config_only_on_session_start() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            r#"
# top-level defaults
model = "gpt-5.4" # inline comment
model_reasoning_effort = 'high'

[profiles.fast]
model = "gpt-5.1-mini"
model_reasoning_effort = "low"
"#,
        )
        .unwrap();

        let mut start_body = serde_json::json!({
            "v": 1,
            "agent": "codex",
            "event": "session-start",
            "session_id": "missing-rollout",
        });
        codex_readout_with_home(
            "session-start",
            &serde_json::json!({}),
            Some(dir.path()),
            &mut start_body,
        );
        assert_eq!(
            start_body.get("model").and_then(|v| v.as_str()),
            Some("gpt-5.4")
        );
        assert_eq!(
            start_body.get("effort").and_then(|v| v.as_str()),
            Some("high")
        );

        let mut stop_body = serde_json::json!({
            "v": 1,
            "agent": "codex",
            "event": "stop",
            "session_id": "missing-rollout",
        });
        codex_readout_with_home(
            "stop",
            &serde_json::json!({}),
            Some(dir.path()),
            &mut stop_body,
        );
        assert!(stop_body.get("model").is_none());
        assert!(stop_body.get("effort").is_none());
    }

    #[test]
    fn codex_config_ignores_keys_after_section_header() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            r#"
[profiles.foo]
model = "gpt-5.1-mini"
model_reasoning_effort = "low"
"#,
        )
        .unwrap();
        assert_eq!(
            read_codex_config_defaults(&dir.path().join("config.toml")),
            None
        );
    }

    #[test]
    fn codex_context_usage_extracts_token_count_and_stops_at_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let rollout_dir = dir.path().join("sessions/2026/12/02");
        std::fs::create_dir_all(&rollout_dir).unwrap();
        let rollout = rollout_dir.join("rollout-2026-12-02T10-00-00-ctx-1.jsonl");
        std::fs::write(
            &rollout,
            concat!(
                r#"{"type":"turn_context","payload":{"model":"gpt-5.4","effort":"high"}}"#,
                "\n",
                // Null info rate-limit update must not hide earlier token_count.
                r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":380000,"cached_input_tokens":200000,"output_tokens":5000,"total_tokens":385000},"model_context_window":475000}}}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":{}}}"#,
                "\n",
            ),
        )
        .unwrap();

        let mut body = serde_json::json!({
            "v": 1,
            "agent": "codex",
            "event": "stop",
            "session_id": "ctx-1",
        });
        codex_readout_with_home("stop", &serde_json::json!({}), Some(dir.path()), &mut body);
        assert_eq!(
            body.get("context_used_tokens").and_then(|v| v.as_u64()),
            Some(385_000)
        );
        assert_eq!(
            body.get("context_window_tokens").and_then(|v| v.as_u64()),
            Some(475_000)
        );

        // Fallback when total_tokens is absent: input_tokens + output_tokens (never add cached_input_tokens).
        let fallback_tail = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100000,"cached_input_tokens":80000,"output_tokens":5000},"model_context_window":200000}}}"#;
        assert_eq!(
            codex_latest_context_usage(fallback_tail),
            Some((105_000, 200_000))
        );

        // Compaction marker blocks reading pre-compaction token_count.
        let compacted_tail = concat!(
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":190000},"model_context_window":200000}}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"context_compacted"}}"#,
            "\n",
        );
        assert_eq!(codex_latest_context_usage(compacted_tail), None);

        // `session-start` with source=clear/startup ignores old rollout counts.
        let mut clear_body = serde_json::json!({
            "v": 1,
            "agent": "codex",
            "event": "session-start",
            "session_id": "ctx-1",
        });
        codex_readout_with_home(
            "session-start",
            &serde_json::json!({"source": "clear"}),
            Some(dir.path()),
            &mut clear_body,
        );
        assert!(clear_body.get("context_used_tokens").is_none());
    }

    #[test]
    fn claude_context_usage_extracts_tokens_and_resolves_window() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("claude.jsonl");
        std::fs::write(
            &transcript,
            concat!(
                r#"{"type":"user","promptId":"p1","message":{"content":"go"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"model":"claude-opus-4-6","usage":{"input_tokens":1200,"cache_creation_input_tokens":800,"cache_read_input_tokens":160000,"output_tokens":400},"content":[{"type":"text","text":"All set."}]}}"#,
                "\n",
                r#"{"type":"assistant","isSidechain":true,"message":{"model":"claude-haiku-4-5","usage":{"input_tokens":999999},"content":[{"type":"text","text":"Side"}]}}"#,
                "\n",
                r#"{"type":"assistant","message":{"model":"<synthetic>","usage":{"input_tokens":999999},"content":[{"type":"text","text":"Synthetic"}]}}"#,
                "\n",
            ),
        )
        .unwrap();

        // Keep this test independent of the user's settings, cached model
        // catalogs and environment, without changing process-wide variables.
        let readout = |event: &str, payload: serde_json::Value| {
            let mut body = serde_json::json!({"agent": "claude", "event": event});
            claude_readout_with_sources(
                event,
                &payload,
                &mut body,
                Vec::new,
                || serde_json::json!({}),
                |_| None,
            );
            crate::core::cli_agent::parse_agent_event_body(body.to_string().as_bytes()).unwrap()
        };
        let stop_ev = readout(
            "stop",
            serde_json::json!({
                "session_id": "c-1",
                "transcript_path": transcript,
                "last_assistant_message": "All set.",
                "prompt_id": "p1",
            }),
        );
        assert_eq!(stop_ev.readout.context_used_tokens, Some(162_000));
        assert_eq!(stop_ev.readout.context_window_tokens, Some(200_000));
        assert_eq!(stop_ev.readout.context_usage_percent(), Some(81));

        // tool-complete reads usage without leaking model onto pre-reply readout.
        let tool_ev = readout(
            "tool-complete",
            serde_json::json!({
                "session_id": "c-1",
                "transcript_path": transcript,
            }),
        );
        assert_eq!(tool_ev.readout.model, None);
        assert_eq!(tool_ev.readout.context_used_tokens, Some(162_000));
        assert_eq!(tool_ev.readout.context_window_tokens, Some(200_000));

        // Compact boundary stops scanning past compaction.
        let compacted = concat!(
            r#"{"type":"assistant","message":{"model":"claude-opus-4-6","usage":{"input_tokens":180000},"content":[{"type":"text","text":"Old"}]}}"#,
            "\n",
            r#"{"type":"system","subtype":"compact_boundary"}"#,
            "\n",
        );
        assert_eq!(claude_latest_transcript_usage(compacted), None);

        // Window resolution: [1m], catalog entry, >200k upgrade, and unknown custom model guard.
        let catalog = vec![serde_json::json!({
            "catalog": { "config": { "models": [
                { "id": "custom-catalog-model", "max_input_tokens": 500_000 }
            ] } }
        })];
        assert_eq!(
            claude_context_window(&[], &["claude-opus-4-6[1m]"], 10_000),
            Some(1_000_000)
        );
        assert_eq!(
            claude_context_window(&catalog, &["custom-catalog-model"], 10_000),
            Some(500_000)
        );
        assert_eq!(
            claude_context_window(&[], &["claude-sonnet-4-6"], 250_000),
            Some(1_000_000)
        );
        assert_eq!(
            claude_context_window(&[], &["claude-haiku-4-5"], 210_000),
            Some(200_000)
        );
        assert_eq!(
            claude_context_window(&[], &["my-local-proxy-model"], 10_000),
            None
        );
    }

    #[test]
    fn claude_context_window_does_not_take_1m_from_another_model() {
        assert_eq!(
            claude_context_window(&[], &["claude-haiku-4-5", "claude-opus-4-6[1m]"], 10_000),
            Some(200_000),
        );
        assert_eq!(
            claude_context_window(
                &[],
                &["my-local-proxy-model", "claude-opus-4-6[1m]"],
                10_000,
            ),
            None,
        );
        assert_eq!(
            claude_context_window(&[], &["claude-opus-4-6", "claude-opus-4-6[1m]"], 10_000),
            Some(1_000_000),
        );
    }

    /// The exhaustive match keeps every detected agent mapped; this keeps the
    /// other direction honest, so a hooked agent cannot become unreachable
    /// from detection and silently stop being diagnosed.
    #[test]
    fn every_hooked_agent_is_reachable_from_detection() {
        for hooked in HookAgent::ALL {
            assert!(
                CLIAgent::ALL
                    .into_iter()
                    .any(|detected| HookAgent::of_detected(detected) == Some(hooked)),
                "{hooked:?} has hooks but no detected agent maps to it"
            );
        }
    }

    #[test]
    fn every_tty7_daemon_host_takes_the_console_fast_path() {
        for name in [
            "tty7-app.exe",
            "tty7-server.exe",
            "tty7.exe",
            "/Applications/tty7.app/Contents/MacOS/tty7-server",
            "/home/me/.local/share/tty7/bin/tty7-server-c3p4",
        ] {
            assert!(is_tty7_host_exe(name), "{name} hosts tty7 shells");
        }
        for name in [
            "explorer.exe",
            "cmd.exe",
            "wt.exe",
            "tty7-server-cxpy",
            "tty7-server-c3p4.bak",
        ] {
            assert!(!is_tty7_host_exe(name), "{name} is not a tty7 host process");
        }
    }

    #[test]
    fn hook_ancestor_preserves_spaces_in_executable_paths() {
        assert_eq!(
            parse_hook_ancestor("  42 /Applications/My Apps/tty7.app/Contents/MacOS/tty7-app\n"),
            Some((42, "/Applications/My Apps/tty7.app/Contents/MacOS/tty7-app"))
        );
        assert_eq!(
            parse_hook_ancestor("7 /opt/Node Runtime/bin/node"),
            Some((7, "/opt/Node Runtime/bin/node"))
        );
        for invalid in ["", "42", "42   ", "bad /bin/node"] {
            assert_eq!(parse_hook_ancestor(invalid), None);
        }
    }

    #[test]
    fn hook_sequence_round_trips_through_the_daemon_parser() {
        use crate::core::cli_agent::{AgentEventKind, CLIAgent, parse_agent_event};

        let seq = build_hook_sequence(
            "claude",
            "notification",
            r#"{"session_id":"abc-123","message":"Claude needs your permission","cwd":"/w"}"#,
        );
        let payload = &seq[2..seq.len() - 1];
        let ev = parse_agent_event(payload).expect("daemon parses the emitted event");
        assert_eq!(ev.agent, Some(CLIAgent::Claude));
        assert_eq!(ev.kind, AgentEventKind::Notification);
        assert_eq!(ev.session_id.as_deref(), Some("abc-123"));
        assert!(ev.message.as_deref().unwrap().contains("permission"));
        assert_eq!(ev.cwd.as_deref(), Some(std::path::Path::new("/w")));

        let seq = build_hook_sequence("claude", "stop", "not json at all");
        let ev = parse_agent_event(&seq[2..seq.len() - 1]).expect("bare event still parses");
        assert_eq!(ev.kind, AgentEventKind::Stop);
        assert_eq!(ev.session_id, None);

        let seq = build_hook_sequence(
            "grok",
            "session-start",
            r#"{"hookEventName":"session_start","sessionId":"g-42","cwd":"/w"}"#,
        );
        let ev = parse_agent_event(&seq[2..seq.len() - 1]).expect("daemon parses the grok event");
        assert_eq!(ev.agent, Some(CLIAgent::Grok));
        assert_eq!(ev.session_id.as_deref(), Some("g-42"));
        assert_eq!(ev.cwd.as_deref(), Some(std::path::Path::new("/w")));
    }

    /// Parses a built sequence back the way the terminal's scanner does.
    fn round_trip(
        agent: &str,
        event: &str,
        stdin_json: &str,
    ) -> crate::core::cli_agent::AgentEvent {
        let seq = build_hook_sequence(agent, event, stdin_json);
        crate::core::cli_agent::parse_agent_event(&seq[2..seq.len() - 1]).expect("parses")
    }

    /// A subagent works in its own worktree; its events must not move the
    /// pane off the main session's directory.
    #[test]
    fn a_subagents_cwd_does_not_ride_along() {
        let main = round_trip(
            "claude",
            "tool-complete",
            r#"{"session_id":"s-1","cwd":"/repo"}"#,
        );
        assert_eq!(main.cwd.as_deref(), Some(std::path::Path::new("/repo")));
        let sub = round_trip(
            "claude",
            "tool-complete",
            r#"{"session_id":"s-1","agent_id":"a1","agent_type":"general-purpose","cwd":"/repo/.claude/worktrees/a"}"#,
        );
        assert_eq!(sub.cwd, None);
        assert_eq!(sub.session_id.as_deref(), Some("s-1"));
    }

    /// What the user typed never rides along: nothing downstream reads it,
    /// and a pasted prompt made the sequence long enough for the agent's own
    /// output to land in the middle of it.
    #[test]
    fn a_submitted_prompt_stays_out_of_the_sequence() {
        let prompt = "x".repeat(64 * 1024);
        let seq = build_hook_sequence(
            "claude",
            "prompt-submit",
            &serde_json::json!({ "prompt": prompt, "session_id": "s-1" }).to_string(),
        );
        assert!(!String::from_utf8_lossy(&seq).contains("xxxx"));
        assert!(seq.len() < 200, "{} bytes", seq.len());
        let ev = round_trip(
            "claude",
            "prompt-submit",
            r#"{"prompt":"hi","session_id":"s-1"}"#,
        );
        assert_eq!(
            ev.kind,
            crate::core::cli_agent::AgentEventKind::PromptSubmit
        );
        assert_eq!(ev.message, None, "a prompt is not a message");
    }

    #[test]
    fn a_long_message_is_cut_on_a_character_boundary() {
        let ev = round_trip(
            "gemini",
            "permission-request",
            &serde_json::json!({ "message": "允许".repeat(1000) }).to_string(),
        );
        assert_eq!(ev.message.map(|m| m.chars().count()), Some(MESSAGE_MAX));
        assert_eq!(clip_chars("short", MESSAGE_MAX), "short");
    }

    #[test]
    fn grok_run_hooks_are_relabeled_to_grok() {
        assert_eq!(effective_agent("claude", true), "grok");
        assert_eq!(effective_agent("grok", true), "grok");
        assert_eq!(effective_agent("claude", false), "claude");
        assert_eq!(effective_agent("grok", false), "grok");
    }

    #[test]
    fn codex_hook_runs_without_the_app_servers_terminal_environment() {
        assert!(hook_runner_enabled("codex", false, false));
        assert_eq!(hook_report_pane("codex", None), Some(0));
        assert_eq!(hook_report_pane("codex", Some("invalid")), Some(0));
        assert_eq!(hook_report_pane("codex", Some(" 738 ")), Some(738));
        assert_eq!(hook_report_pane("claude", None), None);
        assert_eq!(hook_report_pane("claude", Some("invalid")), None);
        assert_eq!(hook_report_pane("claude", Some("738")), Some(738));
        assert!(!hook_runner_enabled("claude", false, false));
        assert!(!hook_runner_enabled("minimax-code", false, false));
    }

    #[test]
    fn minimax_hook_runner_requires_tty7_ownership_without_the_environment_marker() {
        assert!(hook_runner_enabled("minimax-code", true, false));
        assert!(hook_runner_enabled("minimax-code", false, true));
        assert!(!hook_runner_enabled("minimax-code", false, false));
        assert!(hook_runner_enabled("claude", true, false));
        assert!(!hook_runner_enabled("claude", false, true));
    }

    #[test]
    fn tool_start_recognizes_questions_and_ignores_unidentified_tools() {
        for (agent, tool) in [
            ("claude", "AskUserQuestion"),
            ("codex", "request_user_input"),
        ] {
            let input = format!(r#"{{"tool_name":"{tool}","tool_input":{{}}}}"#);
            assert_eq!(
                effective_event(agent, "tool-start", &input),
                Some("question-asked"),
                "{agent} {tool}"
            );
        }
        for input in [
            r#"{"tool_name":"Bash"}"#,
            r#"{"tool_name":"shell"}"#,
            "{}",
            "not json",
        ] {
            assert_eq!(
                effective_event("claude", "tool-start", input),
                None,
                "{input}"
            );
        }
    }

    #[test]
    fn claude_stops_with_background_work_do_not_finish_the_session() {
        use crate::core::cli_agent::{AgentSessionState, AgentStatus};

        let mut state = AgentSessionState::default();
        state.apply_event(&round_trip("claude", "prompt-submit", "{}"));
        let busy = r#"{"background_tasks":[{"id":"b1","type":"local_bash"}],"model":"opus"}"#;
        state.apply_event(&round_trip("claude", "stop", busy));
        assert_eq!(state.status, AgentStatus::Working);
        assert_eq!(state.turns, 0);
        assert_eq!(state.readout.model.as_deref(), Some("opus"));
        state.apply_event(&round_trip("claude", "stop", r#"{"background_tasks":[]}"#));
        assert_eq!(state.status, AgentStatus::Done);
        assert_eq!(state.turns, 1);

        for (agent, input) in [
            ("codex", busy),
            ("claude", "{}"),
            ("claude", r#"{"background_tasks":false}"#),
            ("claude", r#"{"session_crons":[{}]}"#),
        ] {
            state.apply_event(&round_trip(agent, "prompt-submit", "{}"));
            state.apply_event(&round_trip(agent, "stop", input));
            assert_eq!(state.status, AgentStatus::Done);
        }
    }

    #[test]
    fn a_new_claude_tool_after_stop_resumes_only_its_own_session() {
        use crate::core::cli_agent::{AgentSessionState, AgentStatus};

        let mut state = AgentSessionState::default();
        let tool = r#"{"session_id":"s","tool_name":"Bash"}"#;
        state.apply_event(&round_trip(
            "claude",
            "stop",
            r#"{"session_id":"s","message":"done"}"#,
        ));
        state.apply_event(&round_trip("claude", "tool-complete", tool));
        assert_eq!(state.status, AgentStatus::Done, "late completion");
        assert_eq!(effective_event("codex", "tool-start", tool), None);
        let sub = r#"{"session_id":"s","tool_name":"Bash","agent_id":"child"}"#;
        assert_eq!(effective_event("claude", "tool-start", sub), None);

        let start = |input| {
            let event = effective_event("claude", "tool-start", input).unwrap();
            round_trip("claude", event, input)
        };
        let done = state.clone();
        state.apply_event(&start(r#"{"session_id":"old","tool_name":"Bash"}"#));
        assert_eq!(state, done);
        state.apply_event(&start(tool));
        assert_eq!(state.status, AgentStatus::Working);
        assert_eq!(state.message, None);
        assert_eq!(state.turns, 1);
        assert_eq!(state.activity, 1);
        state.apply_event(&round_trip("claude", "permission-request", tool));
        let waiting = state.clone();
        state.apply_event(&start(tool));
        assert_eq!(state, waiting);
    }

    /// What the agent asks rides the event from the hook's stdin to the
    /// daemon, for the question tools and permission dialogs alike.
    #[test]
    fn the_hook_reports_what_the_agent_asks() {
        use crate::core::cli_agent::{AgentEventKind, AgentPromptKind};

        let ask = serde_json::json!({
            "session_id": "s-1",
            "hook_event_name": "PreToolUse",
            "tool_name": "AskUserQuestion",
            "tool_use_id": "toolu_1",
            "tool_input": {"questions": [{
                "question": "Which one?", "header": "Pick", "multiSelect": false,
                "options": [{"label": "A", "description": "first"}, {"label": "B", "description": "second"}]
            }]},
        })
        .to_string();
        let event = effective_event("claude", "tool-start", &ask).unwrap();
        let ev = round_trip("claude", event, &ask);
        assert_eq!(ev.kind, AgentEventKind::QuestionAsked);
        let prompt = ev.prompt.expect("a prompt");
        assert_eq!(prompt.id, "toolu_1");
        assert!(
            matches!(prompt.kind, AgentPromptKind::Question { ref questions } if questions[0].options.len() == 2)
        );

        let bash = serde_json::json!({
            "session_id": "c-1", "turn_id": "t-1", "hook_event_name": "PermissionRequest",
            "tool_name": "Bash", "tool_input": {"command": "cargo test"},
        })
        .to_string();
        let ev = round_trip("codex", "permission-request", &bash);
        let prompt = ev.prompt.expect("a prompt");
        assert!(prompt.id.starts_with("tty7-"), "{}", prompt.id);
        assert!(
            matches!(prompt.kind, AgentPromptKind::Permission { ref summary, .. } if summary == "cargo test")
        );

        // Events that open nothing carry nothing, whatever the payload holds.
        assert_eq!(round_trip("claude", "tool-complete", &ask).prompt, None);
        assert_eq!(round_trip("claude", "stop", &ask).prompt, None);
    }

    /// A prompt too big for the tty is left off the sequence there, and the
    /// status still goes through; the daemon's socket takes it whole.
    #[test]
    fn the_tty_fallback_drops_a_prompt_too_big_for_it() {
        let options: Vec<_> = (0..10)
            .map(|i| serde_json::json!({"label": format!("option {i}"), "description": "d".repeat(300)}))
            .collect();
        let questions: Vec<_> = (0..4)
            .map(|_| serde_json::json!({"question": "q".repeat(400), "options": options}))
            .collect();
        let ask = serde_json::json!({
            "tool_name": "AskUserQuestion",
            "tool_input": {"questions": questions},
        })
        .to_string();
        let body = build_hook_body("claude", "question-asked", &ask);
        assert!(body.len() > TTY_BODY_MAX);
        let ev = crate::core::cli_agent::parse_agent_event_body(body.as_bytes()).unwrap();
        assert!(ev.prompt.is_some(), "the socket carries all of it");

        let tty = tty_body(&body);
        assert!(tty.len() <= TTY_BODY_MAX);
        let ev = crate::core::cli_agent::parse_agent_event(
            &hook_sequence(&tty)[2..hook_sequence(&tty).len() - 1],
        )
        .unwrap();
        assert_eq!(
            ev.kind,
            crate::core::cli_agent::AgentEventKind::QuestionAsked
        );
        assert_eq!(ev.prompt, None);

        let small = build_hook_body(
            "claude",
            "permission-request",
            r#"{"tool_name":"Bash","tool_input":{"command":"ls"}}"#,
        );
        assert_eq!(tty_body(&small), small, "a prompt that fits stays");
    }

    #[test]
    fn claude_and_codex_report_permission_prompts_first_hand() {
        for events in [CLAUDE_HOOK_EVENTS, CODEX_HOOK_EVENTS] {
            for (hook, sentinel) in [
                ("PermissionRequest", "permission-request"),
                ("PreToolUse", "tool-start"),
                ("PostToolUse", "tool-complete"),
            ] {
                assert!(events.contains(&(hook, sentinel)), "{hook}");
            }
        }
    }

    #[test]
    fn claude_failed_tool_releases_the_wait() {
        use crate::core::cli_agent::{AgentSessionState, AgentStatus};

        let event = CLAUDE_HOOK_EVENTS
            .iter()
            .find(|(name, _)| *name == "PostToolUseFailure")
            .expect("failed approved tools must report their result")
            .1;
        let payload = r#"{"session_id":"s","tool_name":"Bash","tool_input":{"command":"false"}}"#;
        let mut state = AgentSessionState::default();
        state.apply_event(&round_trip("claude", "permission-request", payload));
        assert_eq!(state.status, AgentStatus::Waiting);
        assert!(state.prompt.is_some());
        state.apply_event(&round_trip("claude", event, payload));
        assert_eq!(state.status, AgentStatus::Working);
        assert!(state.prompt.is_none());
        assert_eq!(state.activity, 1);
    }

    #[test]
    fn every_installed_event_parses_as_a_sentinel_kind() {
        use crate::core::cli_agent::parse_agent_event;

        let mut events: Vec<&str> = CLAUDE_HOOK_EVENTS
            .iter()
            .chain(CODEX_HOOK_EVENTS)
            .chain(TRAE_CODE_HOOK_EVENTS)
            .chain(GEMINI_HOOK_EVENTS)
            .chain(DROID_HOOK_EVENTS)
            .chain(QODER_HOOK_EVENTS)
            .chain(QWEN_HOOK_EVENTS)
            .chain(GOOSE_HOOK_EVENTS)
            .chain(KIMI_HOOK_EVENTS)
            .chain(CRUSH_HOOK_EVENTS)
            .chain(COMMANDCODE_HOOK_EVENTS)
            .chain(MINIMAX_HOOK_EVENTS)
            .chain(CODEBUDDY_HOOK_EVENTS)
            .chain(CURSOR_HOOK_EVENTS)
            .map(|(_, e)| *e)
            .chain(GROK_HOOK_EVENTS.iter().map(|(_, e, _)| *e))
            .collect();
        events.extend([
            "background-work",
            "prompt-submit",
            "permission-request",
            "stop",
            "session-end",
            "session-start",
        ]);
        for event in events {
            let seq = build_hook_sequence("codex", event, "{}");
            let ev = parse_agent_event(&seq[2..seq.len() - 1])
                .unwrap_or_else(|| panic!("event {event:?} must parse"));
            let kind_json = serde_json::to_value(ev.kind).unwrap();
            assert_eq!(kind_json, serde_json::Value::String(event.to_string()));
        }
    }

    #[test]
    fn command_code_uses_pre_tool_as_its_turn_start() {
        assert_eq!(
            COMMANDCODE_HOOK_EVENTS,
            [
                ("SessionStart", "session-start"),
                ("PreToolUse", "prompt-submit"),
                ("PostToolUse", "tool-complete"),
                ("Stop", "stop"),
            ]
        );
    }

    #[test]
    fn a_remote_hook_names_the_server_its_own_installer_placed() {
        let host = FakeRemote::shared();
        let dialect = crate::daemon::install::RemoteProtocol::of_this_build();
        let name = crate::daemon::install::asset::binary_name(dialect.control, dialect.protocol);

        let unix = HookTarget::remote(&*host, PathBuf::from("/home/me"));
        assert_eq!(
            unix.exe,
            PathBuf::from(format!("/home/me/.local/share/tty7/bin/{name}"))
        );

        let windows = HookTarget::remote(&*host, PathBuf::from(r"C:\Users\me"));
        assert_eq!(
            windows.exe,
            PathBuf::from(format!(r"C:\Users\me\AppData\Local\tty7\bin\{name}.exe"))
        );
    }

    #[test]
    fn the_new_hook_agents_target_the_paths_their_clis_read() {
        let host = FakeRemote::shared();
        let t = HookTarget::remote(&*host, PathBuf::from("/home/me"));

        for (agent, want) in [
            (HookAgent::Gemini, "/home/me/.gemini/settings.json"),
            (HookAgent::Droid, "/home/me/.factory/settings.json"),
            (HookAgent::Qwen, "/home/me/.qwen/settings.json"),
            (HookAgent::TraeCode, "/home/me/.trae/cli/hooks.json"),
            (
                HookAgent::Goose,
                "/home/me/.agents/plugins/tty7/hooks/hooks.json",
            ),
            (HookAgent::Kimi, "/home/me/.kimi-code/config.toml"),
            (HookAgent::QoderCLI, "/home/me/.qoder/settings.json"),
            (HookAgent::QoderCLICn, "/home/me/.qoder-cn/settings.json"),
            (HookAgent::Crush, "/home/me/.config/crush/crush.json"),
            (
                HookAgent::CommandCode,
                "/home/me/.commandcode/settings.json",
            ),
            (
                HookAgent::MiniMaxCode,
                "/home/me/.minimax/plugins/tty7-agent-hooks/.minimax-plugin/plugin.json",
            ),
            (HookAgent::CodeBuddy, "/home/me/.codebuddy/settings.json"),
            (HookAgent::Cursor, "/home/me/.cursor/hooks.json"),
            (HookAgent::Empryo, "/home/me/.empryo/hooks.json"),
            (HookAgent::Jcode, "/home/me/.jcode/config.toml"),
            (
                HookAgent::PrimeAgent,
                "/home/me/.prime/agent/extensions/tty7/index.ts",
            ),
        ] {
            assert_eq!(
                agent.target_path(&t),
                PathBuf::from(want),
                "{} writes somewhere its CLI does not read",
                agent.slug()
            );
        }

        let dir = std::env::temp_dir().join(format!("tty7-new-hooks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let real = HookTarget::remote(&*host, dir.clone());

        for agent in [
            HookAgent::Gemini,
            HookAgent::Droid,
            HookAgent::Qwen,
            HookAgent::Goose,
            HookAgent::Kimi,
            HookAgent::QoderCLI,
            HookAgent::QoderCLICn,
            HookAgent::Crush,
            HookAgent::CommandCode,
            HookAgent::CodeBuddy,
            HookAgent::Cursor,
        ] {
            assert_eq!(hooks_state(&real, agent), HooksState::NotInstalled);
            install_hooks(&real, agent).unwrap_or_else(|e| panic!("{}: {e}", agent.slug()));
            assert_eq!(
                hooks_state(&real, agent),
                HooksState::Installed,
                "{} does not read back what it wrote",
                agent.slug()
            );
            let written = std::fs::read_to_string(agent.target_path(&real)).unwrap();
            assert!(
                written.contains(&format!("agent-hook {}", agent.slug())),
                "{} wrote a config without its own emitter",
                agent.slug()
            );
            uninstall_hooks(&real, agent).unwrap_or_else(|e| panic!("{}: {e}", agent.slug()));
            assert_eq!(hooks_state(&real, agent), HooksState::NotInstalled);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn minimax_data_dir_prefers_local_overrides_and_never_redirects_remote_hooks() {
        let home = Path::new("/home/me");
        assert_eq!(
            minimax_data_dir_for(
                home,
                true,
                Some(std::ffi::OsStr::new("/custom/minimax")),
                Some(std::ffi::OsStr::new("/legacy/mavis")),
            ),
            PathBuf::from("/custom/minimax")
        );
        assert_eq!(
            minimax_data_dir_for(
                home,
                true,
                None,
                Some(std::ffi::OsStr::new("/legacy/mavis")),
            ),
            PathBuf::from("/legacy/mavis")
        );
        assert_eq!(
            minimax_data_dir_for(home, true, None, None),
            PathBuf::from("/home/me/.minimax")
        );
        assert_eq!(
            minimax_data_dir_for(
                home,
                false,
                Some(std::ffi::OsStr::new("/local/override")),
                Some(std::ffi::OsStr::new("/local/legacy")),
            ),
            PathBuf::from("/home/me/.minimax")
        );
    }

    #[test]
    fn minimax_installs_and_removes_a_native_plugin_package() {
        let dir = std::env::temp_dir().join(format!("tty7-minimax-plugin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let host = FakeRemote::shared();
        let target = HookTarget::remote(&*host, dir.clone());

        assert_eq!(
            hooks_state(&target, HookAgent::MiniMaxCode),
            HooksState::NotInstalled
        );
        install_hooks(&target, HookAgent::MiniMaxCode).expect("MiniMax install succeeds");
        assert_eq!(
            hooks_state(&target, HookAgent::MiniMaxCode),
            HooksState::Installed
        );

        let manifest: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(target.minimax_plugin_manifest_path()).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest["schemaVersion"], 1);
        assert_eq!(manifest["name"], MINIMAX_PLUGIN_NAME);
        assert_eq!(manifest["hooks"], serde_json::json!(["hooks/tty7.json"]));
        assert_eq!(manifest["icon"], "icon.png");

        let hooks: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(target.minimax_plugin_hooks_path()).unwrap(),
        )
        .unwrap();
        for (hook_event, tty7_event) in MINIMAX_HOOK_EVENTS {
            let command = hooks["hooks"][*hook_event][0]["hooks"][0]["command"]
                .as_str()
                .unwrap();
            assert_eq!(
                command,
                target.hook_command(HookAgent::MiniMaxCode, tty7_event)
            );
        }
        assert_eq!(
            std::fs::read(target.minimax_plugin_icon_path()).unwrap(),
            MINIMAX_PLUGIN_ICON
        );

        install_hooks(&target, HookAgent::MiniMaxCode).expect("re-install succeeds");
        assert_eq!(
            uninstall_hooks(&target, HookAgent::MiniMaxCode).unwrap(),
            HookOutcome::Removed
        );
        assert_eq!(
            hooks_state(&target, HookAgent::MiniMaxCode),
            HooksState::NotInstalled
        );
        assert!(!target.minimax_plugin_root().exists());
        assert_eq!(
            uninstall_hooks(&target, HookAgent::MiniMaxCode).unwrap(),
            HookOutcome::NothingInstalled
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn minimax_reinstalls_from_an_owned_partial_package() {
        let dir = std::env::temp_dir().join(format!(
            "tty7-minimax-plugin-partial-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let host = FakeRemote::shared();
        let target = HookTarget::remote(&*host, dir.clone());
        let hooks_path = target.minimax_plugin_hooks_path();
        std::fs::create_dir_all(hooks_path.parent().unwrap()).unwrap();
        std::fs::write(&hooks_path, minimax_plugin_hooks(&target).unwrap()).unwrap();

        install_hooks(&target, HookAgent::MiniMaxCode)
            .expect("an owned partial package must be recoverable");
        assert_eq!(
            hooks_state(&target, HookAgent::MiniMaxCode),
            HooksState::Installed
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn minimax_recovers_from_truncated_remote_package_files() {
        let dir = std::env::temp_dir().join(format!(
            "tty7-minimax-plugin-truncated-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let host = FakeRemote::shared();
        let target = HookTarget::remote(&*host, dir.clone());
        let hooks_path = target.minimax_plugin_hooks_path();
        std::fs::create_dir_all(hooks_path.parent().unwrap()).unwrap();
        std::fs::write(
            &hooks_path,
            format!(r#"{{"_tty7":"{MINIMAX_PLUGIN_HOOKS_MARKER}","hooks":{{"#),
        )
        .unwrap();
        std::fs::write(target.minimax_plugin_icon_path(), b"truncated").unwrap();

        install_hooks(&target, HookAgent::MiniMaxCode)
            .expect("truncated owned files must not block a reinstall");
        assert_eq!(
            hooks_state(&target, HookAgent::MiniMaxCode),
            HooksState::Installed
        );
        assert_eq!(
            std::fs::read_to_string(target.minimax_plugin_hooks_path()).unwrap(),
            minimax_plugin_hooks(&target).unwrap()
        );
        assert_eq!(
            std::fs::read(target.minimax_plugin_icon_path()).unwrap(),
            MINIMAX_PLUGIN_ICON
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn minimax_recovers_from_truncated_remote_temporary_files() {
        let dir = std::env::temp_dir().join(format!(
            "tty7-minimax-plugin-temp-truncated-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let host = FakeRemote::shared();
        let target = HookTarget::remote(&*host, dir.clone());
        std::fs::create_dir_all(target.minimax_plugin_root()).unwrap();
        std::fs::write(
            target.minimax_plugin_hooks_temp_path(),
            format!(r#"{{"_tty7":"{MINIMAX_PLUGIN_HOOKS_MARKER}","hooks":{{"#),
        )
        .unwrap();
        std::fs::write(target.minimax_plugin_icon_temp_path(), b"truncated").unwrap();

        install_hooks(&target, HookAgent::MiniMaxCode)
            .expect("truncated temporary files must be recoverable");
        assert_eq!(
            hooks_state(&target, HookAgent::MiniMaxCode),
            HooksState::Installed
        );
        assert!(!target.minimax_plugin_hooks_temp_path().exists());
        assert!(!target.minimax_plugin_icon_temp_path().exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn minimax_recovers_before_the_first_marker_is_written() {
        let dir =
            std::env::temp_dir().join(format!("tty7-minimax-early-write-{}", std::process::id()));
        let host = FakeRemote::shared();
        let target = HookTarget::remote(&*host, dir.clone());
        let hooks = minimax_plugin_hooks(&target).unwrap();
        let marker_end =
            hooks.find(MINIMAX_PLUGIN_HOOKS_MARKER).unwrap() + MINIMAX_PLUGIN_HOOKS_MARKER.len();
        for end in 0..=marker_end {
            std::fs::create_dir_all(target.minimax_plugin_root()).unwrap();
            std::fs::write(
                target.minimax_plugin_hooks_temp_path(),
                &hooks.as_bytes()[..end],
            )
            .unwrap();
            install_hooks(&target, HookAgent::MiniMaxCode).unwrap();
            assert_eq!(
                hooks_state(&target, HookAgent::MiniMaxCode),
                HooksState::Installed
            );
            uninstall_hooks(&target, HookAgent::MiniMaxCode).unwrap();
        }
        std::fs::create_dir_all(target.minimax_plugin_root()).unwrap();
        std::fs::write(target.minimax_plugin_hooks_temp_path(), b"").unwrap();
        std::fs::write(target.minimax_plugin_icon_path(), b"foreign icon").unwrap();
        assert!(install_hooks(&target, HookAgent::MiniMaxCode).is_err());
        assert_eq!(
            std::fs::read(target.minimax_plugin_icon_path()).unwrap(),
            b"foreign icon"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn minimax_local_publish_recovers_from_each_partial_write() {
        let dir =
            std::env::temp_dir().join(format!("tty7-minimax-local-failure-{}", std::process::id()));
        for (index, name) in [
            MINIMAX_PLUGIN_HOOKS_TEMP,
            MINIMAX_PLUGIN_ICON_TEMP,
            MINIMAX_PLUGIN_MANIFEST_TEMP,
        ]
        .into_iter()
        .enumerate()
        {
            let host = FakeRemote(local_host(), Some(name), false.into());
            let target = HookTarget {
                host: &host,
                home: dir.join(index.to_string()),
                exe: dir.join("tty7-app"),
            };
            let temp = target.home.join(name);
            let final_path = target.home.join(format!("published-{index}"));
            let error = minimax_publish_file(&target, &final_path, &temp, b"complete")
                .expect_err("local staging writes must pass through Host");
            assert!(error.to_string().contains("injected partial write failure"));
            assert_eq!(std::fs::read(&temp).unwrap(), b"comp");
            minimax_publish_file(&target, &final_path, &temp, b"complete").unwrap();
            assert_eq!(std::fs::read(&final_path).unwrap(), b"complete");
            let names = std::fs::read_dir(&target.home)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<Vec<_>>();
            assert_eq!(names.len(), 1, "only the managed staging file is used");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn minimax_uninstall_rejects_symlinked_plugin_subdirectories() {
        use std::os::unix::fs::symlink;

        let dir = std::env::temp_dir().join(format!(
            "tty7-minimax-plugin-symlink-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let host = FakeRemote::shared();
        let target = HookTarget::remote(&*host, dir.clone());
        install_hooks(&target, HookAgent::MiniMaxCode).unwrap();

        let hooks_path = target.minimax_plugin_hooks_path();
        let hooks_dir = hooks_path.parent().unwrap().to_path_buf();
        let external_hooks = dir.join("external-hooks");
        std::fs::create_dir_all(&external_hooks).unwrap();
        std::fs::copy(&hooks_path, external_hooks.join("tty7.json")).unwrap();
        std::fs::remove_dir_all(&hooks_dir).unwrap();
        symlink(&external_hooks, &hooks_dir).unwrap();

        assert!(uninstall_hooks(&target, HookAgent::MiniMaxCode).is_err());
        assert!(external_hooks.join("tty7.json").exists());
        assert!(target.minimax_plugin_manifest_path().exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn minimax_uninstall_rejects_dangling_plugin_subdirectory_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = std::env::temp_dir().join(format!(
            "tty7-minimax-plugin-dangling-symlink-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let host = FakeRemote::shared();
        let target = HookTarget::remote(&*host, dir.clone());
        install_hooks(&target, HookAgent::MiniMaxCode).unwrap();

        let hooks_path = target.minimax_plugin_hooks_path();
        let hooks_dir = hooks_path.parent().unwrap();
        let missing_hooks = dir.join("missing-hooks");
        std::fs::remove_dir_all(hooks_dir).unwrap();
        symlink(&missing_hooks, hooks_dir).unwrap();

        assert!(uninstall_hooks(&target, HookAgent::MiniMaxCode).is_err());
        assert!(target.minimax_plugin_manifest_path().exists());
        assert_eq!(std::fs::read_link(hooks_dir).unwrap(), missing_hooks);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn minimax_plugin_refuses_foreign_content_during_install_and_uninstall() {
        let dir =
            std::env::temp_dir().join(format!("tty7-minimax-plugin-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let host = FakeRemote::shared();
        let target = HookTarget::remote(&*host, dir.clone());
        let root = target.minimax_plugin_root();
        std::fs::create_dir_all(&root).unwrap();
        let foreign = target.under(&root, &["foreign.txt"]);
        std::fs::write(&foreign, b"keep me").unwrap();

        assert!(install_hooks(&target, HookAgent::MiniMaxCode).is_err());
        assert_eq!(std::fs::read(&foreign).unwrap(), b"keep me");

        std::fs::remove_dir_all(&root).unwrap();
        install_hooks(&target, HookAgent::MiniMaxCode).unwrap();
        std::fs::write(target.minimax_plugin_hooks_path(), b"{\"hooks\":{}}").unwrap();
        assert!(uninstall_hooks(&target, HookAgent::MiniMaxCode).is_err());
        assert!(target.minimax_plugin_manifest_path().exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn qoder_compaction_preserves_the_active_turn() {
        assert_compaction_preserves_the_active_turn("qodercli");
    }

    #[test]
    fn claude_compaction_preserves_the_active_turn() {
        assert_compaction_preserves_the_active_turn("claude");
    }

    fn assert_compaction_preserves_the_active_turn(agent: &str) {
        use crate::core::cli_agent::{AgentSessionState, AgentStatus};

        let mut state = AgentSessionState::default();
        state.apply_event(&round_trip(
            agent,
            "prompt-submit",
            r#"{"session_id":"q-1","cwd":"/repo","prompt":"Continue the task"}"#,
        ));
        assert_eq!(state.status, AgentStatus::Working);
        let before = state.clone();
        let compact = r#"{"session_id":"q-1","cwd":"/repo","source":"compact"}"#;
        if let Some(event) = effective_event(agent, "session-start", compact) {
            state.apply_event(&round_trip(agent, event, compact));
        }
        assert_eq!(state, before, "compaction must preserve the active turn");

        state.apply_event(&round_trip(agent, "tool-complete", "{}"));
        assert_eq!(state.status, AgentStatus::Working);
        state.apply_event(&round_trip(agent, "stop", "{}"));
        assert_eq!(state.status, AgentStatus::Done);

        for input in [
            r#"{"source":"startup","message":"compact"}"#,
            r#"{"source":"resume"}"#,
            r#"{"source":"clear"}"#,
            r#"{"source":"fork"}"#,
            "{}",
            "not JSON",
        ] {
            let event = effective_event(agent, "session-start", input)
                .expect("ordinary session starts still reach the state machine");
            let mut session = before.clone();
            session.apply_event(&round_trip(agent, event, input));
            assert_eq!(session.status, AgentStatus::Idle, "{input}");
        }
        assert_eq!(
            effective_event("codex", "session-start", compact),
            Some("session-start"),
            "other agents still report session starts"
        );
        assert_eq!(
            effective_event(agent, "prompt-submit", compact),
            Some("prompt-submit")
        );
    }

    #[test]
    fn qoder_mcp_elicitation_waits_for_user_input() {
        use crate::core::cli_agent::{AgentSessionState, AgentStatus};

        let apply_hook = |state: &mut AgentSessionState, hook: &str, input: &str| {
            let event = HookAgent::QoderCLI
                .hook_map_events()
                .unwrap()
                .iter()
                .find_map(|(name, event)| (*name == hook).then_some(*event))
                .and_then(|event| effective_event("qodercli", event, input));
            if let Some(event) = event {
                state.apply_event(&round_trip("qodercli", event, input));
            }
        };
        let mut state = AgentSessionState::default();
        apply_hook(
            &mut state,
            "UserPromptSubmit",
            r#"{"session_id":"q-1","prompt":"Look up my tickets"}"#,
        );
        assert_eq!(state.status, AgentStatus::Working);
        // Qoder says outright when it is blocked — `PermissionRequest` and
        // `Elicitation` — so it must not also carry `Notification`, which
        // fires for non-blocking alerts and would strand the pane on
        // "waiting". Asserting the map has no seat for it is the check; a
        // `Notification` payload put through `apply_hook` would be dropped
        // for want of one and prove nothing.
        assert!(
            !HookAgent::QoderCLI
                .hook_map_events()
                .unwrap()
                .iter()
                .any(|(hook, _)| *hook == "Notification"),
            "an unblocking alert must not read as a question"
        );

        // The MCP tool is already authorized, so no PermissionRequest precedes
        // its request for more information from the user.
        apply_hook(
            &mut state,
            "Elicitation",
            r#"{
                "session_id":"q-1",
                "hook_event_name":"Elicitation",
                "mcp_server_name":"tickets",
                "message":"Choose a project",
                "mode":"form"
            }"#,
        );
        assert_eq!(state.status, AgentStatus::Waiting);
        assert_eq!(state.message.as_deref(), Some("Choose a project"));
        assert_eq!(state.session_id.as_deref(), Some("q-1"));

        apply_hook(&mut state, "PostToolUse", r#"{"session_id":"q-1"}"#);
        assert_eq!(state.status, AgentStatus::Working);
        assert_eq!(state.message, None);
        apply_hook(&mut state, "Stop", r#"{"session_id":"q-1"}"#);
        assert_eq!(state.status, AgentStatus::Done);
    }

    /// CodeBuddy reuses Claude Code's hook shape and payload, so a turn walks
    /// the same way — but it fires `SessionStart` with `source: "compact"`
    /// in the middle of a turn, which must not reset the pane to idle.
    #[test]
    fn codebuddy_turns_survive_compaction_and_record_the_session() {
        use crate::core::cli_agent::{AgentSessionState, AgentStatus, CLIAgent};

        let apply_hook = |state: &mut AgentSessionState, hook: &str, input: &str| {
            let event = HookAgent::CodeBuddy
                .hook_map_events()
                .unwrap()
                .iter()
                .find_map(|(name, event)| (*name == hook).then_some(*event))
                .unwrap_or_else(|| panic!("CodeBuddy installs no {hook} hook"));
            if let Some(event) = effective_event("codebuddy", event, input) {
                let ev = round_trip("codebuddy", event, input);
                assert_eq!(ev.agent, Some(CLIAgent::CodeBuddy));
                state.apply_event(&ev);
            }
        };
        let mut state = AgentSessionState::default();
        apply_hook(
            &mut state,
            "SessionStart",
            r#"{"session_id":"cb-1","cwd":"/repo","source":"startup"}"#,
        );
        assert_eq!(state.status, AgentStatus::Idle);
        apply_hook(
            &mut state,
            "UserPromptSubmit",
            r#"{"session_id":"cb-1","cwd":"/repo","prompt":"Fix the build"}"#,
        );
        assert_eq!(state.status, AgentStatus::Working);

        let before = state.clone();
        apply_hook(
            &mut state,
            "SessionStart",
            r#"{"session_id":"cb-1","cwd":"/repo","source":"compact"}"#,
        );
        assert_eq!(state, before, "compaction must preserve the active turn");

        apply_hook(
            &mut state,
            "PermissionRequest",
            r#"{"session_id":"cb-1","tool_name":"Bash"}"#,
        );
        assert_eq!(state.status, AgentStatus::Waiting);
        apply_hook(&mut state, "PostToolUse", r#"{"session_id":"cb-1"}"#);
        assert_eq!(state.status, AgentStatus::Working);
        apply_hook(&mut state, "StopFailure", r#"{"session_id":"cb-1"}"#);
        assert_eq!(state.status, AgentStatus::Done, "a failed turn still ends");
        assert_eq!(state.session_id.as_deref(), Some("cb-1"));
        assert_eq!(state.cwd.as_deref(), Some(Path::new("/repo")));

        assert!(
            !HookAgent::CodeBuddy
                .hook_map_events()
                .unwrap()
                .iter()
                .any(|(hook, _)| *hook == "Notification"),
            "PermissionRequest reports the block; Notification would only muddy it"
        );
    }

    /// Cursor calls the session a conversation, and only its tool events say
    /// where they ran. Both still have to reach the pane, or Copy Session ID
    /// and resume stay dark.
    #[test]
    fn cursor_payloads_name_the_session_and_its_workspace() {
        let ev = round_trip(
            "cursor",
            "stop",
            r#"{"conversation_id":"cur-1","generation_id":"g-1","status":"completed",
                "workspace_roots":["/repo","/other"],"hook_event_name":"stop"}"#,
        );
        assert_eq!(ev.agent, Some(CLIAgent::Cursor));
        assert_eq!(ev.session_id.as_deref(), Some("cur-1"));
        assert_eq!(ev.cwd.as_deref(), Some(Path::new("/repo")));

        let ev = round_trip(
            "cursor",
            "prompt-submit",
            r#"{"conversation_id":"cur-1","cwd":"/repo/sub","workspace_roots":["/repo"],
                "tool_name":"Shell"}"#,
        );
        assert_eq!(
            ev.cwd.as_deref(),
            Some(Path::new("/repo/sub")),
            "a real cwd beats the workspace root"
        );

        let ev = round_trip(
            "cursor",
            "session-start",
            r#"{"session_id":"cur-2","conversation_id":"cur-2","workspace_roots":[]}"#,
        );
        assert_eq!(ev.session_id.as_deref(), Some("cur-2"));
        assert_eq!(ev.cwd, None, "an empty root list names no directory");
    }

    /// A `cursor-agent` turn opens on `beforeSubmitPrompt` and closes on
    /// `stop`; tool calls in between only move the activity counter.
    #[test]
    fn cursor_cli_turns_open_on_submit_and_close_on_stop() {
        use crate::core::cli_agent::{AgentSessionState, AgentStatus};

        let apply_hook = |state: &mut AgentSessionState, hook: &str, input: &str| {
            let event = HookAgent::Cursor
                .hook_map_events()
                .unwrap()
                .iter()
                .find_map(|(name, event)| (*name == hook).then_some(*event))
                .unwrap_or_else(|| panic!("Cursor installs no {hook} hook"));
            let event = effective_event("cursor", event, input).unwrap();
            state.apply_event(&round_trip("cursor", event, input));
        };
        let mut state = AgentSessionState::default();
        apply_hook(
            &mut state,
            "sessionStart",
            r#"{"session_id":"cur-1","conversation_id":"cur-1","workspace_roots":["/repo"]}"#,
        );
        assert_eq!(state.status, AgentStatus::Idle);
        assert_eq!(state.session_id.as_deref(), Some("cur-1"));

        for turn in 1..=2 {
            apply_hook(
                &mut state,
                "beforeSubmitPrompt",
                r#"{"conversation_id":"cur-1","prompt":"Fix the build"}"#,
            );
            assert_eq!(state.status, AgentStatus::Working, "turn {turn}");
            let before = state.activity;
            apply_hook(
                &mut state,
                "postToolUse",
                r#"{"conversation_id":"cur-1","tool_name":"Shell","cwd":"/repo"}"#,
            );
            assert_eq!(state.status, AgentStatus::Working, "turn {turn}");
            assert_eq!(state.activity, before + 1, "a tool call is activity");
            apply_hook(
                &mut state,
                "stop",
                r#"{"conversation_id":"cur-1","status":"completed"}"#,
            );
            assert_eq!(state.status, AgentStatus::Done, "turn {turn}");
            assert_eq!(state.turns, turn, "each turn is counted once");
        }

        // A turn that answers without a tool still shows as working.
        apply_hook(
            &mut state,
            "beforeSubmitPrompt",
            r#"{"conversation_id":"cur-1","prompt":"Explain this"}"#,
        );
        assert_eq!(state.status, AgentStatus::Working);
        apply_hook(
            &mut state,
            "stop",
            r#"{"conversation_id":"cur-1","status":"aborted"}"#,
        );
        assert_eq!(state.status, AgentStatus::Done);

        apply_hook(
            &mut state,
            "sessionEnd",
            r#"{"session_id":"cur-1","conversation_id":"cur-1","reason":"user_close"}"#,
        );
        assert_eq!(state.status, AgentStatus::Idle);
        assert_eq!(state.session_id.as_deref(), Some("cur-1"));
    }

    /// A Pi bridge written before Pi changed its package name is ours but
    /// stale, so launch's refresh rewrites it with the current import.
    #[test]
    fn a_pi_bridge_importing_the_old_package_is_refreshed() {
        let host = FakeRemote::shared();
        let base = std::env::temp_dir().join(format!("tty7-pi-bridge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let target = HookTarget::remote(&*host, base.clone());
        let path = HookAgent::Pi.target_path(&target);
        let current = pi_extension_ts(&target, HookAgent::Pi).expect("pi bridge builds");
        let old = current.replace(
            "@earendil-works/pi-coding-agent",
            "@mariozechner/pi-coding-agent",
        );
        assert_ne!(old, current);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &old).unwrap();

        assert_eq!(hooks_state(&target, HookAgent::Pi), HooksState::Outdated);
        assert_eq!(refresh_hooks(&target), 1);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), current);
        assert_eq!(hooks_state(&target, HookAgent::Pi), HooksState::Installed);

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Cursor's `hooks.json` is flat like Crush's, but it is also ignored
    /// outright without `"version": 1` at the root — so a file tty7 creates
    /// has to carry one, and a user's own file keeps whatever it declares.
    #[test]
    fn cursor_hooks_file_is_versioned_flat_and_preserves_user_entries() {
        let host = FakeRemote::shared();
        let base = std::env::temp_dir().join(format!("tty7-cursor-hooks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let target = HookTarget::remote(&*host, base.clone());
        let config = HookAgent::Cursor.target_path(&target);
        let read = || -> serde_json::Value {
            serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap()
        };

        // From nothing: tty7 creates the file, so it declares the version.
        install_hooks(&target, HookAgent::Cursor).expect("install succeeds");
        assert_eq!(
            hooks_state(&target, HookAgent::Cursor),
            HooksState::Installed
        );
        let created = read();
        assert_eq!(created["version"], 1);
        for (hook, event) in CURSOR_HOOK_EVENTS {
            let entries = created["hooks"][*hook].as_array().unwrap();
            assert_eq!(entries.len(), 1, "{hook}");
            assert_eq!(
                entries[0],
                serde_json::json!({ "command": target.hook_command(HookAgent::Cursor, event) }),
                "{hook} is one flat entry naming its emitter"
            );
        }
        uninstall_hooks(&target, HookAgent::Cursor).unwrap();
        assert_eq!(
            hooks_state(&target, HookAgent::Cursor),
            HooksState::NotInstalled
        );

        // A user's file with hooks of their own and a version already set.
        let user_config = serde_json::json!({
            "version": 1,
            "hooks": {
                "stop": [{ "command": "./audit.sh", "timeout": 5 }],
                "beforeShellExecution": [{ "command": "./guard.sh", "matcher": "rm" }]
            }
        });
        std::fs::write(&config, user_config.to_string()).unwrap();
        install_hooks(&target, HookAgent::Cursor).unwrap();
        install_hooks(&target, HookAgent::Cursor).expect("re-install succeeds");
        let merged = read();
        let stop = merged["hooks"]["stop"].as_array().unwrap();
        assert_eq!(
            stop.len(),
            2,
            "one tty7 entry beside the user's after two installs"
        );
        assert_eq!(stop[0], user_config["hooks"]["stop"][0]);
        assert_eq!(
            merged["hooks"]["beforeShellExecution"], user_config["hooks"]["beforeShellExecution"],
            "a permission hook tty7 does not install is left alone"
        );
        assert_eq!(
            uninstall_hooks(&target, HookAgent::Cursor).unwrap(),
            HookOutcome::Removed
        );
        assert_eq!(read(), user_config, "uninstall restores the user's file");

        // Hooks written into a file Cursor would ignore are not installed yet.
        let mut unversioned = serde_json::json!({ "hooks": {} });
        for (hook, event) in CURSOR_HOOK_EVENTS {
            unversioned["hooks"][*hook] = serde_json::json!([
                { "command": target.hook_command(HookAgent::Cursor, event) }
            ]);
        }
        std::fs::write(&config, unversioned.to_string()).unwrap();
        assert_eq!(
            hooks_state(&target, HookAgent::Cursor),
            HooksState::Outdated
        );
        assert_eq!(refresh_hooks(&target), 1);
        assert_eq!(read()["version"], 1);
        assert_eq!(
            hooks_state(&target, HookAgent::Cursor),
            HooksState::Installed
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Gemini shows a running hook by its `name`, else by its whole command,
    /// so tty7's entries carry a short one — and an install from before they
    /// did reads as outdated, for the launch-time refresh to name it.
    #[test]
    fn gemini_hooks_carry_a_short_name_and_unnamed_ones_are_refreshed() {
        let host = FakeRemote::shared();
        let base = std::env::temp_dir().join(format!("tty7-gemini-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let target = HookTarget::remote(&*host, base.clone());
        let config = HookAgent::Gemini.target_path(&target);
        let read = || -> serde_json::Value {
            serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap()
        };

        install_hooks(&target, HookAgent::Gemini).expect("install succeeds");
        for (hook, event) in GEMINI_HOOK_EVENTS {
            assert_eq!(
                read()["hooks"][*hook][0]["hooks"][0],
                serde_json::json!({
                    "type": "command",
                    "command": target.hook_command(HookAgent::Gemini, event),
                    "name": "tty7",
                }),
                "{hook}"
            );
        }

        // What an earlier tty7 wrote: the same commands, no name.
        let mut unnamed = serde_json::json!({ "ui": { "theme": "Default" }, "hooks": {} });
        for (hook, event) in GEMINI_HOOK_EVENTS {
            unnamed["hooks"][*hook] = serde_json::json!([{
                "hooks": [{
                    "type": "command",
                    "command": target.hook_command(HookAgent::Gemini, event),
                }]
            }]);
        }
        std::fs::write(&config, unnamed.to_string()).unwrap();
        assert_eq!(
            hooks_state(&target, HookAgent::Gemini),
            HooksState::Outdated
        );
        assert_eq!(refresh_hooks(&target), 1);
        let refreshed = read();
        assert_eq!(refreshed["ui"], unnamed["ui"]);
        for (hook, _) in GEMINI_HOOK_EVENTS {
            let entries = refreshed["hooks"][*hook].as_array().unwrap();
            assert_eq!(entries.len(), 1, "{hook}: replaced, not doubled");
            assert_eq!(entries[0]["hooks"][0]["name"], "tty7", "{hook}");
        }
        assert_eq!(
            hooks_state(&target, HookAgent::Gemini),
            HooksState::Installed
        );

        // Nobody else's entries get a name, and a named one of theirs is no
        // reason to call Claude's hooks outdated.
        install_hooks(&target, HookAgent::Claude).unwrap();
        let claude = HookAgent::Claude.target_path(&target);
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&claude).unwrap()).unwrap();
        assert!(
            written["hooks"]["Stop"][0]["hooks"][0]
                .get("name")
                .is_none()
        );
        assert_eq!(
            hooks_state(&target, HookAgent::Claude),
            HooksState::Installed
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Crush's lone `PreToolUse` has no `Stop` to close a turn behind it, so it
    /// must not open one: the pane would read as busy until Crush exits.
    #[test]
    fn crush_tool_calls_record_the_session_without_starting_a_turn() {
        use crate::core::cli_agent::{AgentSessionState, AgentStatus};

        let mut state = AgentSessionState::default();
        for (hook, event) in HookAgent::Crush.hook_map_events().unwrap() {
            assert_eq!(*hook, "PreToolUse");
            let input =
                r#"{"event":"PreToolUse","session_id":"c-1","cwd":"/repo","tool_name":"bash"}"#;
            let event = effective_event("crush", event, input).unwrap();
            state.apply_event(&round_trip("crush", event, input));
        }
        assert_eq!(state.status, AgentStatus::Idle);
        assert_eq!(state.session_id.as_deref(), Some("c-1"));
        assert_eq!(state.cwd.as_deref(), Some(Path::new("/repo")));
        assert_eq!(state.activity, 1);
    }

    /// Qwen is the one agent that reports a blocked turn outright, so it must
    /// not also carry the `Notification` hook the others need — that event fires
    /// for non-blocking alerts too and would strand the pane on "waiting".
    #[test]
    fn qwen_reports_permission_requests_natively() {
        assert!(
            QWEN_HOOK_EVENTS
                .iter()
                .any(|(hook, tty7)| *hook == "PermissionRequest" && *tty7 == "permission-request")
        );
        assert!(
            !QWEN_HOOK_EVENTS
                .iter()
                .any(|(hook, _)| *hook == "Notification")
        );
        assert_eq!(
            effective_event("qwen", "permission-request", "{}"),
            Some("permission-request")
        );
    }

    #[test]
    fn gemini_and_droid_notifications_filter_to_permission_requests() {
        assert_eq!(
            effective_event(
                "gemini",
                "notification",
                r#"{"notification_type":"ToolPermission"}"#
            ),
            Some("permission-request")
        );
        assert_eq!(
            effective_event(
                "droid",
                "notification",
                r#"{"notification_type":"permission_prompt"}"#
            ),
            Some("permission-request")
        );
        // A non-blocking alert must not strand the pane on "waiting".
        for agent in ["gemini", "droid"] {
            assert_eq!(
                effective_event(
                    agent,
                    "notification",
                    r#"{"notification_type":"auth_success"}"#
                ),
                None,
                "{agent} reported an idle notification as a block"
            );
        }
    }

    #[test]
    fn uninstalling_goose_takes_its_generated_plugin_dirs_with_it() {
        let root = std::env::temp_dir().join(format!("tty7-goose-test-{}", std::process::id()));
        let plugins = root.join("plugins");
        let plugin = plugins.join("tty7");
        let hooks_dir = plugin.join("hooks");
        std::fs::create_dir_all(&hooks_dir).unwrap();
        let path = hooks_dir.join("hooks.json");

        let host = local_host();
        let t = HookTarget::local(&*host).expect("home resolves in tests");
        let content = goose_hooks_json(&t).expect("goose content builds");
        assert!(content.contains("agent-hook goose"));
        let marker = "agent-hook goose";

        owned_file_install(&t, &path, &content, marker).expect("install");
        owned_file_uninstall(&t, &path, marker).expect("uninstall");

        assert!(!path.exists());
        assert!(!hooks_dir.exists(), "the generated hooks/ dir goes too");
        assert!(!plugin.exists(), "and the tty7 plugin dir above it");
        assert!(plugins.exists(), "but never the shared plugins/ dir");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn copilot_notifications_filter_to_permission_requests() {
        assert_eq!(
            effective_event("copilot", "notification", r#"{"type":"permission_prompt"}"#),
            Some("permission-request")
        );
        assert_eq!(
            effective_event(
                "copilot",
                "notification",
                r#"{"type":"elicitation_dialog"}"#
            ),
            Some("permission-request")
        );
        assert_eq!(
            effective_event("copilot", "notification", r#"{"type":"turn_summary"}"#),
            None
        );
        assert_eq!(
            effective_event(
                "grok",
                "notification",
                r#"{"notificationType":"elicitation_dialog","message":"User question requested"}"#
            ),
            Some("permission-request")
        );
        for noisy in ["permission_prompt", "task_complete", "agent_error"] {
            assert_eq!(
                effective_event(
                    "grok",
                    "notification",
                    &format!(r#"{{"notificationType":"{noisy}"}}"#)
                ),
                None,
                "grok {noisy} is not a block"
            );
        }
        assert_eq!(
            effective_event("claude", "notification", "{}"),
            Some("notification")
        );
        assert_eq!(effective_event("copilot", "stop", "{}"), Some("stop"));
        assert_eq!(effective_event("grok", "stop", "{}"), Some("stop"));
    }

    #[cfg(unix)]
    #[test]
    fn ancestor_tty_device_is_none_or_a_dev_path() {
        match ancestor_tty_device() {
            None => {}
            Some(dev) => assert!(
                dev.starts_with("/dev/"),
                "a resolved tty must be an openable device path, got {dev:?}"
            ),
        }
    }

    #[test]
    fn marker_detection_matches_our_entries_only() {
        let ours = serde_json::json!({
            "hooks": [{ "type": "command", "command": "\"/x/tty7\" agent-hook claude stop" }]
        });
        assert!(marker_command(&ours, "agent-hook claude").is_some());
        assert!(marker_command(&ours, "agent-hook codex").is_none());
        let theirs = serde_json::json!({
            "hooks": [{ "type": "command", "command": "afplay /System/Library/Sounds/Glass.aiff" }]
        });
        assert!(marker_command(&theirs, "agent-hook claude").is_none());
        assert!(marker_command(&serde_json::json!({}), "agent-hook claude").is_none());

        // Crush flattens the same entry: `command` sits beside `matcher` rather
        // than inside a nested `hooks` array, and the reader has to see it.
        let flat = serde_json::json!({
            "matcher": "^bash$",
            "command": "\"/x/tty7\" agent-hook crush prompt-submit"
        });
        assert_eq!(
            marker_command(&flat, "agent-hook crush"),
            Some("\"/x/tty7\" agent-hook crush prompt-submit")
        );
        assert!(marker_command(&flat, "agent-hook claude").is_none());
    }

    fn local_host() -> crate::host::SharedHost {
        crate::host::local::LocalHost::new()
    }

    struct FakeRemote(
        crate::host::SharedHost,
        Option<&'static str>,
        std::sync::atomic::AtomicBool,
    );

    impl FakeRemote {
        fn shared() -> crate::host::SharedHost {
            std::sync::Arc::new(FakeRemote(local_host(), None, false.into()))
        }
    }

    impl Host for FakeRemote {
        fn id(&self) -> crate::host::HostId {
            if self.1.is_some() {
                return crate::host::HostId::LOCAL;
            }
            crate::host::HostId::from_connection_key("ssh-direct:me@box:22")
        }
        fn separator(&self) -> char {
            '/'
        }
        fn is_absolute(&self, p: &Path) -> bool {
            p.to_string_lossy().starts_with('/')
        }
        fn read_dir(&self, dir: &Path, root: Option<&Path>) -> io::Result<Vec<crate::host::Entry>> {
            self.0.read_dir(dir, root)
        }
        fn stat(&self, p: &Path) -> io::Result<crate::host::Meta> {
            self.0.stat(p)
        }
        fn read_file(&self, p: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
            self.0.read_file(p, max_bytes)
        }
        fn canonicalize(&self, p: &Path) -> io::Result<PathBuf> {
            self.0.canonicalize(p)
        }
        fn search(
            &self,
            roots: &[PathBuf],
            query: &str,
            limit: usize,
            max_dirs: usize,
            show_hidden: bool,
        ) -> io::Result<Vec<crate::host::SearchHit>> {
            self.0.search(roots, query, limit, max_dirs, show_hidden)
        }
        fn search_content(
            &self,
            roots: &[PathBuf],
            query: &crate::host::ContentQuery,
            limits: &crate::host::ContentLimits,
        ) -> io::Result<crate::host::ContentResults> {
            self.0.search_content(roots, query, limits)
        }
        fn write_file(&self, p: &Path, bytes: &[u8]) -> io::Result<crate::host::Meta> {
            if self
                .1
                .is_some_and(|name| p.file_name() == Some(std::ffi::OsStr::new(name)))
                && !self.2.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                self.0.write_file(p, &bytes[..bytes.len() / 2])?;
                return Err(io::Error::other("injected partial write failure"));
            }
            self.0.write_file(p, bytes)
        }
        fn create_file_new(&self, p: &Path) -> io::Result<()> {
            self.0.create_file_new(p)
        }
        fn create_dir(&self, p: &Path, recursive: bool) -> io::Result<()> {
            self.0.create_dir(p, recursive)
        }
        fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            self.0.rename(from, to)
        }
        fn remove(&self, p: &Path, recursive: bool) -> io::Result<()> {
            self.0.remove(p, recursive)
        }
        fn repo_root(&self, p: &Path) -> io::Result<Option<PathBuf>> {
            self.0.repo_root(p)
        }
        fn git(&self, cwd: &Path, args: &[&str]) -> io::Result<crate::host::Output> {
            self.0.git(cwd, args)
        }
        fn shells(&self) -> io::Result<crate::host::ShellInventory> {
            self.0.shells()
        }
        fn watch(&self, dirs: &[PathBuf]) -> io::Result<crate::host::WatchSub> {
            self.0.watch(dirs)
        }
    }

    #[test]
    fn hook_command_quotes_the_exe_path() {
        let host = local_host();
        let target = HookTarget::local(&*host).expect("home resolves in tests");
        let cmd = target.hook_command(HookAgent::Claude, "stop");
        // On Windows the executable may be emitted as a bare PATH-resolvable
        // name: PowerShell cannot invoke a quoted path without the `&` call
        // operator, so quoting is avoided whenever possible.
        #[cfg(not(windows))]
        assert!(cmd.starts_with('"'));
        assert!(cmd.ends_with("agent-hook claude stop"));
    }

    #[test]
    fn remote_paths_are_built_in_the_remote_machine_s_spelling() {
        let host = FakeRemote::shared();
        let target = HookTarget::remote(&*host, PathBuf::from("/home/me"));

        for (agent, expected) in [
            (HookAgent::Claude, "/home/me/.claude/settings.json"),
            (HookAgent::Codex, "/home/me/.codex/hooks.json"),
            (HookAgent::TraeCode, "/home/me/.trae/cli/hooks.json"),
            (HookAgent::Copilot, "/home/me/.copilot/hooks/tty7.json"),
            (
                HookAgent::OpenCode,
                "/home/me/.config/opencode/plugins/tty7.js",
            ),
            (HookAgent::Pi, "/home/me/.pi/agent/extensions/tty7/index.ts"),
            (HookAgent::Grok, "/home/me/.grok/hooks/tty7.json"),
            (
                HookAgent::OhMyPi,
                "/home/me/.omp/agent/extensions/tty7/index.ts",
            ),
            (HookAgent::Kimi, "/home/me/.kimi-code/config.toml"),
            (HookAgent::QoderCLI, "/home/me/.qoder/settings.json"),
            (HookAgent::QoderCLICn, "/home/me/.qoder-cn/settings.json"),
            (HookAgent::Crush, "/home/me/.config/crush/crush.json"),
            (HookAgent::CodeBuddy, "/home/me/.codebuddy/settings.json"),
            (HookAgent::Cursor, "/home/me/.cursor/hooks.json"),
            (HookAgent::Empryo, "/home/me/.empryo/hooks.json"),
            (HookAgent::Jcode, "/home/me/.jcode/config.toml"),
        ] {
            assert_eq!(
                agent.target_path(&target),
                PathBuf::from(expected),
                "{agent:?} target path"
            );
            assert_eq!(
                agent.target_display(&target),
                expected.replacen("/home/me/", "~/", 1),
                "{agent:?} display path"
            );
        }
        assert_eq!(
            HookAgent::MiniMaxCode.target_path(&target),
            PathBuf::from("/home/me/.minimax/plugins/tty7-agent-hooks/.minimax-plugin/plugin.json")
        );
        assert_eq!(
            HookAgent::MiniMaxCode.target_display(&target),
            "~/.minimax/plugins/tty7-agent-hooks"
        );
    }

    #[test]
    fn the_hook_command_names_the_binary_on_that_machine() {
        let host = FakeRemote::shared();
        let target = HookTarget::remote(&*host, PathBuf::from("/home/me"));
        let dialect = crate::daemon::install::RemoteProtocol::of_this_build();
        let name = format!("tty7-server-c{}p{}", dialect.control, dialect.protocol);
        assert_eq!(
            target.hook_command(HookAgent::Claude, "stop"),
            format!("\"/home/me/.local/share/tty7/bin/{name}\" agent-hook claude stop")
        );

        let local = local_host();
        let here = HookTarget::local(&*local).expect("home resolves in tests");
        let exe = std::env::current_exe().unwrap();
        let command_exe = here
            .hook_command_exe()
            .unwrap_or_else(|| format!("\"{}\"", exe.display()));
        assert_eq!(
            here.hook_command(HookAgent::Claude, "stop"),
            format!("{command_exe} agent-hook claude stop")
        );
    }

    fn installed_muse_fixture(target: &HookTarget) -> serde_json::Value {
        let mut hooks = muse_plugin_manifest(target)["capabilities"]["hooks"].clone();
        for hook in hooks.as_array_mut().unwrap() {
            let timeout = hook.as_object_mut().unwrap().remove("timeoutMs").unwrap();
            hook["timeout_ms"] = timeout;
        }
        let runtime: Vec<_> = MUSE_HOOK_EVENTS
            .iter()
            .map(|(id, _, _)| {
                serde_json::json!({
                    "candidate": {"kind": "hook", "capability_id": id}, "status": "trusted_enabled"
                })
            })
            .collect();
        serde_json::json!({"active": true, "valid": true, "plugin": {"id": MUSE_PLUGIN_ID,
            "capabilities": {"hooks": hooks}}, "runtime_capabilities": runtime})
    }

    #[test]
    fn muse_install_uses_native_cli_and_requires_approved_hooks() {
        let host = local_host();
        let dir = std::env::temp_dir().join(format!("tty7-muse-install-{}", std::process::id()));
        let target = HookTarget {
            host: &*host,
            home: dir.clone(),
            exe: PathBuf::from("/tty7 bin/tty7-app"),
        };
        let path = HookAgent::Muse.target_path(&target);
        let fixture = installed_muse_fixture(&target);
        let mut calls = Vec::new();
        let outcome = muse_install_with(&target, &path, |args| {
            calls.push(args.to_vec());
            Ok(if args[0] == "inspect" {
                fixture.clone()
            } else {
                serde_json::json!({})
            })
        })
        .unwrap();
        assert_eq!(outcome, HookOutcome::Installed);
        let bundle = path
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            calls,
            vec![
                vec![
                    "install".to_owned(),
                    bundle,
                    "--scope".into(),
                    "user".into()
                ],
                vec!["approve".into(), "tty7-presence".into()],
                vec!["enable".into(), "tty7-presence".into()],
                vec!["inspect".into(), "tty7-presence".into()],
            ]
        );
        assert_eq!(
            muse_inspected_state(&target, &fixture),
            HooksState::Installed
        );
        let mut unapproved = fixture.clone();
        unapproved["runtime_capabilities"][0]["status"] = "needs_review".into();
        assert_eq!(
            muse_inspected_state(&target, &unapproved),
            HooksState::Outdated
        );
        assert!(
            muse_install_with(&target, &path, |args| {
                if args[0] == "approve" {
                    anyhow::bail!("approval failed");
                }
                Ok(serde_json::json!({}))
            })
            .is_err(),
            "a failed approval is not reported as installed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn muse_remote_bundle_requires_manual_install_and_preserves_session_ids() {
        let host = FakeRemote::shared();
        let dir = std::env::temp_dir().join(format!("tty7-muse-remote-{}", std::process::id()));
        let target = HookTarget::remote(&*host, dir.clone());
        let path = HookAgent::Muse.target_path(&target);
        let outcome = muse_install_with(&target, &path, |_| {
            panic!("must not run local Muse for a remote")
        })
        .unwrap();
        let HookOutcome::MuseInstallManually(command) = outcome else {
            panic!("manual installation required");
        };
        assert!(command.contains("muse plugins install"));
        assert!(command.contains("muse plugins approve tty7-presence"));
        assert_eq!(
            hooks_state(&target, HookAgent::Muse),
            HooksState::NotInstalled
        );
        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let hooks = manifest["capabilities"]["hooks"].as_array().unwrap();
        assert_eq!(hooks.len(), 8);
        let interrupt = hooks
            .iter()
            .find(|hook| hook["event"] == "Interrupt")
            .unwrap();
        assert_eq!(
            interrupt["async"], true,
            "Muse admits only asynchronous cancellation hooks"
        );
        let permission = hooks
            .iter()
            .find(|hook| hook["event"] == "PermissionRequest")
            .unwrap();
        assert_eq!(permission["command"][3], "permission-request");
        let event = round_trip(
            "muse",
            "session-start",
            r#"{"session_id":"muse-session-42","cwd":"/workspace"}"#,
        );
        assert_eq!(event.agent, Some(CLIAgent::Muse));
        assert_eq!(event.session_id.as_deref(), Some("muse-session-42"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empryo_hooks_merge_with_existing_lifecycle_hooks() {
        let dir = std::env::temp_dir().join(format!("tty7-empryo-hooks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let host = FakeRemote::shared();
        let target = HookTarget::remote(&*host, dir.clone());
        let path = HookAgent::Empryo.target_path(&target);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"hooks":{"SessionStart":[]}}"#).unwrap();
        assert_eq!(
            hooks_state(&target, HookAgent::Empryo),
            HooksState::NotInstalled
        );
        install_hooks(&target, HookAgent::Empryo).expect("install succeeds");
        assert_eq!(
            hooks_state(&target, HookAgent::Empryo),
            HooksState::Installed
        );
        let root: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(root["hooks"]["SessionStart"].as_array().unwrap().len() >= 1);
        assert!(
            root["hooks"]["SessionEnd"][0]["hooks"][0]["command"]
                .as_str()
                .unwrap()
                .ends_with("agent-hook empryo session-end")
        );
        install_hooks(&target, HookAgent::Empryo).expect("reinstall succeeds");
        assert_eq!(
            hooks_state(&target, HookAgent::Empryo),
            HooksState::Installed
        );
        assert_eq!(
            uninstall_hooks(&target, HookAgent::Empryo).unwrap(),
            HookOutcome::Removed
        );
        assert_eq!(
            uninstall_hooks(&target, HookAgent::Empryo).unwrap(),
            HookOutcome::NoTty7Hooks
        );
        assert!(path.exists(), "uninstall preserves the shared config file");
        let root: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(root, serde_json::json!({"hooks": {}}));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_jcode_report_reads_its_session_from_the_environment() {
        let env = |k: &str| {
            (k == "JCODE_HOOK_PAYLOAD").then(|| {
                r#"{"event":"session_start","session_id":"j-7","cwd":"/work"}"#.to_string()
            })
        };
        let input = hook_payload("jcode", String::new(), env);
        let event = round_trip("jcode", "session-start", &input);
        assert_eq!(event.agent, Some(CLIAgent::Jcode));
        assert_eq!(event.session_id.as_deref(), Some("j-7"));
        assert_eq!(event.cwd.as_deref(), Some(Path::new("/work")));
        // Only jcode is read from there, and stdin still wins when it has
        // something to say.
        assert_eq!(hook_payload("claude", String::new(), env), "");
        assert_eq!(hook_payload("jcode", "{}".into(), env), "{}");
    }

    #[test]
    fn jcode_hooks_use_native_config_lifecycle_keys() {
        let dir = std::env::temp_dir().join(format!("tty7-jcode-hooks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let host = FakeRemote::shared();
        let target = HookTarget::remote(&*host, dir.clone());
        let path = HookAgent::Jcode.target_path(&target);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "[hooks]\nturn_start = \"user-hook\"\n").unwrap();
        install_hooks(&target, HookAgent::Jcode).expect("install succeeds");
        assert_eq!(
            hooks_state(&target, HookAgent::Jcode),
            HooksState::Installed
        );
        let text = std::fs::read_to_string(&path).unwrap();
        let doc: toml_edit::DocumentMut = text.parse().unwrap();
        let commands = jcode_commands(&doc["hooks"]["turn_start"]).unwrap();
        assert_eq!(
            commands,
            vec![
                "user-hook".to_owned(),
                target.hook_command(HookAgent::Jcode, "prompt-submit")
            ]
        );
        install_hooks(&target, HookAgent::Jcode).expect("reinstall succeeds");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            text,
            "reinstall adds no duplicates"
        );
        assert!(text.contains("agent-hook jcode prompt-submit"));
        assert_eq!(
            uninstall_hooks(&target, HookAgent::Jcode).unwrap(),
            HookOutcome::Removed
        );
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("user-hook")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn antigravity_owns_a_named_hook_set_beside_the_users() {
        let dir = std::env::temp_dir().join(format!("tty7-agy-hooks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let host = FakeRemote::shared();
        let target = HookTarget::remote(&*host, dir.clone());
        let path = HookAgent::Antigravity.target_path(&target);
        assert_eq!(path, dir.join(".gemini/config/hooks.json"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let theirs = serde_json::json!({
            "my-linter-hook": {
                "PostToolUse": [{ "matcher": "run_command", "hooks": [{ "command": "./lint.sh" }] }]
            }
        });
        std::fs::write(&path, theirs.to_string()).unwrap();

        assert_eq!(
            hooks_state(&target, HookAgent::Antigravity),
            HooksState::NotInstalled
        );
        install_hooks(&target, HookAgent::Antigravity).expect("install succeeds");
        assert_eq!(
            hooks_state(&target, HookAgent::Antigravity),
            HooksState::Installed
        );
        let root: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            root["my-linter-hook"], theirs["my-linter-hook"],
            "the user's set survives"
        );
        let set = &root[ANTIGRAVITY_HOOK_SET];
        assert!(
            set["SessionStart"][0]["command"]
                .as_str()
                .unwrap()
                .ends_with("agent-hook antigravity session-start")
        );
        assert!(
            set["PreInvocation"][0]["command"]
                .as_str()
                .unwrap()
                .ends_with("agent-hook antigravity prompt-submit")
        );
        assert_eq!(set["PostToolUse"][0]["matcher"], "*");
        assert!(
            set["Stop"][0]["command"]
                .as_str()
                .unwrap()
                .ends_with("agent-hook antigravity stop")
        );
        assert!(
            set.get("PreToolUse").is_none(),
            "a status hook must not gate tools"
        );

        root_set_to(&path, serde_json::json!({ "Stop": [] }), &root);
        assert_eq!(
            hooks_state(&target, HookAgent::Antigravity),
            HooksState::Outdated
        );
        install_hooks(&target, HookAgent::Antigravity).expect("reinstall succeeds");
        assert_eq!(
            hooks_state(&target, HookAgent::Antigravity),
            HooksState::Installed
        );

        assert_eq!(
            uninstall_hooks(&target, HookAgent::Antigravity).expect("uninstall succeeds"),
            HookOutcome::Removed
        );
        let root: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            root, theirs,
            "uninstall leaves exactly what was there before"
        );
        assert_eq!(
            uninstall_hooks(&target, HookAgent::Antigravity).expect("second uninstall"),
            HookOutcome::NoTty7Hooks
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn root_set_to(path: &Path, set: serde_json::Value, root: &serde_json::Value) {
        let mut root = root.clone();
        root[ANTIGRAVITY_HOOK_SET] = set;
        std::fs::write(path, root.to_string()).unwrap();
    }

    #[test]
    fn antigravity_session_start_captures_the_id_before_the_first_prompt() {
        for field in ["conversationId", "conversation_id", "session_id"] {
            let payload = serde_json::json!({ (field): "c-1", "cwd": "/repo" }).to_string();
            let event = round_trip("antigravity", "session-start", &payload);
            assert_eq!(event.session_id.as_deref(), Some("c-1"));
            assert_eq!(event.cwd.as_deref(), Some(Path::new("/repo")));
        }
    }

    #[test]
    fn antigravity_payloads_map_onto_turns() {
        let first = r#"{"conversationId":"c-1","invocationNum":0,"workspacePaths":["/repo"]}"#;
        let later = r#"{"conversationId":"c-1","invocationNum":2,"workspacePaths":["/repo"]}"#;
        assert_eq!(
            effective_event("antigravity", "prompt-submit", first),
            Some("prompt-submit")
        );
        assert_eq!(
            effective_event("antigravity", "prompt-submit", later),
            Some("tool-complete")
        );
        assert_eq!(
            effective_event(
                "antigravity",
                "stop",
                r#"{"conversationId":"c-1","fullyIdle":true}"#
            ),
            Some("stop")
        );
        assert_eq!(
            effective_event(
                "antigravity",
                "stop",
                r#"{"conversationId":"c-1","fullyIdle":false}"#
            ),
            None
        );
        let ev = round_trip("antigravity", "prompt-submit", first);
        assert_eq!(ev.session_id.as_deref(), Some("c-1"));
        assert_eq!(ev.cwd.as_deref(), Some(Path::new("/repo")));
        assert_eq!(
            ev.agent,
            Some(crate::core::cli_agent::CLIAgent::Antigravity)
        );
    }

    #[test]
    fn a_remote_install_round_trips_through_the_host() {
        let dir = std::env::temp_dir().join(format!("tty7-remote-hooks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let host = FakeRemote::shared();
        let target = HookTarget::remote(&*host, dir.clone());

        for agent in [HookAgent::Claude, HookAgent::Grok, HookAgent::OhMyPi] {
            assert_eq!(hooks_state(&target, agent), HooksState::NotInstalled);
            install_hooks(&target, agent).expect("install succeeds");
            assert_eq!(hooks_state(&target, agent), HooksState::Installed);
            let path = agent.target_path(&target);
            let dialect = crate::daemon::install::RemoteProtocol::of_this_build();
            assert!(std::fs::read_to_string(&path).unwrap().contains(&format!(
                "tty7-server-c{}p{}",
                dialect.control, dialect.protocol
            )));
            uninstall_hooks(&target, agent).expect("uninstall succeeds");
            assert_eq!(hooks_state(&target, agent), HooksState::NotInstalled);
        }

        let summary = install_hooks(&target, HookAgent::Codex).expect("codex install succeeds");
        assert_eq!(
            summary,
            HookOutcome::InstalledEnableCodexThere,
            "a remote codex install has to hand the leftover step back to the caller"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn owned_file_contents_carry_marker_and_exe() {
        let exe_raw = std::env::current_exe().unwrap().display().to_string();
        let exe_json = serde_json::to_string(&exe_raw).unwrap();
        let exe = exe_json.trim_matches('"').to_string();
        let host = local_host();
        let target = HookTarget::local(&*host).expect("home resolves in tests");
        let hook_exe_raw = target.hook_command_exe().unwrap_or_else(|| exe_raw.clone());
        let hook_exe_json = serde_json::to_string(&hook_exe_raw).unwrap();
        let hook_exe = hook_exe_json.trim_matches('"');

        let copilot = copilot_hooks_json(&target).expect("copilot content builds");
        let parsed: serde_json::Value = serde_json::from_str(&copilot).expect("valid JSON");
        for event in [
            "sessionStart",
            "userPromptSubmitted",
            "agentStop",
            "sessionEnd",
            "notification",
        ] {
            assert!(
                parsed["hooks"][event][0]["bash"]
                    .as_str()
                    .is_some_and(|c| c.contains("agent-hook copilot")),
                "copilot {event} carries the emitter"
            );
        }
        assert!(copilot.contains(hook_exe));

        let opencode = opencode_plugin_js(&target).expect("opencode content builds");
        assert!(opencode.contains("agent-hook opencode"));
        assert!(opencode.contains(&format!("const EXE = {exe_json}")));
        assert!(opencode.contains(r#"process.env["TTY7"]"#));
        for (needle, message) in [
            (
                r#"export default { id: "tty7", server, setup }"#,
                "opencode default-exports one definition both plugin loaders accept (#999)",
            ),
            (
                "export const Tty7Presence = server",
                "opencode keeps the named factory for 1.x loaders that call every export",
            ),
            (
                r#"spawn(EXE, ["agent-hook", "opencode", event]"#,
                "opencode spawns the emitter without a shell, which Windows lacks",
            ),
            (
                "event.properties ?? {}",
                "opencode 1.x reads event fields from properties",
            ),
            (
                "ctx.event.subscribe(",
                "opencode 2.x reads events from the subscribe stream",
            ),
            (
                "event.data ?? {}",
                "opencode 2.x reads event fields from data",
            ),
            (
                r#"process.argv.includes("--service")"#,
                "opencode 2.x stays inert in the machine-wide background service",
            ),
            (
                r#"session_id: sessionId"#,
                "opencode forwards the session id to the emitter",
            ),
            (
                r#""session.status.busy": "prompt-submit""#,
                "opencode maps session.status busy to prompt-submit",
            ),
            (
                r#""session.status.idle": "stop""#,
                "opencode maps session.status idle to stop",
            ),
            (
                r#""session.idle": "stop""#,
                "opencode still maps the session.idle event to stop",
            ),
            (
                r#""permission.asked": "permission-request""#,
                "opencode 2.x reports its permission.asked event as a permission request",
            ),
            (
                r#""permission.ask": async"#,
                "opencode 1.x keeps the permission.ask hook",
            ),
            (
                "info.parentID",
                "opencode 1.x tells a subagent's child session apart from the pane's own",
            ),
            (
                "fields.parentID",
                "opencode 2.x tells a subagent's child session apart from the pane's own",
            ),
            (
                "children.has(fields.sessionID)",
                "opencode lets a child session's events pass without touching the pane",
            ),
        ] {
            assert!(opencode.contains(needle), "{message}");
        }
        assert!(
            !opencode.contains("sh -c"),
            "opencode no longer routes the emitter through sh"
        );

        for (agent, slug, package) in [
            (HookAgent::Pi, "pi", "@earendil-works/pi-coding-agent"),
            (HookAgent::OhMyPi, "omp", "@oh-my-pi/pi-coding-agent"),
            (
                HookAgent::PrimeAgent,
                "prime-agent",
                "@earendil-works/pi-coding-agent",
            ),
        ] {
            let bridge =
                pi_extension_ts(&target, agent).unwrap_or_else(|| panic!("{slug} content builds"));
            assert!(bridge.contains(&format!("agent-hook {slug}")));
            assert!(bridge.contains(&format!(r#"["agent-hook", "{slug}", event]"#)));
            assert!(bridge.contains(&format!(r#"from "{package}""#)));
            assert!(bridge.contains(&exe));
            assert!(bridge.contains(r#"process.env["TTY7"]"#));
            assert!(bridge.contains("getSessionId"));
            assert!(bridge.contains("session_id"));
            assert!(bridge.contains(r#"stdio: ["pipe", "ignore", "ignore"]"#));
            for event in [
                "session_start",
                "agent_start",
                "agent_end",
                "session_shutdown",
                "ui_prompt_start",
                "ui_prompt_end",
                "agent_settled",
                "tool_approval_requested",
                "tool_approval_resolved",
                "auto_retry_start",
            ] {
                assert!(
                    bridge.contains(&format!(r#"pi.on("{event}""#)),
                    "{slug} bridge subscribes to {event}"
                );
            }
            assert!(
                bridge.contains(r#"pi.on("ui_prompt_end", (_event, ctx) => emit(turn, ctx))"#),
                "{slug} restores the pre-prompt status rather than forcing working"
            );
        }
        assert!(
            pi_extension_ts(&target, HookAgent::Claude).is_none(),
            "only the two Pi-shaped agents get this bridge"
        );

        let grok = grok_hooks_json(&target).expect("grok content builds");
        let parsed: serde_json::Value = serde_json::from_str(&grok).expect("valid JSON");
        for (event, sentinel, matcher) in GROK_HOOK_EVENTS {
            let group = &parsed["hooks"][*event][0];
            let cmd = group["hooks"][0]["command"]
                .as_str()
                .unwrap_or_else(|| panic!("grok {event} carries a command"));
            assert!(
                cmd.ends_with(&format!("agent-hook grok {sentinel}")),
                "grok {event} runs the emitter with {sentinel}, got {cmd}"
            );
            assert_eq!(
                group.get("matcher").and_then(|m| m.as_str()),
                *matcher,
                "grok {event} matcher"
            );
        }
        assert!(grok.contains(hook_exe));
    }

    #[test]
    fn owned_file_round_trip_and_ownership_guard() {
        let dir = std::env::temp_dir().join(format!("tty7-owned-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tty7.json");
        let marker = "agent-hook copilot";
        let host = local_host();
        let t = HookTarget::local(&*host).expect("home resolves in tests");
        let content = copilot_hooks_json(&t).unwrap();

        assert_eq!(
            owned_file_state(&t, &path, &content, marker),
            HooksState::NotInstalled
        );
        owned_file_install(&t, &path, &content, marker).expect("fresh install succeeds");
        assert_eq!(
            owned_file_state(&t, &path, &content, marker),
            HooksState::Installed
        );

        std::fs::write(&path, content.replace(marker, "agent-hook copilot --old")).unwrap();
        assert_eq!(
            owned_file_state(&t, &path, &content, marker),
            HooksState::Outdated
        );
        owned_file_install(&t, &path, &content, marker).expect("reinstall over our own file");
        assert_eq!(
            owned_file_state(&t, &path, &content, marker),
            HooksState::Installed
        );

        std::fs::write(&path, "// my own hooks, hands off").unwrap();
        assert!(owned_file_install(&t, &path, &content, marker).is_err());
        assert!(owned_file_uninstall(&t, &path, marker).is_err());

        std::fs::write(&path, &content).unwrap();
        owned_file_uninstall(&t, &path, marker).expect("uninstall succeeds");
        assert!(!path.exists());
        owned_file_uninstall(&t, &path, marker).expect("uninstall is idempotent");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn qoder_config_dir_controls_local_hook_lifecycle() {
        const CASE_ENV: &str = "TTY7_TEST_QODER_CONFIG_CASE";
        const ROOT_ENV: &str = "TTY7_TEST_QODER_CONFIG_ROOT";
        let Ok(case) = std::env::var(CASE_ENV) else {
            // Each case gets its own environment, without changing the one
            // shared by the other tests or touching the user's settings.
            for case in ["override", "empty", "unset"] {
                let sandbox = tempfile::tempdir().unwrap();
                let mut child = std::process::Command::new(std::env::current_exe().unwrap());
                child
                    .args([
                        "--exact",
                        "core::agent_hooks::tests::qoder_config_dir_controls_local_hook_lifecycle",
                        "--nocapture",
                    ])
                    .env(CASE_ENV, case)
                    .env(ROOT_ENV, sandbox.path());
                match case {
                    "override" => {
                        child.env("QODER_CONFIG_DIR", sandbox.path().join("custom config"))
                    }
                    "empty" => child.env("QODER_CONFIG_DIR", ""),
                    _ => child.env_remove("QODER_CONFIG_DIR"),
                };
                let output = crate::core::proc::output_within(
                    crate::core::proc::hide_console(&mut child),
                    std::time::Duration::from_secs(30),
                )
                .expect("run the isolated Qoder hook test");
                assert!(
                    output.status.success(),
                    "{case}:\n{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr),
                );
            }
            return;
        };

        let root = PathBuf::from(std::env::var_os(ROOT_ENV).unwrap());
        let host = local_host();
        let target = HookTarget {
            host: &*host,
            home: root.join("home"),
            exe: std::env::current_exe().unwrap(),
        };
        let default_settings = target.home.join(".qoder").join("settings.json");
        let custom_settings = root.join("custom config").join("settings.json");
        let (settings, untouched) = if case == "override" {
            (&custom_settings, &default_settings)
        } else {
            (&default_settings, &custom_settings)
        };
        let user_config = serde_json::json!({
            "model": "qoder-test",
            "hooks": {
                "Stop": [{ "hooks": [{ "type": "command", "command": "echo user-hook" }] }]
            }
        });
        for path in [settings, untouched] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, user_config.to_string()).unwrap();
        }

        let agent = HookAgent::QoderCLI;
        assert_eq!(agent.target_path(&target), *settings);
        let remote_host = FakeRemote::shared();
        let remote = HookTarget::remote(&*remote_host, PathBuf::from("/home/me"));
        assert_eq!(
            agent.target_path(&remote),
            PathBuf::from("/home/me/.qoder/settings.json"),
            "a local override must not redirect remote hooks"
        );

        assert_eq!(hooks_state(&target, agent), HooksState::NotInstalled);
        assert_eq!(
            install_hooks(&target, agent).unwrap(),
            HookOutcome::Installed
        );
        assert_eq!(hooks_state(&target, agent), HooksState::Installed);
        assert!(
            std::fs::read_to_string(settings)
                .unwrap()
                .contains("agent-hook qodercli")
        );
        assert_eq!(
            uninstall_hooks(&target, agent).unwrap(),
            HookOutcome::Removed
        );
        assert_eq!(hooks_state(&target, agent), HooksState::NotInstalled);
        for path in [settings, untouched] {
            let actual: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(actual, user_config, "{}", path.display());
        }
    }

    #[test]
    fn qoder_cn_config_dir_controls_local_hook_lifecycle() {
        const CASE_ENV: &str = "TTY7_TEST_QODER_CN_CONFIG_CASE";
        const ROOT_ENV: &str = "TTY7_TEST_QODER_CN_CONFIG_ROOT";
        let Ok(case) = std::env::var(CASE_ENV) else {
            for case in ["override", "empty", "unset"] {
                let sandbox = tempfile::tempdir().unwrap();
                let mut child = std::process::Command::new(std::env::current_exe().unwrap());
                child
                    .args([
                        "--exact",
                        "core::agent_hooks::tests::qoder_cn_config_dir_controls_local_hook_lifecycle",
                        "--nocapture",
                    ])
                    .env(CASE_ENV, case)
                    .env(ROOT_ENV, sandbox.path());
                match case {
                    "override" => {
                        child.env("QODERCN_CONFIG_DIR", sandbox.path().join("custom config"))
                    }
                    "empty" => child.env("QODERCN_CONFIG_DIR", ""),
                    _ => child.env_remove("QODERCN_CONFIG_DIR"),
                };
                let output = crate::core::proc::output_within(
                    crate::core::proc::hide_console(&mut child),
                    std::time::Duration::from_secs(30),
                )
                .expect("run the isolated Qoder CN hook test");
                assert!(
                    output.status.success(),
                    "{case}:\n{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr),
                );
            }
            return;
        };

        let root = PathBuf::from(std::env::var_os(ROOT_ENV).unwrap());
        let host = local_host();
        let target = HookTarget {
            host: &*host,
            home: root.join("home"),
            exe: std::env::current_exe().unwrap(),
        };
        let default_settings = target.home.join(".qoder-cn").join("settings.json");
        let custom_settings = root.join("custom config").join("settings.json");
        let (settings, untouched) = if case == "override" {
            (&custom_settings, &default_settings)
        } else {
            (&default_settings, &custom_settings)
        };
        let user_config = serde_json::json!({
            "model": "qoder-cn-test",
            "hooks": {
                "Stop": [{ "hooks": [{ "type": "command", "command": "echo user-hook" }] }]
            }
        });
        for path in [settings, untouched] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, user_config.to_string()).unwrap();
        }

        let agent = HookAgent::QoderCLICn;
        assert_eq!(agent.target_path(&target), *settings);
        let remote_host = FakeRemote::shared();
        let remote = HookTarget::remote(&*remote_host, PathBuf::from("/home/me"));
        assert_eq!(
            agent.target_path(&remote),
            PathBuf::from("/home/me/.qoder-cn/settings.json"),
            "a local override must not redirect remote hooks"
        );

        assert_eq!(hooks_state(&target, agent), HooksState::NotInstalled);
        assert_eq!(
            install_hooks(&target, agent).unwrap(),
            HookOutcome::Installed
        );
        assert_eq!(hooks_state(&target, agent), HooksState::Installed);
        assert!(
            std::fs::read_to_string(settings)
                .unwrap()
                .contains("agent-hook qoderclicn")
        );
        assert_eq!(
            uninstall_hooks(&target, agent).unwrap(),
            HookOutcome::Removed
        );
        assert_eq!(hooks_state(&target, agent), HooksState::NotInstalled);
        for path in [settings, untouched] {
            let actual: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(actual, user_config, "{}", path.display());
        }
    }

    #[test]
    fn codebuddy_config_dir_controls_local_hook_lifecycle() {
        const CASE_ENV: &str = "TTY7_TEST_CODEBUDDY_CONFIG_CASE";
        const ROOT_ENV: &str = "TTY7_TEST_CODEBUDDY_CONFIG_ROOT";
        let Ok(case) = std::env::var(CASE_ENV) else {
            // Each case gets its own environment, without changing the one
            // shared by the other tests or touching the user's settings.
            for case in ["override", "blank", "unset"] {
                let sandbox = tempfile::tempdir().unwrap();
                let mut child = std::process::Command::new(std::env::current_exe().unwrap());
                child
                    .args([
                        "--exact",
                        "core::agent_hooks::tests::codebuddy_config_dir_controls_local_hook_lifecycle",
                        "--nocapture",
                    ])
                    .env(CASE_ENV, case)
                    .env(ROOT_ENV, sandbox.path());
                match case {
                    "override" => {
                        child.env("CODEBUDDY_CONFIG_DIR", sandbox.path().join("custom config"))
                    }
                    // CodeBuddy trims the value, so whitespace is as unset as empty.
                    "blank" => child.env("CODEBUDDY_CONFIG_DIR", "  "),
                    _ => child.env_remove("CODEBUDDY_CONFIG_DIR"),
                };
                let output = crate::core::proc::output_within(
                    crate::core::proc::hide_console(&mut child),
                    std::time::Duration::from_secs(30),
                )
                .expect("run the isolated CodeBuddy hook test");
                assert!(
                    output.status.success(),
                    "{case}:\n{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr),
                );
            }
            return;
        };

        let root = PathBuf::from(std::env::var_os(ROOT_ENV).unwrap());
        let host = local_host();
        let target = HookTarget {
            host: &*host,
            home: root.join("home"),
            exe: std::env::current_exe().unwrap(),
        };
        let default_settings = target.home.join(".codebuddy").join("settings.json");
        let custom_settings = root.join("custom config").join("settings.json");
        let (settings, untouched) = if case == "override" {
            (&custom_settings, &default_settings)
        } else {
            (&default_settings, &custom_settings)
        };
        let user_config = serde_json::json!({
            "model": "codebuddy-test",
            "hooks": {
                "Stop": [{ "hooks": [{ "type": "command", "command": "echo user-hook" }] }]
            }
        });
        for path in [settings, untouched] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, user_config.to_string()).unwrap();
        }

        let agent = HookAgent::CodeBuddy;
        assert_eq!(agent.target_path(&target), *settings);
        let remote_host = FakeRemote::shared();
        let remote = HookTarget::remote(&*remote_host, PathBuf::from("/home/me"));
        assert_eq!(
            agent.target_path(&remote),
            PathBuf::from("/home/me/.codebuddy/settings.json"),
            "a local override must not redirect remote hooks"
        );

        assert_eq!(hooks_state(&target, agent), HooksState::NotInstalled);
        assert_eq!(
            install_hooks(&target, agent).unwrap(),
            HookOutcome::Installed
        );
        assert_eq!(hooks_state(&target, agent), HooksState::Installed);
        assert!(
            std::fs::read_to_string(settings)
                .unwrap()
                .contains("agent-hook codebuddy")
        );
        assert_eq!(
            uninstall_hooks(&target, agent).unwrap(),
            HookOutcome::Removed
        );
        assert_eq!(hooks_state(&target, agent), HooksState::NotInstalled);
        for path in [settings, untouched] {
            let actual: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(actual, user_config, "{}", path.display());
        }
    }

    /// Crush's hook map is one list under `hooks.PreToolUse` like Claude's, but
    /// each entry carries `command` and `matcher` directly instead of wrapping
    /// them in a nested `hooks` array. The merge has to write the flat shape and
    /// still leave a user's own hooks and the rest of `crush.json` alone.
    #[test]
    fn crush_installs_a_flat_hook_and_preserves_user_entries() {
        let host = FakeRemote::shared();
        let base = std::env::temp_dir().join(format!("tty7-crush-hooks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let target = HookTarget::remote(&*host, base.clone());
        let config = HookAgent::Crush.target_path(&target);
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        let user_config = serde_json::json!({
            "model": "crush-test",
            "hooks": {
                "PreToolUse": [
                    { "matcher": "^bash$", "command": "echo user-hook", "timeout": 5 }
                ]
            }
        });
        std::fs::write(&config, serde_json::to_string_pretty(&user_config).unwrap()).unwrap();

        assert_eq!(
            hooks_state(&target, HookAgent::Crush),
            HooksState::NotInstalled
        );
        install_hooks(&target, HookAgent::Crush).expect("install succeeds");
        assert_eq!(
            hooks_state(&target, HookAgent::Crush),
            HooksState::Installed
        );
        install_hooks(&target, HookAgent::Crush).expect("re-install succeeds");

        let merged: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        assert_eq!(merged["model"], "crush-test");
        let entries = merged["hooks"]["PreToolUse"].as_array().unwrap();
        let ours: Vec<&serde_json::Value> = entries
            .iter()
            .filter(|e| {
                e.get("command")
                    .and_then(|c| c.as_str())
                    .is_some_and(|c| c.contains("agent-hook crush"))
            })
            .collect();
        assert_eq!(ours.len(), 1, "exactly one tty7 entry after two installs");
        assert_eq!(
            ours[0]["command"].as_str(),
            Some(
                target
                    .hook_command(HookAgent::Crush, "tool-complete")
                    .as_str()
            ),
            "the entry is flat and names the tool-complete emitter"
        );
        assert!(
            ours[0].get("hooks").is_none(),
            "Crush does not nest a hooks array inside the entry"
        );
        assert!(
            entries.iter().any(|e| e
                .get("command")
                .and_then(|c| c.as_str())
                .is_some_and(|c| c.contains("user-hook"))),
            "the user's own PreToolUse hook survives"
        );

        assert_eq!(
            uninstall_hooks(&target, HookAgent::Crush).unwrap(),
            HookOutcome::Removed
        );
        assert_eq!(
            hooks_state(&target, HookAgent::Crush),
            HooksState::NotInstalled
        );
        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        assert_eq!(
            after, user_config,
            "uninstall restores the user's file exactly"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn crush_global_config_controls_local_hook_lifecycle() {
        const CASE_ENV: &str = "TTY7_TEST_CRUSH_CONFIG_CASE";
        const ROOT_ENV: &str = "TTY7_TEST_CRUSH_CONFIG_ROOT";
        let Ok(case) = std::env::var(CASE_ENV) else {
            // Each case gets its own environment, without changing the one
            // shared by the other tests or touching the user's settings.
            for case in ["override", "empty", "unset"] {
                let sandbox = tempfile::tempdir().unwrap();
                let mut child = std::process::Command::new(std::env::current_exe().unwrap());
                child
                    .args([
                        "--exact",
                        "core::agent_hooks::tests::crush_global_config_controls_local_hook_lifecycle",
                        "--nocapture",
                    ])
                    .env(CASE_ENV, case)
                    .env(ROOT_ENV, sandbox.path())
                    // `crush_settings_path` falls back to `$XDG_CONFIG_HOME`
                    // before the sandbox home, and CI exports it. Neutralise it
                    // so the default lands under the home this test owns.
                    .env_remove("XDG_CONFIG_HOME");
                match case {
                    "override" => {
                        child.env("CRUSH_GLOBAL_CONFIG", sandbox.path().join("custom config"))
                    }
                    "empty" => child.env("CRUSH_GLOBAL_CONFIG", ""),
                    _ => child.env_remove("CRUSH_GLOBAL_CONFIG"),
                };
                let output = crate::core::proc::output_within(
                    crate::core::proc::hide_console(&mut child),
                    std::time::Duration::from_secs(30),
                )
                .expect("run the isolated Crush hook test");
                assert!(
                    output.status.success(),
                    "{case}:\n{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr),
                );
            }
            return;
        };

        let root = PathBuf::from(std::env::var_os(ROOT_ENV).unwrap());
        let host = local_host();
        let target = HookTarget {
            host: &*host,
            home: root.join("home"),
            exe: std::env::current_exe().unwrap(),
        };
        let default_config = target.home.join(".config").join("crush").join("crush.json");
        let custom_config = root.join("custom config").join("crush.json");
        let (config, untouched) = if case == "override" {
            (&custom_config, &default_config)
        } else {
            (&default_config, &custom_config)
        };
        let user_config = serde_json::json!({
            "model": "crush-test",
            "hooks": {
                "PreToolUse": [
                    { "command": "echo user-hook" }
                ]
            }
        });
        for path in [config, untouched] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, serde_json::to_string(&user_config).unwrap()).unwrap();
        }

        let agent = HookAgent::Crush;
        assert_eq!(agent.target_path(&target), *config);
        let remote_host = FakeRemote::shared();
        let remote = HookTarget::remote(&*remote_host, PathBuf::from("/home/me"));
        assert_eq!(
            agent.target_path(&remote),
            PathBuf::from("/home/me/.config/crush/crush.json"),
            "a local override must not redirect remote hooks"
        );

        assert_eq!(hooks_state(&target, agent), HooksState::NotInstalled);
        assert_eq!(
            install_hooks(&target, agent).unwrap(),
            HookOutcome::Installed
        );
        assert_eq!(hooks_state(&target, agent), HooksState::Installed);
        assert!(
            std::fs::read_to_string(config)
                .unwrap()
                .contains("agent-hook crush")
        );
        assert_eq!(
            uninstall_hooks(&target, agent).unwrap(),
            HookOutcome::Removed
        );
        assert_eq!(hooks_state(&target, agent), HooksState::NotInstalled);
        for path in [config, untouched] {
            let actual: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(actual, user_config, "{}", path.display());
        }
    }

    #[test]
    fn install_is_idempotent_and_preserves_user_hooks() {
        let dir = std::env::temp_dir().join(format!("tty7-hooks-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let settings = dir.join("settings.json");
        std::fs::write(
            &settings,
            serde_json::json!({
                "model": "opus",
                "hooks": {
                    "Stop": [{ "hooks": [{ "type": "command", "command": "afplay ding.aiff" }] }]
                }
            })
            .to_string(),
        )
        .unwrap();
        unsafe { std::env::set_var("CLAUDE_CONFIG_DIR", &dir) };

        let host = local_host();
        let t = HookTarget::local(&*host).expect("home resolves in tests");
        let remote_host = FakeRemote::shared();
        let remote = HookTarget::remote(&*remote_host, PathBuf::from("/home/me"));
        assert_eq!(
            HookAgent::Claude.target_path(&remote),
            PathBuf::from("/home/me/.claude/settings.json")
        );

        assert_eq!(hooks_state(&t, HookAgent::Claude), HooksState::NotInstalled);
        install_hooks(&t, HookAgent::Claude).expect("install succeeds");
        assert_eq!(hooks_state(&t, HookAgent::Claude), HooksState::Installed);

        install_hooks(&t, HookAgent::Claude).expect("re-install succeeds");
        let root: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
        assert_eq!(root["model"], "opus");
        let stop = root["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(
            stop.iter()
                .filter(|m| marker_command(m, "agent-hook claude").is_some())
                .count(),
            1,
            "exactly one tty7 entry after two installs"
        );
        assert!(
            stop.iter()
                .any(|m| m.to_string().contains("afplay ding.aiff")),
            "the user's own Stop hook survives"
        );
        for (event, _) in CLAUDE_HOOK_EVENTS {
            assert!(
                root["hooks"][*event]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|m| marker_command(m, "agent-hook claude").is_some()),
                "{event} carries the tty7 hook"
            );
        }

        let healthy = std::fs::read_to_string(&settings).unwrap();
        std::fs::write(
            &settings,
            healthy.replace("agent-hook claude stop", "agent-hook claude stop --stale"),
        )
        .unwrap();
        assert_eq!(hooks_state(&t, HookAgent::Claude), HooksState::Outdated);
        install_hooks(&t, HookAgent::Claude).expect("reinstall over an outdated entry succeeds");
        assert_eq!(hooks_state(&t, HookAgent::Claude), HooksState::Installed);

        uninstall_hooks(&t, HookAgent::Claude).expect("uninstall succeeds");
        assert_eq!(hooks_state(&t, HookAgent::Claude), HooksState::NotInstalled);
        let root: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
        assert_eq!(root["model"], "opus");
        let stop = root["hooks"]["Stop"].as_array().unwrap();
        assert!(
            stop.iter()
                .any(|m| m.to_string().contains("afplay ding.aiff")),
            "the user's own Stop hook survives uninstall"
        );
        assert!(
            root["hooks"].get("SessionStart").is_none(),
            "an event list that held only the tty7 hook is dropped"
        );
        uninstall_hooks(&t, HookAgent::Claude).expect("uninstall is idempotent");

        unsafe { std::env::remove_var("CLAUDE_CONFIG_DIR") };
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A Codex moved to `CODEX_HOME` reads its hooks from there, and a
    /// `hooks.json` under `~/.codex` is one it never looks at.
    #[test]
    fn codex_hooks_live_in_codex_home_when_it_is_set() {
        let dir = std::env::temp_dir().join(format!("tty7-codex-home-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        unsafe { std::env::set_var("CODEX_HOME", &dir) };

        let host = local_host();
        let t = HookTarget::local(&*host).expect("home resolves in tests");
        assert_eq!(HookAgent::Codex.target_path(&t), dir.join("hooks.json"));
        assert_eq!(hooks_state(&t, HookAgent::Codex), HooksState::NotInstalled);
        let remote_host = FakeRemote::shared();
        let remote = HookTarget::remote(&*remote_host, PathBuf::from("/home/me"));
        assert_eq!(
            HookAgent::Codex.target_path(&remote),
            PathBuf::from("/home/me/.codex/hooks.json"),
            "a local CODEX_HOME says nothing about a remote machine"
        );

        unsafe { std::env::remove_var("CODEX_HOME") };
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A Gemini CLI moved to `GEMINI_CLI_HOME` keeps its `.gemini` directory
    /// there, and `~/.gemini/settings.json` is a file it never reads.
    #[test]
    fn gemini_hooks_live_under_gemini_cli_home_when_it_is_set() {
        let dir =
            std::env::temp_dir().join(format!("tty7-gemini-home-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        unsafe { std::env::set_var("GEMINI_CLI_HOME", &dir) };

        let host = local_host();
        let t = HookTarget::local(&*host).expect("home resolves in tests");
        assert_eq!(
            HookAgent::Gemini.target_path(&t),
            dir.join(".gemini").join("settings.json")
        );
        assert_eq!(hooks_state(&t, HookAgent::Gemini), HooksState::NotInstalled);
        let remote_host = FakeRemote::shared();
        let remote = HookTarget::remote(&*remote_host, PathBuf::from("/home/me"));
        assert_eq!(
            HookAgent::Gemini.target_path(&remote),
            PathBuf::from("/home/me/.gemini/settings.json"),
            "a local GEMINI_CLI_HOME says nothing about a remote machine"
        );

        unsafe { std::env::remove_var("GEMINI_CLI_HOME") };
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Kimi's hooks share `config.toml` with the user's providers and models,
    /// so the merge must leave everything that is not ours — including
    /// comments and formatting — byte-for-byte alone.
    #[test]
    fn kimi_install_preserves_the_user_s_config_toml() {
        let dir = std::env::temp_dir().join(format!("tty7-kimi-hooks-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("config.toml");
        let user_half = concat!(
            "# my providers\n",
            "default_model = \"kimi-k2\"\n",
            "\n",
            "[[hooks]]\n",
            "event = \"Stop\"\n",
            "command = \"afplay ding.aiff\"\n",
        );
        std::fs::write(&config, user_half).unwrap();
        unsafe { std::env::set_var("KIMI_CODE_HOME", &dir) };

        let host = local_host();
        let t = HookTarget::local(&*host).expect("home resolves in tests");
        assert_eq!(HookAgent::Kimi.target_path(&t), config);

        assert_eq!(hooks_state(&t, HookAgent::Kimi), HooksState::NotInstalled);
        install_hooks(&t, HookAgent::Kimi).expect("install succeeds");
        assert_eq!(hooks_state(&t, HookAgent::Kimi), HooksState::Installed);
        install_hooks(&t, HookAgent::Kimi).expect("re-install succeeds");

        let written = std::fs::read_to_string(&config).unwrap();
        assert!(
            written.starts_with(user_half),
            "the user's half of config.toml — comment included — survives untouched"
        );
        let doc: toml_edit::DocumentMut = written.parse().expect("still valid TOML");
        let hooks = doc["hooks"].as_array_of_tables().unwrap();
        assert_eq!(
            hooks
                .iter()
                .filter(|e| toml_command_is_marked(e, "agent-hook kimi"))
                .count(),
            KIMI_HOOK_EVENTS.len(),
            "exactly one tty7 entry per event after two installs"
        );
        for (event, _) in KIMI_HOOK_EVENTS {
            assert!(
                hooks.iter().any(|e| {
                    toml_command_is_marked(e, "agent-hook kimi")
                        && e.get("event").and_then(|v| v.as_str()) == Some(*event)
                }),
                "{event} carries the tty7 hook"
            );
        }

        let healthy = std::fs::read_to_string(&config).unwrap();
        std::fs::write(
            &config,
            healthy.replace("agent-hook kimi stop", "agent-hook kimi stop --stale"),
        )
        .unwrap();
        assert_eq!(hooks_state(&t, HookAgent::Kimi), HooksState::Outdated);
        install_hooks(&t, HookAgent::Kimi).expect("reinstall over an outdated entry succeeds");
        assert_eq!(hooks_state(&t, HookAgent::Kimi), HooksState::Installed);

        uninstall_hooks(&t, HookAgent::Kimi).expect("uninstall succeeds");
        assert_eq!(hooks_state(&t, HookAgent::Kimi), HooksState::NotInstalled);
        let after = std::fs::read_to_string(&config).unwrap();
        assert!(
            after.contains("afplay ding.aiff"),
            "the user's own Stop hook survives uninstall"
        );
        assert!(!after.contains("agent-hook kimi"));
        uninstall_hooks(&t, HookAgent::Kimi).expect("uninstall is idempotent");

        std::fs::write(&config, "not = valid = toml").unwrap();
        assert!(
            install_hooks(&t, HookAgent::Kimi).is_err(),
            "a config.toml that does not parse is left alone"
        );
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            "not = valid = toml",
            "and is not rewritten on the way out"
        );
        assert!(
            uninstall_hooks(&t, HookAgent::Kimi).is_err(),
            "uninstall refuses the same file"
        );
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            "not = valid = toml"
        );

        unsafe { std::env::remove_var("KIMI_CODE_HOME") };
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `config.toml` that parses but spells `hooks` as something other than
    /// an array of tables is a file we do not understand. Every one of these
    /// must come back as a refusal with the file untouched — the one thing
    /// that must never happen to the file holding the user's API keys is a
    /// silent rewrite.
    #[test]
    fn kimi_refuses_a_hooks_key_of_the_wrong_toml_type() {
        let host = FakeRemote::shared();
        let base = std::env::temp_dir().join(format!("tty7-kimi-shapes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        for (name, text) in [
            ("a_string", "hooks = \"nope\"\n"),
            ("a_table", "[hooks]\nfoo = 1\n"),
            (
                "an_inline_array",
                "hooks = [{ event = \"Stop\", command = \"afplay a.aiff\" }]\n",
            ),
        ] {
            let home = base.join(name);
            let t = HookTarget::remote(&*host, home.clone());
            let config = HookAgent::Kimi.target_path(&t);
            std::fs::create_dir_all(config.parent().unwrap()).unwrap();
            std::fs::write(&config, text).unwrap();

            assert_eq!(
                hooks_state(&t, HookAgent::Kimi),
                HooksState::NotInstalled,
                "{name}: nothing of ours is in there"
            );
            assert!(
                install_hooks(&t, HookAgent::Kimi).is_err(),
                "{name}: install refuses"
            );
            assert_eq!(
                uninstall_hooks(&t, HookAgent::Kimi).unwrap(),
                HookOutcome::NoTty7Hooks,
                "{name}: uninstall finds nothing of ours"
            );
            assert_eq!(
                std::fs::read_to_string(&config).unwrap(),
                text,
                "{name}: the file is byte-for-byte what it was"
            );
        }

        // `hooks = []` is the one shape that carries no configuration at all,
        // so it is promoted instead of refused.
        let home = base.join("an_empty_array");
        let t = HookTarget::remote(&*host, home.clone());
        let config = HookAgent::Kimi.target_path(&t);
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, "model = \"k2\"\nhooks = []\n").unwrap();
        install_hooks(&t, HookAgent::Kimi).expect("an empty inline array is promoted, not refused");
        assert_eq!(hooks_state(&t, HookAgent::Kimi), HooksState::Installed);
        let written = std::fs::read_to_string(&config).unwrap();
        assert!(written.starts_with("model = \"k2\"\n"), "{written}");
        assert!(!written.contains("hooks = []"), "{written}");
        assert_eq!(
            uninstall_hooks(&t, HookAgent::Kimi).unwrap(),
            HookOutcome::Removed
        );
        assert!(
            !std::fs::read_to_string(&config).unwrap().contains("hooks"),
            "the key goes when the last entry in it does"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// The rest of the TOML merge contract: a file that does not exist yet, a
    /// second install that changes nothing, entries a hand-edit has mangled,
    /// and an uninstall that has to thread its removals between the user's own
    /// entries and the tables that follow them.
    #[test]
    fn kimi_toml_merge_holds_up_across_the_awkward_shapes() {
        let host = FakeRemote::shared();
        let base = std::env::temp_dir().join(format!("tty7-kimi-merge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let marker = "agent-hook kimi";

        // Nothing there at all: install creates the directory and the file.
        let t = HookTarget::remote(&*host, base.join("fresh"));
        let config = HookAgent::Kimi.target_path(&t);
        assert!(!config.exists());
        assert_eq!(hooks_state(&t, HookAgent::Kimi), HooksState::NotInstalled);
        assert_eq!(
            uninstall_hooks(&t, HookAgent::Kimi).unwrap(),
            HookOutcome::NothingInstalled,
            "there is no file to take anything out of"
        );
        install_hooks(&t, HookAgent::Kimi).expect("install writes a fresh config.toml");
        assert_eq!(hooks_state(&t, HookAgent::Kimi), HooksState::Installed);
        let once = std::fs::read_to_string(&config).unwrap();
        install_hooks(&t, HookAgent::Kimi).expect("re-install succeeds");
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            once,
            "a second install is byte-for-byte the first — no churn, no growth"
        );

        // A hand-edit that drops `event` leaves an entry that is ours and is
        // broken. That is Outdated, not NotInstalled: `refresh_hooks` only
        // ever revisits Outdated, so anything else hides the damage.
        let mangled = once.replacen("event = \"SessionStart\"\n", "", 1);
        assert_ne!(mangled, once);
        std::fs::write(&config, &mangled).unwrap();
        assert_eq!(hooks_state(&t, HookAgent::Kimi), HooksState::Outdated);
        install_hooks(&t, HookAgent::Kimi).expect("install repairs it");
        assert_eq!(hooks_state(&t, HookAgent::Kimi), HooksState::Installed);
        assert_eq!(std::fs::read_to_string(&config).unwrap(), once);

        // One marked entry too many is Outdated too, and install prunes it.
        // This one has no `event` at all, so counting only the entries that
        // still name one would find the full roster and call it Installed
        // while a broken ninth entry sat there.
        let mut extra = std::fs::read_to_string(&config).unwrap();
        extra.push_str("\n[[hooks]]\ncommand = \"tty7 agent-hook kimi stop\"\n");
        std::fs::write(&config, &extra).unwrap();
        assert_eq!(hooks_state(&t, HookAgent::Kimi), HooksState::Outdated);
        install_hooks(&t, HookAgent::Kimi).expect("install prunes the stray");
        assert_eq!(hooks_state(&t, HookAgent::Kimi), HooksState::Installed);
        let doc: toml_edit::DocumentMut =
            std::fs::read_to_string(&config).unwrap().parse().unwrap();
        assert_eq!(
            doc["hooks"]
                .as_array_of_tables()
                .unwrap()
                .iter()
                .filter(|e| toml_command_is_marked(e, marker))
                .count(),
            KIMI_HOOK_EVENTS.len()
        );

        // The user's own entry comes first and another table follows ours:
        // uninstall has to take out the middle and leave both ends alone.
        let t = HookTarget::remote(&*host, base.join("sandwich"));
        let config = HookAgent::Kimi.target_path(&t);
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        let user_half = concat!(
            "# mine\n",
            "[[hooks]]\n",
            "event = \"Stop\"\n",
            "command = \"afplay a.aiff\"  # ding\n",
            "\n",
            "[providers.moonshot]\n",
            "api_key = \"secret\"\n",
        );
        std::fs::write(&config, user_half).unwrap();
        install_hooks(&t, HookAgent::Kimi).expect("install");
        assert_eq!(hooks_state(&t, HookAgent::Kimi), HooksState::Installed);
        let merged = std::fs::read_to_string(&config).unwrap();
        assert!(
            merged.starts_with(
                "# mine\n[[hooks]]\nevent = \"Stop\"\ncommand = \"afplay a.aiff\"  # ding\n"
            ),
            "the user's entry and its trailing comment come through verbatim:\n{merged}"
        );
        assert!(merged.contains("[providers.moonshot]\napi_key = \"secret\"\n"));
        assert_eq!(
            uninstall_hooks(&t, HookAgent::Kimi).unwrap(),
            HookOutcome::Removed
        );
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            user_half,
            "uninstall puts the file back exactly as the user left it"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Kimi's `Stop` does not fire when the user interrupts a turn or when one
    /// dies on an error, so the pane would sit on "working" forever without
    /// the two events that do.
    #[test]
    fn kimi_reports_every_way_a_turn_ends() {
        for event in ["Stop", "Interrupt", "StopFailure"] {
            assert_eq!(
                KIMI_HOOK_EVENTS
                    .iter()
                    .find(|(hook_event, _)| *hook_event == event)
                    .map(|(_, tty7_event)| *tty7_event),
                Some("stop"),
                "{event} has to end the turn like Stop does"
            );
        }
        assert!(
            !KIMI_HOOK_EVENTS
                .iter()
                .any(|(hook_event, _)| *hook_event == "Notification"),
            "Notification fires for background-task chatter and would strand the pane on waiting"
        );
    }
}
