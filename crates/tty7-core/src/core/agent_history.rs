//! Past coding-agent sessions on this computer, read off the agents' own
//! history files, so one can be picked and resumed.
//!
//! Only the ends of each file are read: the head carries where the session
//! ran and what it was first asked, the tail the title the agent last gave
//! it. A transcript runs to megabytes, and reading the whole of hundreds of
//! them to list their names would make opening the list the slow part.
//!
//! Parsed files are remembered by path, size and modification time, so after
//! the first scan only the sessions that moved are read again.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::core::cli_agent::CLIAgent;

/// How many sessions are listed, newest first. Past this the list is a
/// search target, not something to scroll, and older sessions are rarely
/// worth resuming.
const MAX_SESSIONS: usize = 500;

/// How much of a file's head and tail is read.
const HEAD_BYTES: u64 = 64 * 1024;
const TAIL_BYTES: u64 = 128 * 1024;

/// How much of a prompt a title keeps.
const TITLE_CHARS: usize = 120;

/// Crosses the control protocol: a remote workspace's server scans its own
/// machine and sends back what it found.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PastSession {
    pub agent: CLIAgent,
    pub id: String,
    /// Where it ran — where it has to be resumed, since agents key their
    /// history by directory.
    pub cwd: Option<PathBuf>,
    pub title: String,
    pub branch: Option<String>,
    /// Last written, in Unix seconds.
    pub updated: u64,
}

/// An exact session on one host. A directory alone cannot identify a chat.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionKey {
    pub agent: CLIAgent,
    pub id: String,
}

// Cache locations, not titles: renames and appended transcript records must
// still be read. The roots are part of the key so different configurations
// never share a session's file.
fn title_session(roots: &Roots, key: &SessionKey) -> Option<PastSession> {
    static PATHS: LazyLock<Mutex<HashMap<(PathBuf, String), PathBuf>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let root = match key.agent {
        CLIAgent::Codex => &roots.codex,
        CLIAgent::Claude => &roots.claude,
        _ => return None,
    };
    let cache_key = (root.clone(), session_key(key.agent, &key.id));
    let mut paths = PATHS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(path) = paths.get(&cache_key)
        && let Ok(meta) = std::fs::metadata(path)
        && meta.is_file()
        && let Some(session) =
            read(&found(key.agent, path.clone(), &meta)).filter(|s| s.id == key.id)
    {
        return Some(session);
    }
    paths.remove(&cache_key);
    let mut files = match key.agent {
        CLIAgent::Codex => codex_files(root),
        _ => claude_files(&root.join("projects"), key.agent),
    };
    let stem = if key.agent == CLIAgent::Codex {
        format!("-{}", key.id)
    } else {
        key.id.clone()
    };
    files.retain(|f| {
        f.path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| {
                if key.agent == CLIAgent::Codex {
                    s.ends_with(&stem)
                } else {
                    s == stem
                }
            })
    });
    files.sort_by_key(|f| std::cmp::Reverse(f.modified));
    let (file, session) = files.into_iter().find_map(|file| {
        read(&file)
            .filter(|s| s.id == key.id)
            .map(|session| (file, session))
    })?;
    if paths.len() >= MAX_SESSIONS {
        paths.clear();
    }
    paths.insert(cache_key, file.path.clone());
    Some(session)
}

/// Read a live session's name without the recent-history list's size limit.
pub fn session_title(roots: &Roots, key: &SessionKey) -> Option<String> {
    if key.id.trim().is_empty() {
        return None;
    }
    let title = match key.agent {
        CLIAgent::Codex => {
            if let Some(title) = codex_thread_names(&roots.codex)
                .get(&key.id)
                .filter(|title| !title.trim().is_empty())
            {
                return Some(title.trim().to_string());
            }
            title_session(roots, key)?.title
        }
        CLIAgent::Claude => title_session(roots, key)?.title,
        CLIAgent::OpenCode => opencode_dbs(roots).into_iter().find_map(|db| {
            let conn = open_read_only(&db)?;
            let title = conn
                .query_row(
                    "SELECT title FROM session WHERE id = ?1 \
                     AND parent_id IS NULL AND time_archived IS NULL",
                    [&key.id],
                    |row| row.get::<_, Option<String>>(0),
                )
                .ok()?;
            opencode_title(&conn, &key.id, title)
        })?,
        CLIAgent::Antigravity => {
            let conn = open_read_only(&roots.antigravity.join("conversation_summaries.db"))?;
            match conn.query_row(
                "SELECT title, preview FROM conversation_summaries WHERE conversation_id = ?1",
                [&key.id],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                    ))
                },
            ) {
                Ok((title, preview)) => title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| preview.as_deref().map(str::trim).filter(|s| !s.is_empty()))
                    .map(str::to_string)?,
                Err(_) => conn
                    .query_row(
                        "SELECT title FROM conversation_summaries WHERE conversation_id = ?1",
                        [&key.id],
                        |row| row.get::<_, Option<String>>(0),
                    )
                    .ok()??,
            }
        }
        _ => return None,
    };
    let title = title.trim();
    (!title.is_empty()).then(|| title.to_string())
}

/// Read the latest non-sidechain assistant reply for `key`, when the agent
/// writes a structured transcript on disk. Returns `None` for agents without a
/// supported transcript format so callers can fall back to terminal output.
pub fn latest_assistant_reply(roots: &Roots, key: &SessionKey) -> Option<String> {
    if key.id.trim().is_empty() {
        return None;
    }
    match key.agent {
        CLIAgent::Claude => {
            latest_claude_reply(&roots.claude.join("projects"), CLIAgent::Claude, &key.id)
        }
        CLIAgent::QoderCLI => {
            latest_claude_reply(&roots.qoder.join("projects"), CLIAgent::QoderCLI, &key.id)
        }
        CLIAgent::QoderCLICn => latest_claude_reply(
            &roots.qoder_cn.join("projects"),
            CLIAgent::QoderCLICn,
            &key.id,
        ),
        CLIAgent::CodeBuddy => latest_claude_reply(
            &roots.codebuddy.join("projects"),
            CLIAgent::CodeBuddy,
            &key.id,
        ),
        CLIAgent::Codex => {
            let suffix = format!("-{}", key.id);
            let mut files: Vec<_> = codex_files(&roots.codex)
                .into_iter()
                .filter(|file| {
                    file.path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .is_some_and(|s| s.ends_with(&suffix))
                })
                .collect();
            files.sort_by_key(|file| std::cmp::Reverse(file.modified));
            let file = files.into_iter().next()?;
            read_reply_with_fallback(&file.path, file.len, codex_latest_reply)
        }
        CLIAgent::OpenCode => latest_opencode_reply(roots, &key.id),
        CLIAgent::Pi => latest_pi_reply(roots, &key.id),
        _ => None,
    }
}

/// Distilled user instructions and assistant conclusions extracted read-only
/// from a session's transcript for independent review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionContextSnapshot {
    pub user_prompts: Vec<String>,
    pub assistant_replies: Vec<String>,
}

impl SessionContextSnapshot {
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        if !self.user_prompts.is_empty() {
            out.push_str("### 用户指令脉络\n\n");
            for (idx, prompt) in self.user_prompts.iter().enumerate() {
                out.push_str(&format!("{}. {}\n", idx + 1, prompt));
            }
        }
        if !self.assistant_replies.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str("### 近期助手结论\n\n");
            for (idx, reply) in self.assistant_replies.iter().enumerate() {
                out.push_str(&format!("#### 回复 #{}\n\n{}\n\n", idx + 1, reply));
            }
        }
        out.trim_end().to_string()
    }
}

/// Read-only context extraction from supported agent transcripts. Returns `None`
/// for agents without a supported local transcript format so callers fall back
/// to terminal scrollback.
pub fn extract_session_context(
    roots: &Roots,
    key: &SessionKey,
    full_session: bool,
) -> Option<SessionContextSnapshot> {
    if key.id.trim().is_empty() {
        return None;
    }
    let source = match key.agent {
        CLIAgent::Claude => read_claude_context_source(
            &roots.claude.join("projects"),
            CLIAgent::Claude,
            &key.id,
            full_session,
        )?,
        CLIAgent::QoderCLI => read_claude_context_source(
            &roots.qoder.join("projects"),
            CLIAgent::QoderCLI,
            &key.id,
            full_session,
        )?,
        CLIAgent::QoderCLICn => read_claude_context_source(
            &roots.qoder_cn.join("projects"),
            CLIAgent::QoderCLICn,
            &key.id,
            full_session,
        )?,
        CLIAgent::CodeBuddy => read_claude_context_source(
            &roots.codebuddy.join("projects"),
            CLIAgent::CodeBuddy,
            &key.id,
            full_session,
        )?,
        CLIAgent::Codex => {
            let suffix = format!("-{}", key.id);
            let mut files: Vec<_> = codex_files(&roots.codex)
                .into_iter()
                .filter(|file| {
                    file.path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .is_some_and(|s| s.ends_with(&suffix))
                })
                .collect();
            files.sort_by_key(|file| std::cmp::Reverse(file.modified));
            let file = files.into_iter().next()?;
            read_context_source(&file.path, file.len, full_session)?
        }
        _ => return None,
    };
    let snapshot = match key.agent {
        CLIAgent::Codex => codex_session_context(&source, full_session),
        _ => claude_session_context(&source, full_session),
    };
    if snapshot.user_prompts.is_empty() && snapshot.assistant_replies.is_empty() {
        None
    } else {
        Some(snapshot)
    }
}

fn read_claude_context_source(
    projects_root: &Path,
    agent: CLIAgent,
    session_id: &str,
    full_session: bool,
) -> Option<String> {
    let mut files = claude_files(projects_root, agent);
    files.retain(|file| file.path.file_stem().and_then(|s| s.to_str()) == Some(session_id));
    files.sort_by_key(|file| std::cmp::Reverse(file.modified));
    let file = files.into_iter().next()?;
    read_context_source(&file.path, file.len, full_session)
}

fn read_context_source(path: &Path, len: u64, full_session: bool) -> Option<String> {
    if !full_session {
        let (head, tail) = ends(path, len).ok()?;
        return Some(if tail.is_empty() { head } else { tail });
    }
    const MAX_FULL_BYTES: u64 = 2 * 1024 * 1024;
    const FULL_HEAD_BYTES: u64 = 512 * 1024;
    const FULL_TAIL_BYTES: u64 = 1536 * 1024;
    if len <= MAX_FULL_BYTES {
        return std::fs::read_to_string(path).ok();
    }
    let mut file = File::open(path).ok()?;
    let mut head = Vec::new();
    (&mut file)
        .take(FULL_HEAD_BYTES)
        .read_to_end(&mut head)
        .ok()?;
    file.seek(SeekFrom::Start(len.saturating_sub(FULL_TAIL_BYTES)))
        .ok()?;
    let mut tail = Vec::new();
    file.take(FULL_TAIL_BYTES).read_to_end(&mut tail).ok()?;
    Some(format!(
        "{}\n{}",
        String::from_utf8_lossy(&head),
        String::from_utf8_lossy(&tail)
    ))
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let mut out: String = trimmed.chars().take(max_chars).collect();
    if trimmed.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn keep_head_and_tail(mut items: Vec<String>, head_keep: usize, tail_keep: usize) -> Vec<String> {
    let limit = head_keep + tail_keep;
    if items.len() <= limit {
        return items;
    }
    let mut kept: Vec<String> = items.drain(..head_keep).collect();
    let tail_start = items.len().saturating_sub(tail_keep);
    kept.extend(items.drain(tail_start..));
    kept
}

fn claude_user_context_text(record: &Value) -> Option<String> {
    if record.get("type").and_then(Value::as_str) != Some("user")
        || record.get("isMeta").and_then(Value::as_bool) == Some(true)
        || record.get("isSidechain").and_then(Value::as_bool) == Some(true)
        || record.get("isCompactSummary").and_then(Value::as_bool) == Some(true)
        || record
            .get("isVisibleInTranscriptOnly")
            .and_then(Value::as_bool)
            == Some(true)
    {
        return None;
    }
    let content = record.get("message")?.get("content")?;
    let raw = match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    let clean = strip_injected(&raw);
    if clean.is_empty() || clean.starts_with('<') || clean.starts_with("Caveat:") {
        return None;
    }
    Some(truncate_chars(clean, 600))
}

fn claude_assistant_context_text(record: &Value) -> Option<String> {
    if record.get("type").and_then(Value::as_str) != Some("assistant")
        || record.get("isSidechain").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let parts = record
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)?;
    let text: String = parts
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|b| b.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| truncate_chars(trimmed, 1200))
}

pub(crate) fn claude_session_context(jsonl: &str, full_session: bool) -> SessionContextSnapshot {
    let mut prompts = Vec::new();
    let mut replies = Vec::new();
    for record in records(jsonl) {
        if let Some(p) = claude_user_context_text(&record) {
            prompts.push(p);
        } else if let Some(r) = claude_assistant_context_text(&record) {
            replies.push(r);
        }
    }
    let user_prompts = if full_session {
        keep_head_and_tail(prompts, 2, 14)
    } else {
        keep_head_and_tail(prompts, 0, 5)
    };
    let assistant_replies = keep_head_and_tail(replies, 0, if full_session { 3 } else { 2 });
    SessionContextSnapshot {
        user_prompts,
        assistant_replies,
    }
}

pub(crate) fn codex_session_context(jsonl: &str, full_session: bool) -> SessionContextSnapshot {
    let mut prompts = Vec::new();
    let mut replies = Vec::new();
    for record in records(jsonl) {
        let Some(payload) = record.get("payload") else {
            continue;
        };
        match record.get("type").and_then(Value::as_str) {
            Some("event_msg")
                if payload.get("type").and_then(Value::as_str) == Some("user_message") =>
            {
                if let Some(msg) = str_field(payload, "message") {
                    let clean = strip_injected(msg);
                    if !clean.is_empty() && !clean.starts_with('<') {
                        prompts.push(truncate_chars(clean, 600));
                    }
                }
            }
            Some("event_msg")
                if payload.get("type").and_then(Value::as_str) == Some("agent_message") =>
            {
                if let Some(msg) = str_field(payload, "message") {
                    replies.push(truncate_chars(msg, 1200));
                }
            }
            Some("response_item")
                if payload.get("type").and_then(Value::as_str) == Some("message")
                    && payload.get("role").and_then(Value::as_str) == Some("assistant") =>
            {
                if let Some(parts) = payload.get("content").and_then(Value::as_array) {
                    let text: String = parts
                        .iter()
                        .filter_map(|p| p.get("text").and_then(Value::as_str))
                        .collect();
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        replies.push(truncate_chars(trimmed, 1200));
                    }
                }
            }
            _ => {}
        }
    }
    let user_prompts = if full_session {
        keep_head_and_tail(prompts, 2, 14)
    } else {
        keep_head_and_tail(prompts, 0, 5)
    };
    let assistant_replies = keep_head_and_tail(replies, 0, if full_session { 3 } else { 2 });
    SessionContextSnapshot {
        user_prompts,
        assistant_replies,
    }
}

fn read_reply_tail(path: &Path, len: u64) -> Option<String> {
    const REPLY_TAIL_BYTES: u64 = 512 * 1024;
    if len <= REPLY_TAIL_BYTES {
        return std::fs::read_to_string(path).ok();
    }
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(len.saturating_sub(REPLY_TAIL_BYTES)))
        .ok()?;
    let mut tail = Vec::new();
    file.take(REPLY_TAIL_BYTES).read_to_end(&mut tail).ok()?;
    Some(String::from_utf8_lossy(&tail).into_owned())
}

fn read_reply_with_fallback(
    path: &Path,
    len: u64,
    extract: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    const REPLY_TAIL_BYTES: u64 = 512 * 1024;
    const MAX_FULL_REPLY_BYTES: u64 = 4 * 1024 * 1024;
    let tail = read_reply_tail(path, len)?;
    if let Some(reply) = extract(&tail) {
        return Some(reply);
    }
    if len > REPLY_TAIL_BYTES && len <= MAX_FULL_REPLY_BYTES {
        let full = std::fs::read_to_string(path).ok()?;
        return extract(&full);
    }
    None
}

fn latest_claude_reply(projects_root: &Path, agent: CLIAgent, session_id: &str) -> Option<String> {
    let mut files = claude_files(projects_root, agent);
    files.retain(|file| file.path.file_stem().and_then(|s| s.to_str()) == Some(session_id));
    files.sort_by_key(|file| std::cmp::Reverse(file.modified));
    let file = files.into_iter().next()?;
    read_reply_with_fallback(&file.path, file.len, claude_latest_reply)
}

fn claude_assistant_record_text(record: &Value) -> Option<(Option<&str>, String)> {
    if record.get("type").and_then(Value::as_str) != Some("assistant")
        || record.get("isSidechain").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let message = record.get("message")?;
    if str_field(message, "model") == Some("<synthetic>") {
        return None;
    }
    let parts = message.get("content").and_then(Value::as_array)?;
    let texts: Vec<&str> = parts
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|b| b.get("text").and_then(Value::as_str))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    if texts.is_empty() {
        return None;
    }
    Some((str_field(message, "id"), texts.join("\n\n")))
}

pub(crate) fn claude_latest_reply(jsonl: &str) -> Option<String> {
    let recs: Vec<Value> = records(jsonl).collect();
    let (end_idx, target_id, last_text) =
        recs.iter().enumerate().rev().find_map(|(idx, record)| {
            let (msg_id, text) = claude_assistant_record_text(record)?;
            Some((idx, msg_id.map(str::to_string), text))
        })?;

    let Some(target_id) = target_id else {
        return Some(last_text);
    };

    let mut segments = vec![last_text];
    for record in recs[..end_idx].iter().rev() {
        if record.get("type").and_then(Value::as_str) == Some("user")
            && record.get("isSidechain").and_then(Value::as_bool) != Some(true)
            && record.get("isMeta").and_then(Value::as_bool) != Some(true)
        {
            break;
        }
        if record.get("type").and_then(Value::as_str) == Some("assistant")
            && record.get("isSidechain").and_then(Value::as_bool) != Some(true)
        {
            let msg_id = record.get("message").and_then(|m| str_field(m, "id"));
            if msg_id.is_some_and(|id| id != target_id) {
                break;
            }
            if let Some((Some(id), text)) = claude_assistant_record_text(record)
                && id == target_id
            {
                segments.push(text);
            }
        }
    }
    segments.reverse();
    Some(segments.join("\n\n"))
}

fn codex_response_message_text(payload: &Value) -> Option<String> {
    let parts = payload.get("content").and_then(Value::as_array)?;
    let texts: Vec<&str> = parts
        .iter()
        .filter_map(|p| p.get("text").and_then(Value::as_str))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n\n"))
}

pub(crate) fn codex_latest_reply(jsonl: &str) -> Option<String> {
    let recs: Vec<Value> = records(jsonl).collect();
    let turn_start = recs
        .iter()
        .rposition(|record| {
            record.get("type").and_then(Value::as_str) == Some("event_msg")
                && record
                    .get("payload")
                    .and_then(|p| p.get("type"))
                    .and_then(Value::as_str)
                    == Some("user_message")
        })
        .map_or(0, |idx| idx + 1);
    let turn = &recs[turn_start..];

    if let Some(msg) = turn.iter().rev().find_map(|record| {
        let payload = record.get("payload")?;
        (record.get("type").and_then(Value::as_str) == Some("event_msg")
            && payload.get("type").and_then(Value::as_str) == Some("task_complete"))
        .then(|| str_field(payload, "last_agent_message").map(str::to_string))
        .flatten()
    }) {
        return Some(msg);
    }

    if let Some(msg) = turn.iter().rev().find_map(|record| {
        let payload = record.get("payload")?;
        (record.get("type").and_then(Value::as_str) == Some("response_item")
            && payload.get("type").and_then(Value::as_str) == Some("message")
            && payload.get("role").and_then(Value::as_str) == Some("assistant")
            && payload.get("phase").and_then(Value::as_str) == Some("final_answer"))
        .then(|| codex_response_message_text(payload))
        .flatten()
    }) {
        return Some(msg);
    }

    for record in turn.iter().rev() {
        let Some(payload) = record.get("payload") else {
            continue;
        };
        match record.get("type").and_then(Value::as_str) {
            Some("event_msg")
                if payload.get("type").and_then(Value::as_str) == Some("agent_message") =>
            {
                if let Some(msg) = str_field(payload, "message") {
                    return Some(msg.to_string());
                }
            }
            Some("response_item")
                if payload.get("type").and_then(Value::as_str) == Some("message")
                    && payload.get("role").and_then(Value::as_str) == Some("assistant") =>
            {
                if let Some(text) = codex_response_message_text(payload) {
                    return Some(text);
                }
            }
            _ => {}
        }
    }
    None
}

fn latest_opencode_reply(roots: &Roots, session_id: &str) -> Option<String> {
    for db in opencode_dbs(roots) {
        let Some(conn) = open_read_only(&db) else {
            continue;
        };
        let Ok(mut msg_stmt) = conn.prepare(
            "SELECT id FROM message \
             WHERE session_id = ?1 AND json_extract(data, '$.role') = 'assistant' \
             ORDER BY time_created DESC, id DESC LIMIT 20",
        ) else {
            continue;
        };
        let Ok(msg_ids) = msg_stmt
            .query_map([session_id], |row| row.get::<_, String>(0))
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
        else {
            continue;
        };
        let Ok(mut part_stmt) = conn.prepare(
            "SELECT data FROM part \
             WHERE message_id = ?1 AND session_id = ?2 \
             ORDER BY id",
        ) else {
            continue;
        };
        for message_id in msg_ids {
            let Ok(parts) = part_stmt
                .query_map([&message_id, session_id], |row| row.get::<_, String>(0))
                .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
            else {
                continue;
            };
            let texts: Vec<String> = parts
                .into_iter()
                .filter_map(|raw| {
                    let part: Value = serde_json::from_str(&raw).ok()?;
                    if str_field(&part, "type") != Some("text")
                        || part.get("synthetic").and_then(Value::as_bool) == Some(true)
                    {
                        return None;
                    }
                    str_field(&part, "text").map(str::to_string)
                })
                .collect();
            if !texts.is_empty() {
                return Some(texts.join("\n\n"));
            }
        }
    }
    None
}

fn pi_content_texts(content: &Value) -> Option<String> {
    match content {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Array(parts) => {
            let texts: Vec<&str> = parts
                .iter()
                .filter_map(|p| {
                    let kind = p.get("type").and_then(Value::as_str);
                    matches!(kind, None | Some("text" | "output_text" | "input_text"))
                        .then(|| str_field(p, "text"))
                        .flatten()
                })
                .collect();
            (!texts.is_empty()).then(|| texts.join("\n\n"))
        }
        _ => None,
    }
}

pub(crate) fn pi_latest_reply(jsonl: &str) -> Option<String> {
    records(jsonl).rev().find_map(|record| {
        if str_field(&record, "type") != Some("message") {
            return None;
        }
        let message = record.get("message")?;
        if str_field(message, "role") != Some("assistant") {
            return None;
        }
        pi_content_texts(message.get("content")?)
    })
}

fn pi_session_matches(path: &Path, session_id: &str) -> bool {
    if let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        && (stem == session_id || stem.ends_with(&format!("_{session_id}")))
    {
        return true;
    }
    let Ok(file) = File::open(path) else {
        return false;
    };
    let mut head = Vec::new();
    if (&file).take(16 * 1024).read_to_end(&mut head).is_err() {
        return false;
    }
    let text = String::from_utf8_lossy(&head);
    records(&text).any(|r| {
        str_field(&r, "type") == Some("session") && str_field(&r, "id") == Some(session_id)
    })
}

fn latest_pi_reply(roots: &Roots, session_id: &str) -> Option<String> {
    let mut files = pi_files(&roots.pi.join("sessions"), CLIAgent::Pi);
    files.sort_by_key(|file| std::cmp::Reverse(file.modified));
    let suffix = format!("_{session_id}");
    let matched = files
        .iter()
        .find(|file| {
            file.path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|stem| stem == session_id || stem.ends_with(&suffix))
        })
        .or_else(|| {
            files
                .iter()
                .take(50)
                .find(|file| pi_session_matches(&file.path, session_id))
        })?;
    read_reply_with_fallback(&matched.path, matched.len, pi_latest_reply)
}

/// Repair missing Codex IDs before the host hands its saved panes to a client.
/// A directory alone never identifies a conversation: the saved command or a
/// UUID in the saved status title must identify it too.
pub(crate) fn recover_codex_sessions(
    panes: &mut [crate::core::machine::PaneRecord],
    roots: Option<&Roots>,
) -> bool {
    let mut files = None;
    let mut changed = false;
    for pane in panes {
        let Some(agent) = pane.agent.as_mut() else {
            continue;
        };
        if agent.session_id.is_some() || pane.ssh_spec.is_some() || agent.program_resume.is_some() {
            continue;
        }
        let id = agent
            .launch_argv
            .as_deref()
            .and_then(|argv| agent.agent.resumed_session_id(argv))
            .or_else(|| {
                if agent.agent != CLIAgent::Codex {
                    return None;
                }
                let prefix = codex_title_session_prefix(pane.osc_title.as_deref()?)?;
                let cwd = Path::new(pane.cwd.as_deref()?);
                let roots = roots?;
                let files = files.get_or_insert_with(|| codex_files(&roots.codex));
                codex_session_for_prefix(files, prefix, cwd)
            });
        if let Some(id) = id {
            agent.session_id = Some(id);
            changed = true;
        }
    }
    changed
}

pub(crate) fn codex_title_session_prefix(title: &str) -> Option<&str> {
    let mut fields = title.split('|').map(str::trim);
    if !fields.next()?.eq_ignore_ascii_case("codex")
        || fields.next()?.is_empty()
        || fields.next()?.is_empty()
    {
        return None;
    }
    let token = fields.next()?;
    if fields.next().is_some() {
        return None;
    }
    let truncated = token
        .strip_suffix("...")
        .or_else(|| token.strip_suffix('…'));
    let prefix = truncated.unwrap_or(token);
    (prefix.len() >= 8
        && prefix.len() <= 36
        && (truncated.is_some() || prefix.len() == 36)
        && prefix.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        }))
    .then_some(prefix)
}

fn codex_session_for_prefix(files: &[Found], prefix: &str, cwd: &Path) -> Option<String> {
    use std::io::BufRead as _;

    let mut found = None;
    for file in files {
        let Some(stem) = file.path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(id) = stem.get(stem.len().saturating_sub(36)..) else {
            continue;
        };
        if !stem.starts_with("rollout-")
            || !id.starts_with(prefix)
            || uuid::Uuid::parse_str(id).is_err()
        {
            continue;
        }
        // Only the metadata is needed, even for sessions with no first prompt.
        // An unreadable matching candidate prevents proving uniqueness.
        let mut line = Vec::new();
        std::io::BufReader::new(File::open(&file.path).ok()?.take(CODEX_HEAD_BYTES))
            .read_until(b'\n', &mut line)
            .ok()?;
        let record: Value = serde_json::from_slice(&line).ok()?;
        let meta = record.get("payload")?;
        if record.get("type").and_then(Value::as_str) != Some("session_meta")
            || str_field(meta, "id") != Some(id)
        {
            return None;
        }
        if codex_not_the_users(meta) || str_field(meta, "cwd").map(Path::new) != Some(cwd) {
            continue;
        }
        if found.as_deref().is_some_and(|previous| previous != id) {
            return None;
        }
        found = Some(id.to_string());
    }
    found
}

/// Where each agent keeps its history on this computer.
#[derive(Clone, Debug)]
pub struct Roots {
    /// `$CLAUDE_CONFIG_DIR`, else `~/.claude`.
    pub claude: PathBuf,
    /// `$CODEX_HOME`, else `~/.codex`.
    pub codex: PathBuf,
    /// `$GEMINI_CLI_HOME/.gemini`, else `~/.gemini`.
    pub gemini: PathBuf,
    /// Antigravity CLI's history, separate from the IDE: `~/.gemini/antigravity-cli`.
    pub antigravity: PathBuf,
    /// `$QWEN_HOME`, else `~/.qwen`.
    pub qwen: PathBuf,
    /// `$PI_CODING_AGENT_DIR`, else `~/.pi/agent`.
    pub pi: PathBuf,
    /// `~/.omp/agent`.
    pub omp: PathBuf,
    /// `$KIMI_CODE_HOME`, else `~/.kimi-code`.
    pub kimi: PathBuf,
    /// `$COPILOT_HOME`, else `~/.copilot`.
    pub copilot: PathBuf,
    /// `$FACTORY_HOME_OVERRIDE/.factory`, else `~/.factory`.
    pub droid: PathBuf,
    /// `$QODER_CONFIG_DIR`, else `~/.qoder`.
    pub qoder: PathBuf,
    /// `$QODERCN_CONFIG_DIR`, else `~/.qoder-cn`.
    pub qoder_cn: PathBuf,
    /// `$CODEBUDDY_CONFIG_DIR`, else `~/.codebuddy`.
    pub codebuddy: PathBuf,
    /// `$CURSOR_CONFIG_DIR`, else `~/.cursor`.
    pub cursor: PathBuf,
    /// Where OpenCode's databases are: `$XDG_DATA_HOME/opencode`, else
    /// `~/.local/share/opencode` — on Windows too.
    pub opencode: PathBuf,
    /// `$OPENCODE_DB`: one database file, instead of those in `opencode`.
    pub opencode_db: Option<PathBuf>,
}

impl Roots {
    /// Every agent's default, under `home`.
    pub fn under(home: &Path) -> Self {
        Self {
            claude: home.join(".claude"),
            codex: home.join(".codex"),
            gemini: home.join(".gemini"),
            antigravity: home.join(".gemini").join("antigravity-cli"),
            qwen: home.join(".qwen"),
            pi: home.join(".pi").join("agent"),
            omp: home.join(".omp").join("agent"),
            kimi: home.join(".kimi-code"),
            copilot: home.join(".copilot"),
            droid: home.join(".factory"),
            qoder: home.join(".qoder"),
            qoder_cn: home.join(".qoder-cn"),
            codebuddy: home.join(".codebuddy"),
            cursor: home.join(".cursor"),
            opencode: home.join(".local").join("share").join("opencode"),
            opencode_db: None,
        }
    }

    /// The defaults under `home`, moved wherever the environment says an
    /// agent keeps its history instead.
    pub fn from_env(home: &Path) -> Self {
        let var = |name: &str| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let mut roots = Self::under(home);
        // The same override the hooks installer honours
        // (`agent_hooks::claude_settings_path`): Claude Code keeps its
        // projects wherever it keeps its settings.
        if let Some(dir) = var("CLAUDE_CONFIG_DIR") {
            roots.claude = dir;
        }
        if let Some(dir) = var("CODEX_HOME") {
            roots.codex = dir;
        }
        // These two stand in for the home the agent's directory hangs off.
        if let Some(dir) = var("GEMINI_CLI_HOME") {
            roots.gemini = dir.join(".gemini");
        }
        if let Some(dir) = var("FACTORY_HOME_OVERRIDE") {
            roots.droid = dir.join(".factory");
        }
        if let Some(dir) = var("QWEN_HOME") {
            roots.qwen = dir;
        }
        if let Some(dir) = var("PI_CODING_AGENT_DIR") {
            roots.pi = dir;
        }
        if let Some(dir) = var("KIMI_CODE_HOME") {
            roots.kimi = dir;
        }
        if let Some(dir) = var("COPILOT_HOME") {
            roots.copilot = dir;
        }
        if let Some(dir) = var("QODER_CONFIG_DIR") {
            roots.qoder = dir;
        }
        if let Some(dir) = var("QODERCN_CONFIG_DIR") {
            roots.qoder_cn = dir;
        }
        if let Some(dir) = var("CODEBUDDY_CONFIG_DIR") {
            roots.codebuddy = dir;
        }
        if let Some(dir) = var("CURSOR_CONFIG_DIR") {
            roots.cursor = dir;
        }
        if let Some(dir) = var("XDG_DATA_HOME") {
            roots.opencode = dir.join("opencode");
        }
        roots.opencode_db = var("OPENCODE_DB");
        roots
    }

    /// This computer's agents, under the current user's home.
    pub fn local() -> Option<Self> {
        home().map(|home| Self::from_env(&home))
    }
}

/// Every past session found under `roots`, most recently used first.
///
/// `known_dirs` are directories the caller knows of — open tabs'. Cursor
/// records where a chat ran only as a hash of the directory, which one of
/// these, or a directory another agent's session ran in, may answer.
pub fn scan(roots: &Roots, known_dirs: &[PathBuf]) -> Vec<PastSession> {
    let mut files = claude_files(&roots.claude.join("projects"), CLIAgent::Claude);
    files.extend(codex_files(&roots.codex));
    files.extend(claude_files(
        &roots.qoder.join("projects"),
        CLIAgent::QoderCLI,
    ));
    files.extend(claude_files(
        &roots.qoder_cn.join("projects"),
        CLIAgent::QoderCLICn,
    ));
    files.extend(claude_files(
        &roots.codebuddy.join("projects"),
        CLIAgent::CodeBuddy,
    ));
    files.extend(qwen_files(&roots.qwen));
    files.extend(gemini_files(&roots.gemini));
    files.extend(pi_files(&roots.pi.join("sessions"), CLIAgent::Pi));
    files.extend(pi_files(&roots.omp.join("sessions"), CLIAgent::OhMyPi));
    files.extend(kimi_files(&roots.kimi));
    files.extend(copilot_files(&roots.copilot));
    files.extend(droid_files(&roots.droid));
    files.extend(cursor_files(&roots.cursor));
    files.sort_by_key(|f| std::cmp::Reverse(f.modified));
    files.truncate(MAX_SESSIONS);
    // Codex names a thread after the fact, in an index beside the sessions
    // rather than in the session's own file.
    let codex_titles = codex_thread_names(&roots.codex);

    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    let mut seen = HashMap::with_capacity(files.len());
    for file in files {
        let hit = cache
            .get(&file.path)
            .filter(|c| c.len == file.len && c.modified == file.modified)
            .map(|c| c.session.clone());
        let session = match hit {
            Some(session) => session,
            None => read(&file),
        };
        seen.insert(
            file.path.clone(),
            Cached {
                len: file.len,
                modified: file.modified,
                session: session.clone(),
            },
        );
        out.extend(session.map(|mut s| {
            if let Some(name) = codex_titles
                .get(&s.id)
                .filter(|_| s.agent == CLIAgent::Codex)
            {
                s.title = name.clone();
            }
            s
        }));
    }
    // What was not seen this time was deleted or fell off the end.
    *cache = seen;
    drop(cache);

    out.extend(opencode_sessions(roots));
    out.extend(antigravity_sessions(roots));
    resolve_cursor_dirs(&mut out, known_dirs);
    out.sort_by_key(|s| std::cmp::Reverse(s.updated));
    out.truncate(MAX_SESSIONS);
    out
}

/// Fill in where each Cursor chat ran from the hash it is filed under, and
/// leave out those no known directory hashes to: resumed anywhere else, the
/// agent would not find them.
fn resolve_cursor_dirs(sessions: &mut Vec<PastSession>, known_dirs: &[PathBuf]) {
    if !sessions.iter().any(|s| s.agent == CLIAgent::Cursor) {
        return;
    }
    let mut by_hash: HashMap<String, PathBuf> = HashMap::new();
    let candidates = known_dirs
        .iter()
        .cloned()
        .chain(sessions.iter().filter_map(|s| s.cwd.clone()));
    for dir in candidates {
        by_hash.entry(cursor_dir_hash(&dir)).or_insert(dir);
    }
    sessions.retain_mut(|s| {
        if s.agent != CLIAgent::Cursor || s.cwd.is_some() {
            return true;
        }
        let Some(hash) = s.branch.take() else {
            return false;
        };
        s.cwd = by_hash.get(&hash).cloned();
        s.cwd.is_some()
    });
}

/// Cursor files a chat under the md5 of `path.resolve(cwd)`.
fn cursor_dir_hash(dir: &Path) -> String {
    format!("{:x}", md5::compute(dir.to_string_lossy().as_bytes()))
}

/// How a session is named in `hidden_agent_sessions`: ids are only unique
/// within one agent's history.
pub fn session_key(agent: CLIAgent, id: &str) -> String {
    format!("{}:{id}", agent.slug())
}

/// This user's home, where the agents keep their history.
pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

struct Cached {
    len: u64,
    modified: SystemTime,
    /// `None` for a file that holds no session worth listing — remembered
    /// too, so it is not read again until it changes.
    session: Option<PastSession>,
}

static CACHE: LazyLock<Mutex<HashMap<PathBuf, Cached>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct Found {
    agent: CLIAgent,
    path: PathBuf,
    len: u64,
    modified: SystemTime,
}

fn unix(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Parse the session `file` holds, whichever agent wrote it.
fn read(file: &Found) -> Option<PastSession> {
    let updated = unix(file.modified);
    match file.agent {
        CLIAgent::Codex => read_codex(&file.path, updated),
        CLIAgent::Claude | CLIAgent::QoderCLI | CLIAgent::QoderCLICn => {
            let id = file.path.file_stem()?.to_str()?.to_string();
            let (head, tail) = ends(&file.path, file.len).ok()?;
            let mut s = parse_claude(id, &head, &tail, updated)?;
            s.agent = file.agent;
            Some(s)
        }
        CLIAgent::CodeBuddy => {
            let id = file.path.file_stem()?.to_str()?.to_string();
            let (head, tail) = ends(&file.path, file.len).ok()?;
            parse_codebuddy(id, &head, &tail, updated)
        }
        CLIAgent::Qwen => {
            let id = file.path.file_stem()?.to_str()?.to_string();
            let (head, tail) = ends(&file.path, file.len).ok()?;
            parse_qwen(id, &head, &tail, updated)
        }
        CLIAgent::Gemini => {
            let (head, tail) = ends(&file.path, file.len).ok()?;
            // `tmp/<project>/chats/<file>`: the project's directory is
            // written beside its chats, not in them.
            let cwd = file
                .path
                .parent()
                .and_then(Path::parent)
                .and_then(|project| std::fs::read_to_string(project.join(".project_root")).ok())
                .map(|root| PathBuf::from(root.trim()))
                .filter(|root| !root.as_os_str().is_empty());
            parse_gemini(&head, &tail, cwd, updated)
        }
        CLIAgent::Pi | CLIAgent::OhMyPi => {
            let (head, tail) = ends(&file.path, file.len).ok()?;
            parse_pi(file.agent, &head, &tail, updated)
        }
        CLIAgent::Kimi => {
            let text = std::fs::read_to_string(&file.path).ok()?;
            let dir = file.path.parent()?.file_name()?.to_str()?;
            parse_kimi(dir, &text, updated)
        }
        CLIAgent::Copilot => {
            let (head, _) = ends(&file.path, file.len).ok()?;
            let workspace = file
                .path
                .parent()
                .and_then(|dir| std::fs::read_to_string(dir.join("workspace.yaml")).ok());
            parse_copilot(&head, workspace.as_deref(), updated)
        }
        CLIAgent::Droid => {
            let (head, _) = ends(&file.path, file.len).ok()?;
            parse_droid(&head, updated)
        }
        CLIAgent::Cursor => read_cursor(&file.path, updated),
        _ => None,
    }
}

fn found(agent: CLIAgent, path: PathBuf, meta: &std::fs::Metadata) -> Found {
    Found {
        agent,
        path,
        len: meta.len(),
        modified: meta.modified().unwrap_or(UNIX_EPOCH),
    }
}

/// The files directly in `dir` that `keep` accepts by name.
fn files_in(dir: &Path, keep: impl Fn(&str) -> bool) -> Vec<(PathBuf, std::fs::Metadata)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(&keep))
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            meta.is_file().then(|| (e.path(), meta))
        })
        .collect()
}

/// The directories directly in `dir`.
fn dirs_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect()
}

fn is_jsonl(name: &str) -> bool {
    name.ends_with(".jsonl")
}

/// Qwen Code: `projects/<cwd as dashes>/chats/<id>.jsonl`. Archived
/// sessions are a directory further down, and stay out.
fn qwen_files(root: &Path) -> Vec<Found> {
    dirs_in(&root.join("projects"))
        .into_iter()
        .flat_map(|project| files_in(&project.join("chats"), is_jsonl))
        .map(|(path, meta)| found(CLIAgent::Qwen, path, &meta))
        .collect()
}

/// Gemini CLI: `tmp/<project>/chats/session-<time>-<id prefix>.jsonl`. A
/// subagent's chat sits a directory further down, under its parent's id.
fn gemini_files(root: &Path) -> Vec<Found> {
    dirs_in(&root.join("tmp"))
        .into_iter()
        .flat_map(|project| {
            files_in(&project.join("chats"), |n| {
                n.starts_with("session-") && is_jsonl(n)
            })
        })
        .map(|(path, meta)| found(CLIAgent::Gemini, path, &meta))
        .collect()
}

/// Pi and Oh My Pi: `sessions/<cwd>/<time>_<id>.jsonl`. Oh My Pi keeps a
/// session's subagent transcripts in a directory beside it.
fn pi_files(sessions: &Path, agent: CLIAgent) -> Vec<Found> {
    dirs_in(sessions)
        .into_iter()
        .flat_map(|project| files_in(&project, is_jsonl))
        .map(|(path, meta)| found(agent, path, &meta))
        .collect()
}

/// Kimi Code: `sessions/wd_<dir>_<hash>/<session>/state.json`.
fn kimi_files(root: &Path) -> Vec<Found> {
    dirs_in(&root.join("sessions"))
        .into_iter()
        .flat_map(|project| dirs_in(&project))
        .flat_map(|session| files_in(&session, |n| n == "state.json"))
        .map(|(path, meta)| found(CLIAgent::Kimi, path, &meta))
        .collect()
}

/// Copilot CLI: `session-state/<id>/events.jsonl`, with `workspace.yaml`
/// beside it.
fn copilot_files(root: &Path) -> Vec<Found> {
    dirs_in(&root.join("session-state"))
        .into_iter()
        .flat_map(|session| files_in(&session, |n| n == "events.jsonl"))
        .map(|(path, meta)| found(CLIAgent::Copilot, path, &meta))
        .collect()
}

/// Cursor CLI: `chats/<md5 of the directory>/<chat id>/meta.json`, with the
/// chat itself in `store.db` beside it.
fn cursor_files(root: &Path) -> Vec<Found> {
    dirs_in(&root.join("chats"))
        .into_iter()
        .flat_map(|project| dirs_in(&project))
        .flat_map(|chat| files_in(&chat, |n| n == "meta.json"))
        .map(|(path, meta)| found(CLIAgent::Cursor, path, &meta))
        .collect()
}

/// A Cursor chat from its `meta.json`, and its name from `store.db` when
/// the meta has none. A chat whose meta does not say where it ran carries
/// its directory's hash in `branch` until [`resolve_cursor_dirs`] turns it
/// into a path — Cursor records no branch.
fn read_cursor(meta_path: &Path, updated: u64) -> Option<PastSession> {
    let chat = meta_path.parent()?;
    let id = chat.file_name()?.to_str()?.to_string();
    let hash = chat.parent()?.file_name()?.to_str()?.to_string();
    let meta: Value = serde_json::from_str(&std::fs::read_to_string(meta_path).ok()?).ok()?;
    let title = str_field(&meta, "title")
        .map(str::to_string)
        .or_else(|| cursor_store_name(&chat.join("store.db")));
    parse_cursor(id, hash, &meta, title, updated)
}

pub(crate) fn parse_cursor(
    id: String,
    hash: String,
    meta: &Value,
    title: Option<String>,
    updated: u64,
) -> Option<PastSession> {
    let flag = |key: &str| meta.get(key).and_then(Value::as_bool);
    if flag("isSubagent") == Some(true) || flag("hasConversation") == Some(false) {
        return None;
    }
    let cwd = str_field(meta, "cwd").map(PathBuf::from);
    let updated = meta
        .get("updatedAtMs")
        .and_then(Value::as_u64)
        .map_or(updated, |ms| ms / 1000);
    Some(PastSession {
        agent: CLIAgent::Cursor,
        id,
        branch: cwd.is_none().then_some(hash),
        cwd,
        title: real_title(title.as_deref())?,
        updated,
    })
}

/// The chat's name from `store.db`: its `meta` row `0`, hex-encoded JSON.
fn cursor_store_name(db: &Path) -> Option<String> {
    let conn = open_read_only(db)?;
    let value: String = conn
        .query_row("SELECT value FROM meta WHERE key = '0'", [], |row| {
            row.get(0)
        })
        .ok()?;
    let json: Value = serde_json::from_slice(&hex::decode(value.trim()).ok()?).ok()?;
    str_field(&json, "name").map(str::to_string)
}

/// `path` opened for reading only. An agent may be writing to it right now,
/// in WAL mode; when the read-only open cannot share its log, the file is
/// read as it stands on disk instead.
fn open_read_only(path: &Path) -> Option<rusqlite::Connection> {
    use rusqlite::{Connection, OpenFlags};
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_URI;
    let usable = |conn: Connection| {
        conn.busy_timeout(std::time::Duration::from_millis(500))
            .ok()?;
        conn.query_row("SELECT 1", [], |_| Ok(())).ok()?;
        Some(conn)
    };
    if let Some(conn) = Connection::open_with_flags(path, flags)
        .ok()
        .and_then(usable)
    {
        return Some(conn);
    }
    Connection::open_with_flags(immutable_uri(path), flags)
        .ok()
        .and_then(usable)
}

/// `path` as a SQLite URI that reads the file as it stands, taking no locks
/// and never looking for a log. What SQLite would read as URI syntax in the
/// path — `%`, `?`, `#` — is escaped.
fn immutable_uri(path: &Path) -> String {
    // `%` first: it is the escape the other two are spelled in.
    let path = path
        .to_string_lossy()
        .replace('\\', "/")
        .replace('%', "%25")
        .replace('?', "%3f")
        .replace('#', "%23");
    // An empty authority and an absolute path: `file:///C:/x` on Windows,
    // where SQLite drops the `/` before the drive letter; `file:C:/x` would
    // not name that file.
    let slash = if path.starts_with('/') { "" } else { "/" };
    format!("file://{slash}{path}?immutable=1")
}

/// OpenCode's databases: `$OPENCODE_DB`, else every `opencode*.db` in its
/// data directory (release and other channels).
fn opencode_dbs(roots: &Roots) -> Vec<PathBuf> {
    if let Some(db) = &roots.opencode_db {
        return vec![db.clone()];
    }
    files_in(&roots.opencode, |n| {
        n.starts_with("opencode") && n.ends_with(".db")
    })
    .into_iter()
    .map(|(path, _)| path)
    .collect()
}

/// A database's stamp: it and its write-ahead log's length and time. The
/// log is where recent writes land, so the database alone would read as
/// unchanged.
fn db_stamp(db: &Path) -> Option<(u64, SystemTime, u64, SystemTime)> {
    let meta = std::fs::metadata(db).ok()?;
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    let wal = std::fs::metadata(PathBuf::from(wal)).ok();
    Some((
        meta.len(),
        meta.modified().unwrap_or(UNIX_EPOCH),
        wal.as_ref().map_or(0, |m| m.len()),
        wal.and_then(|m| m.modified().ok()).unwrap_or(UNIX_EPOCH),
    ))
}

type DbStamp = (u64, SystemTime, u64, SystemTime);

static DB_CACHE: LazyLock<Mutex<HashMap<PathBuf, (DbStamp, Vec<PastSession>)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn opencode_sessions(roots: &Roots) -> Vec<PastSession> {
    let mut cache = DB_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    for db in opencode_dbs(roots) {
        let Some(stamp) = db_stamp(&db) else { continue };
        if let Some((seen, sessions)) = cache.get(&db)
            && *seen == stamp
        {
            out.extend(sessions.iter().cloned());
            continue;
        }
        let sessions = open_read_only(&db)
            .map(|conn| read_opencode(&conn))
            .unwrap_or_default();
        out.extend(sessions.iter().cloned());
        cache.insert(db, (stamp, sessions));
    }
    out
}

/// OpenCode's sessions, less subagents and archived ones. A session still
/// under its placeholder title (`New session - <time>`) is named by its
/// first prompt.
pub(crate) fn read_opencode(conn: &rusqlite::Connection) -> Vec<PastSession> {
    let rows = conn
        .prepare(
            "SELECT id, directory, title, time_updated FROM session \
             WHERE parent_id IS NULL AND time_archived IS NULL \
             ORDER BY time_updated DESC LIMIT ?1",
        )
        .and_then(|mut stmt| {
            stmt.query_map([MAX_SESSIONS as i64], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()
        });
    let rows = match rows {
        Ok(rows) => rows,
        Err(e) => {
            log::warn!("reading OpenCode sessions: {e}");
            return Vec::new();
        }
    };
    rows.into_iter()
        .filter_map(|(id, dir, title, updated)| {
            let title = opencode_title(conn, &id, title)?;
            Some(PastSession {
                agent: CLIAgent::OpenCode,
                cwd: dir.filter(|d| !d.is_empty()).map(PathBuf::from),
                id,
                title,
                branch: None,
                updated: updated.map_or(0, |ms| (ms / 1000).max(0) as u64),
            })
        })
        .collect()
}

fn opencode_title(conn: &rusqlite::Connection, id: &str, title: Option<String>) -> Option<String> {
    title
        .filter(|t| !t.starts_with("New session - ") && !t.starts_with("Child session - "))
        .and_then(|t| real_title(Some(t.trim())))
        .or_else(|| opencode_first_prompt(conn, id))
}

fn opencode_first_prompt(conn: &rusqlite::Connection, session: &str) -> Option<String> {
    let mut stmt = conn
        .prepare(
            "SELECT p.data FROM part p JOIN message m ON m.id = p.message_id \
             WHERE m.session_id = ?1 AND json_extract(m.data, '$.role') = 'user' \
             ORDER BY m.time_created, p.id LIMIT 20",
        )
        .ok()?;
    let parts = stmt
        .query_map([session], |row| row.get::<_, String>(0))
        .ok()?;
    parts.flatten().find_map(|data| {
        let part: Value = serde_json::from_str(&data).ok()?;
        if str_field(&part, "type") != Some("text")
            || part.get("synthetic").and_then(Value::as_bool) == Some(true)
        {
            return None;
        }
        str_field(&part, "text").and_then(prompt_title)
    })
}

/// Droid: `sessions/<cwd as dashes>/<id>.jsonl`, or directly in
/// `sessions/` for older ones.
fn droid_files(root: &Path) -> Vec<Found> {
    let sessions = root.join("sessions");
    let mut out: Vec<Found> = files_in(&sessions, is_jsonl)
        .into_iter()
        .map(|(path, meta)| found(CLIAgent::Droid, path, &meta))
        .collect();
    out.extend(
        dirs_in(&sessions)
            .into_iter()
            .flat_map(|project| files_in(&project, is_jsonl))
            .map(|(path, meta)| found(CLIAgent::Droid, path, &meta)),
    );
    out
}

/// Claude Code keeps one `<session id>.jsonl` per session under
/// `~/.claude/projects/<cwd with separators as dashes>/`, and Qoder and
/// CodeBuddy copied the layout. The directories beside those files hold a
/// session's subagent transcripts, which are not sessions of their own.
fn claude_files(root: &Path, agent: CLIAgent) -> Vec<Found> {
    let Ok(projects) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for project in projects.flatten() {
        let Ok(entries) = std::fs::read_dir(project.path()) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "jsonl") {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            out.push(Found {
                agent,
                path,
                len: meta.len(),
                modified: meta.modified().unwrap_or(UNIX_EPOCH),
            });
        }
    }
    out
}

/// Codex writes `sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl`.
fn codex_files(codex_home: &Path) -> Vec<Found> {
    let mut out = Vec::new();
    let mut dirs = vec![codex_home.join("sessions")];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            let path = entry.path();
            if meta.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|e| e == "jsonl") {
                out.push(Found {
                    agent: CLIAgent::Codex,
                    path,
                    len: meta.len(),
                    modified: meta.modified().unwrap_or(UNIX_EPOCH),
                });
            }
        }
    }
    out
}

/// `session_index.jsonl`: one `{id, thread_name}` line per naming, the
/// last one for an id being its name now.
fn codex_thread_names(codex_home: &Path) -> std::sync::Arc<HashMap<String, String>> {
    type Index = (u64, SystemTime, std::sync::Arc<HashMap<String, String>>);
    static INDEXES: LazyLock<Mutex<HashMap<PathBuf, Index>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let path = codex_home.join("session_index.jsonl");
    let mut indexes = INDEXES.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(meta) = std::fs::metadata(&path) else {
        indexes.remove(&path);
        return Default::default();
    };
    let stamp = (meta.len(), meta.modified().unwrap_or(UNIX_EPOCH));
    if let Some((len, modified, names)) = indexes.get(&path)
        && (*len, *modified) == stamp
    {
        return names.clone();
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Default::default();
    };
    let names: HashMap<String, String> = records(&text)
        .filter_map(|r| {
            let id = str_field(&r, "id")?.to_string();
            let name = str_field(&r, "thread_name")?.to_string();
            Some((id, name))
        })
        .collect();
    if indexes.len() >= 16 {
        indexes.clear();
    }
    let names = std::sync::Arc::new(names);
    indexes.insert(path, (stamp.0, stamp.1, names.clone()));
    names
}

#[cfg(test)]
mod index_cache_tests {
    use super::*;

    #[test]
    fn unchanged_index_is_shared_and_append_delete_recreate_invalidate_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session_index.jsonl");
        std::fs::write(&path, "{\"id\":\"a\",\"thread_name\":\"first\"}\n").unwrap();
        let first = codex_thread_names(dir.path());
        assert!(std::sync::Arc::ptr_eq(
            &first,
            &codex_thread_names(dir.path())
        ));
        use std::io::Write;
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap(),
            "{{\"id\":\"a\",\"thread_name\":\"renamed\"}}"
        )
        .unwrap();
        assert_eq!(codex_thread_names(dir.path())["a"], "renamed");
        std::fs::remove_file(&path).unwrap();
        assert!(codex_thread_names(dir.path()).is_empty());
        std::fs::write(&path, "{\"id\":\"b\",\"thread_name\":\"other\"}\n").unwrap();
        let next = codex_thread_names(dir.path());
        assert!(!next.contains_key("a"));
        assert_eq!(next["b"], "other");
    }
}

/// How far into a rollout the first prompt is looked for. The first record
/// alone can run to hundreds of kilobytes — it carries the instructions
/// Codex started with — so this reads whole lines rather than a fixed head.
const CODEX_HEAD_BYTES: u64 = 2 * 1024 * 1024;

fn read_codex(path: &Path, updated: u64) -> Option<PastSession> {
    use std::io::BufRead;
    // Everything Codex says about the session is at its start.
    let file = File::open(path).ok()?;
    let mut reader = std::io::BufReader::new(file.take(CODEX_HEAD_BYTES));
    let mut head = String::new();
    let mut line = Vec::new();
    // Bytes, not `read_line`: the cap can cut a multi-byte character in
    // half, and `read_line` fails the whole read on that — losing a session
    // whose metadata was already in.
    while reader.read_until(b'\n', &mut line).ok()? > 0 {
        let line_text = String::from_utf8_lossy(&line);
        let prompt = line_text.contains("\"user_message\"");
        head.push_str(&line_text);
        line.clear();
        // The prompt comes after the metadata, so once one is in, both are.
        if prompt {
            break;
        }
    }
    parse_codex(&head, updated)
}

pub(crate) fn parse_codex(head: &str, updated: u64) -> Option<PastSession> {
    let mut id = None;
    let mut cwd = None;
    let mut branch = None;
    let mut title = None;
    let mut first_prompt = None;
    for record in records(head) {
        let Some(payload) = record.get("payload") else {
            continue;
        };
        match record.get("type").and_then(Value::as_str) {
            Some("session_meta") => {
                // A review or a subagent Codex ran for itself is not a
                // session anyone started, and there is nothing to go back to.
                if codex_not_the_users(payload) {
                    return None;
                }
                id = str_field(payload, "id").map(str::to_string);
                cwd = str_field(payload, "cwd").map(PathBuf::from);
                branch = payload.get("git").and_then(|git| {
                    str_field(git, "branch")
                        .or_else(|| str_field(git, "current_branch"))
                        .map(str::to_string)
                });
                title = str_field(payload, "title")
                    .or_else(|| str_field(payload, "thread_name"))
                    .or_else(|| str_field(payload, "threadName"))
                    .map(str::to_string);
            }
            Some("turn_context") if cwd.is_none() => {
                cwd = str_field(payload, "cwd").map(PathBuf::from);
            }
            // What the user typed, as the event stream records it. The
            // `response_item` of the same turn also carries the context
            // Codex injects around it (`<environment_context>`, AGENTS.md).
            Some("event_msg")
                if first_prompt.is_none()
                    && payload.get("type").and_then(Value::as_str) == Some("user_message") =>
            {
                first_prompt = str_field(payload, "message").and_then(prompt_title);
            }
            _ => {}
        }
        if id.is_some() && first_prompt.is_some() {
            break;
        }
    }
    let title = title.or(first_prompt)?;
    Some(PastSession {
        agent: CLIAgent::Codex,
        id: id?,
        cwd,
        title,
        branch,
        updated,
    })
}

fn codex_not_the_users(meta: &Value) -> bool {
    let source = match meta.get("source") {
        Some(Value::String(s)) => matches!(s.as_str(), "subagent" | "internal"),
        // `{"subagent": …}`: a spawned one, described.
        Some(Value::Object(_)) => true,
        _ => false,
    };
    let thread = str_field(meta, "thread_source").is_some_and(|s| s != "user");
    source || thread
}

/// The file's first [`HEAD_BYTES`] and last [`TAIL_BYTES`], as text. The two
/// overlap on a short file, which is harmless: the head is read for the first
/// of things and the tail for the last.
fn ends(path: &Path, len: u64) -> std::io::Result<(String, String)> {
    let mut file = File::open(path)?;
    let mut head = Vec::new();
    (&mut file).take(HEAD_BYTES).read_to_end(&mut head)?;
    let mut tail = Vec::new();
    if len > HEAD_BYTES {
        file.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)))?;
        file.take(TAIL_BYTES).read_to_end(&mut tail)?;
    }
    Ok((
        String::from_utf8_lossy(&head).into_owned(),
        String::from_utf8_lossy(&tail).into_owned(),
    ))
}

/// Complete JSON records in `text`. A cut at either end leaves a partial
/// line, which does not parse and is skipped.
fn records(text: &str) -> impl DoubleEndedIterator<Item = Value> + '_ {
    text.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(crate) fn parse_claude(
    id: String,
    head: &str,
    tail: &str,
    updated: u64,
) -> Option<PastSession> {
    let mut cwd = None;
    let mut branch = None;
    let mut first_prompt = None;
    for record in records(head) {
        if cwd.is_none() {
            cwd = str_field(&record, "cwd").map(PathBuf::from);
        }
        if branch.is_none() {
            branch = str_field(&record, "gitBranch")
                .filter(|b| *b != "HEAD")
                .map(str::to_string);
        }
        if first_prompt.is_none() {
            first_prompt = claude_user_prompt(&record);
        }
        if cwd.is_some() && branch.is_some() && first_prompt.is_some() {
            break;
        }
    }

    // A name the user gave it outranks the one the agent made up, which
    // outranks what it was first asked. The last of each wins: a session is
    // renamed, and retitled as it goes.
    let mut named = None;
    let mut titled = None;
    for record in records(tail).rev().chain(records(head).rev()) {
        match record.get("type").and_then(Value::as_str) {
            Some("custom-title") if named.is_none() => {
                named = str_field(&record, "customTitle").map(str::to_string);
            }
            Some("ai-title") if titled.is_none() => {
                titled = str_field(&record, "aiTitle").map(str::to_string);
            }
            Some("summary") if titled.is_none() => {
                titled = str_field(&record, "summary").map(str::to_string);
            }
            _ => {}
        }
        if named.is_some() {
            break;
        }
    }
    // A session that was opened and never asked anything has nothing to
    // resume.
    let title = named.or(titled).or(first_prompt)?;
    Some(PastSession {
        agent: CLIAgent::Claude,
        id,
        cwd,
        title,
        branch,
        updated,
    })
}

/// What the user typed, from a user record — not a tool result, not the
/// harness's own injections (`<command-name>`, `<local-command-caveat>`, …).
fn claude_user_prompt(record: &Value) -> Option<String> {
    if record.get("type").and_then(Value::as_str) != Some("user")
        || record.get("isMeta").and_then(Value::as_bool) == Some(true)
        || record.get("isSidechain").and_then(Value::as_bool) == Some(true)
        // Qoder marks a compaction's summary and transcript-only lines.
        || record.get("isCompactSummary").and_then(Value::as_bool) == Some(true)
        || record.get("isVisibleInTranscriptOnly").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let content = record.get("message")?.get("content")?;
    let text = match content {
        Value::String(s) => s.as_str(),
        Value::Array(parts) => parts.iter().find_map(|p| {
            (p.get("type").and_then(Value::as_str) == Some("text"))
                .then(|| p.get("text").and_then(Value::as_str))
                .flatten()
        })?,
        _ => return None,
    };
    prompt_title(text)
}

/// The first line of `text` worth reading as a title, or `None` for text
/// the harness wrote rather than the user.
fn prompt_title(text: &str) -> Option<String> {
    let text = strip_injected(text);
    if text.is_empty() || text.starts_with('<') || text.starts_with("Caveat:") {
        return None;
    }
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut title: String = line.chars().take(TITLE_CHARS).collect();
    if line.chars().count() > TITLE_CHARS {
        title.push('…');
    }
    Some(title)
}

/// `text` without the context blocks agents put in front of what was typed
/// (`<system-reminder>…</system-reminder>` and its kin).
fn strip_injected(text: &str) -> &str {
    const TAGS: [&str; 5] = [
        "system-reminder",
        "system_reminder",
        "hook_context",
        "loaded_context",
        "session_context",
    ];
    let mut text = text.trim();
    'strip: loop {
        for tag in TAGS {
            let open = format!("<{tag}>");
            let close = format!("</{tag}>");
            if let Some(rest) = text.strip_prefix(open.as_str())
                && let Some(end) = rest.find(close.as_str())
            {
                text = rest[end + close.len()..].trim_start();
                continue 'strip;
            }
        }
        return text;
    }
}

/// The text of a message's `content`: a string, or the first text part of a
/// list (`{"type": "text" | "input_text", "text"}`, or a bare `{"text"}`).
fn content_text(content: &Value) -> Option<&str> {
    match content {
        Value::String(s) => Some(s),
        Value::Array(parts) => parts.iter().find_map(|p| {
            let kind = p.get("type").and_then(Value::as_str);
            matches!(kind, None | Some("text" | "input_text"))
                .then(|| p.get("text").and_then(Value::as_str))
                .flatten()
        }),
        _ => None,
    }
}

fn antigravity_sessions(roots: &Roots) -> Vec<PastSession> {
    let db = roots.antigravity.join("conversation_summaries.db");
    let Some(stamp) = db_stamp(&db) else {
        return Vec::new();
    };
    let mut cache = DB_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((seen, sessions)) = cache.get(&db)
        && *seen == stamp
    {
        return sessions.clone();
    }
    let sessions = open_read_only(&db)
        .map(|conn| read_antigravity(&conn))
        .unwrap_or_default();
    cache.insert(db, (stamp, sessions.clone()));
    sessions
}

/// Antigravity CLI's top-level conversations, excluding nested subagent sessions.
pub(crate) fn read_antigravity(conn: &rusqlite::Connection) -> Vec<PastSession> {
    let rows = conn
        .prepare(
            "SELECT conversation_id, title, preview, workspace_uris, \
                    CAST(strftime('%s', last_modified_time) AS INTEGER) \
             FROM conversation_summaries \
             WHERE parent_conversation_id = '' AND nesting_depth = 0 \
             ORDER BY last_modified_time DESC LIMIT ?1",
        )
        .and_then(|mut stmt| {
            stmt.query_map([MAX_SESSIONS as i64], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()
        });
    let rows = match rows {
        Ok(rows) => rows,
        Err(_) => return Vec::new(),
    };
    rows.into_iter()
        .filter_map(|(id, title, preview, uris_json, updated)| {
            let id = id.trim().to_string();
            if id.is_empty() {
                return None;
            }
            let clean = |s: &str| {
                let t = s.trim();
                (!t.is_empty())
                    .then_some(t)
                    .and_then(|t| real_title(Some(t)))
            };
            let title = clean(&title).or_else(|| clean(&preview))?;
            let cwd = serde_json::from_str::<Vec<String>>(&uris_json)
                .ok()
                .and_then(|uris| uris.into_iter().find_map(|u| parse_file_uri_path(&u)));
            Some(PastSession {
                agent: CLIAgent::Antigravity,
                id,
                cwd,
                title,
                branch: None,
                updated: updated.map_or(0, |s| s.max(0) as u64),
            })
        })
        .collect()
}

fn parse_file_uri_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let slash = rest.find('/')?;
    let raw = &rest[slash..];
    let mut bytes = Vec::with_capacity(raw.len());
    let raw_bytes = raw.as_bytes();
    let mut i = 0;
    while i < raw_bytes.len() {
        if raw_bytes[i] == b'%'
            && i + 2 < raw_bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(raw_bytes[i + 1]), hex_val(raw_bytes[i + 2]))
        {
            bytes.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        bytes.push(raw_bytes[i]);
        i += 1;
    }
    let decoded = String::from_utf8(bytes).ok()?;
    if decoded.is_empty() || decoded.contains('\0') {
        return None;
    }
    // Strip leading slash before a Windows drive letter (`file:///C:/...`).
    let normalized = if decoded.as_bytes().get(2) == Some(&b':')
        && decoded.as_bytes().first() == Some(&b'/')
        && decoded
            .as_bytes()
            .get(1)
            .is_some_and(u8::is_ascii_alphabetic)
    {
        &decoded[1..]
    } else {
        decoded.as_str()
    };
    Some(PathBuf::from(normalized))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// A title an agent wrote, or `None` for the placeholder it writes before
/// it has one.
fn real_title(title: Option<&str>) -> Option<String> {
    title
        .filter(|t| !matches!(*t, "New Session" | "Untitled"))
        .map(str::to_string)
}

/// Qwen Code: Claude Code's layout with its own record shapes — the prompt
/// in `message.parts`, a name in a `system`/`custom_title` record.
pub(crate) fn parse_qwen(id: String, head: &str, tail: &str, updated: u64) -> Option<PastSession> {
    let mut cwd = None;
    let mut branch = None;
    let mut first_prompt = None;
    for record in records(head) {
        if cwd.is_none() {
            cwd = str_field(&record, "cwd").map(PathBuf::from);
        }
        if branch.is_none() {
            branch = str_field(&record, "gitBranch")
                .filter(|b| *b != "HEAD")
                .map(str::to_string);
        }
        // What was typed has no subtype; cron, goals and notifications do.
        if first_prompt.is_none()
            && str_field(&record, "type") == Some("user")
            && record.get("subtype").is_none()
        {
            let shown = record
                .get("systemPayload")
                .and_then(|p| str_field(p, "displayText"));
            let typed = record
                .get("message")
                .and_then(|m| m.get("parts"))
                .and_then(content_text);
            first_prompt = shown.or(typed).and_then(prompt_title);
        }
    }
    let named = records(tail)
        .rev()
        .chain(records(head).rev())
        .find_map(|r| {
            (str_field(&r, "type") == Some("system")
                && str_field(&r, "subtype") == Some("custom_title"))
            .then(|| {
                r.get("systemPayload")
                    .and_then(|p| str_field(p, "customTitle"))
            })
            .flatten()
            .map(str::to_string)
        });
    Some(PastSession {
        agent: CLIAgent::Qwen,
        id,
        cwd,
        title: named.or(first_prompt)?,
        branch,
        updated,
    })
}

/// CodeBuddy: Claude Code's directories, OpenAI-style items in them.
pub(crate) fn parse_codebuddy(
    id: String,
    head: &str,
    tail: &str,
    updated: u64,
) -> Option<PastSession> {
    let mut cwd = None;
    let mut first_prompt = None;
    for record in records(head) {
        if cwd.is_none() {
            cwd = str_field(&record, "cwd").map(PathBuf::from);
        }
        if first_prompt.is_some()
            || str_field(&record, "type") != Some("message")
            || str_field(&record, "role") != Some("user")
        {
            continue;
        }
        let injected = record.get("providerData").is_some_and(|d| {
            ["isMeta", "skipRun", "isCompactInternal"]
                .iter()
                .any(|k| d.get(*k).and_then(Value::as_bool) == Some(true))
                || str_field(d, "agent") == Some("compact")
                || d.get("teammateMessage").is_some()
        });
        if !injected {
            first_prompt = record
                .get("content")
                .and_then(content_text)
                .and_then(prompt_title);
        }
    }
    let mut named = None;
    let mut titled = None;
    for record in records(tail).rev().chain(records(head).rev()) {
        match str_field(&record, "type") {
            Some("custom-title") if named.is_none() => {
                named = str_field(&record, "customTitle").map(str::to_string);
            }
            Some("ai-title") if titled.is_none() => {
                titled = str_field(&record, "aiTitle").map(str::to_string);
            }
            Some("topic") if titled.is_none() => {
                titled = str_field(&record, "topic").map(str::to_string);
            }
            _ => {}
        }
    }
    Some(PastSession {
        agent: CLIAgent::CodeBuddy,
        id,
        cwd,
        title: named.or(titled).or(first_prompt)?,
        branch: None,
        updated,
    })
}

/// Gemini CLI: an event log. The first line carries the id, `$set` lines
/// update it and name the session, and the file does not say where it ran
/// — `cwd` comes from beside it.
pub(crate) fn parse_gemini(
    head: &str,
    tail: &str,
    cwd: Option<PathBuf>,
    updated: u64,
) -> Option<PastSession> {
    let mut id = None;
    let mut summary = None;
    let mut first_prompt = None;
    for record in records(head).chain(records(tail)) {
        let set = record.get("$set").unwrap_or(&record);
        if let Some(sid) = str_field(set, "sessionId") {
            id = Some(sid.to_string());
        }
        if let Some(s) = record.get("$set").and_then(|s| str_field(s, "summary")) {
            summary = Some(s.to_string());
        }
        if first_prompt.is_none() && str_field(&record, "type") == Some("user") {
            first_prompt = record
                .get("content")
                .and_then(content_text)
                // Slash commands and `?` help are talking to the CLI.
                .filter(|t| !t.trim_start().starts_with(['/', '?']))
                .and_then(prompt_title);
        }
    }
    Some(PastSession {
        agent: CLIAgent::Gemini,
        id: id?,
        cwd,
        title: summary.or(first_prompt)?,
        branch: None,
        updated,
    })
}

/// Pi and Oh My Pi: a `session` header (after Oh My Pi's fixed-width
/// `title` line, when it has one), then the conversation.
pub(crate) fn parse_pi(
    agent: CLIAgent,
    head: &str,
    tail: &str,
    updated: u64,
) -> Option<PastSession> {
    let mut id = None;
    let mut cwd = None;
    let mut titled = None;
    let mut first_prompt = None;
    for record in records(head) {
        match str_field(&record, "type") {
            Some("title") if titled.is_none() => titled = real_title(str_field(&record, "title")),
            Some("session") if id.is_none() => {
                id = str_field(&record, "id").map(str::to_string);
                cwd = str_field(&record, "cwd").map(PathBuf::from);
                if titled.is_none() {
                    titled = real_title(str_field(&record, "title"));
                }
            }
            Some("message") if first_prompt.is_none() => {
                let message = record.get("message");
                if message.and_then(|m| str_field(m, "role")) == Some("user") {
                    first_prompt = message
                        .and_then(|m| m.get("content"))
                        .and_then(content_text)
                        .and_then(prompt_title);
                }
            }
            _ => {}
        }
    }
    // A name given in the session outranks the title line, which Oh My Pi
    // rewrites in place and so is already the newest.
    let mut named = None;
    let mut summary = None;
    for record in records(tail).rev().chain(records(head).rev()) {
        match str_field(&record, "type") {
            Some("session_info") if named.is_none() => {
                named = str_field(&record, "name").map(str::to_string);
            }
            Some("compaction") if summary.is_none() => {
                summary = str_field(&record, "shortSummary").map(str::to_string);
            }
            _ => {}
        }
    }
    Some(PastSession {
        agent,
        id: id?,
        cwd,
        title: named.or(titled).or(summary).or(first_prompt)?,
        branch: None,
        updated,
    })
}

/// Kimi Code: a session is a directory, `state.json` its summary. Both
/// shapes the file has had are read.
pub(crate) fn parse_kimi(dir: &str, text: &str, updated: u64) -> Option<PastSession> {
    let state: Value = serde_json::from_str(text).ok()?;
    if state.get("archived").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let title = real_title(str_field(&state, "title"))
        .or_else(|| str_field(&state, "lastPrompt").and_then(prompt_title))?;
    Some(PastSession {
        agent: CLIAgent::Kimi,
        id: str_field(&state, "id").unwrap_or(dir).to_string(),
        cwd: str_field(&state, "cwd")
            .or_else(|| str_field(&state, "workDir"))
            .map(PathBuf::from),
        title,
        branch: None,
        updated,
    })
}

/// Copilot CLI: `session.start` says where and on what branch; a name, if
/// the session has one, is in `workspace.yaml`.
pub(crate) fn parse_copilot(
    head: &str,
    workspace: Option<&str>,
    updated: u64,
) -> Option<PastSession> {
    let workspace: Option<serde_yaml::Value> = workspace.and_then(|w| serde_yaml::from_str(w).ok());
    let yaml = |key: &str| {
        workspace
            .as_ref()
            .and_then(|w| w.get(key))
            .and_then(serde_yaml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let mut id = yaml("id");
    let mut cwd = yaml("cwd").map(PathBuf::from);
    let mut branch = yaml("branch");
    let mut first_prompt = None;
    for record in records(head) {
        let Some(data) = record.get("data") else {
            continue;
        };
        match str_field(&record, "type") {
            Some("session.start") => {
                id = id.or_else(|| str_field(data, "sessionId").map(str::to_string));
                let context = data.get("context");
                cwd = cwd.or_else(|| context.and_then(|c| str_field(c, "cwd")).map(PathBuf::from));
                branch = branch.or_else(|| {
                    context
                        .and_then(|c| str_field(c, "branch"))
                        .map(str::to_string)
                });
            }
            // What was typed has no source; autopilot and subagents do.
            Some("user.message")
                if first_prompt.is_none()
                    && str_field(data, "source").is_none()
                    && data.get("isAutopilotContinuation").and_then(Value::as_bool)
                        != Some(true)
                    && record.get("agentId").is_none() =>
            {
                first_prompt = str_field(data, "content")
                    .map(|t| {
                        ["<system_reminder>", "<reminder>"]
                            .iter()
                            .filter_map(|tag| t.find(tag))
                            .min()
                            .map_or(t, |at| &t[..at])
                    })
                    .and_then(prompt_title);
            }
            _ => {}
        }
    }
    Some(PastSession {
        agent: CLIAgent::Copilot,
        id: id?,
        cwd,
        title: yaml("name").or(first_prompt)?,
        branch,
        updated,
    })
}

/// Droid: a `session_start` line with the id, title and directory, then the
/// conversation.
pub(crate) fn parse_droid(head: &str, updated: u64) -> Option<PastSession> {
    let mut start = None;
    let mut first_prompt = None;
    for record in records(head) {
        match str_field(&record, "type") {
            Some("session_start") if start.is_none() => start = Some(record),
            Some("message") if first_prompt.is_none() && record.get("hookEventName").is_none() => {
                let message = record.get("message");
                if message.and_then(|m| str_field(m, "role")) == Some("user") {
                    first_prompt = message
                        .and_then(|m| m.get("content"))
                        .and_then(content_text)
                        .and_then(prompt_title);
                }
            }
            _ => {}
        }
        if start.is_some() && first_prompt.is_some() {
            break;
        }
    }
    let start = start?;
    Some(PastSession {
        agent: CLIAgent::Droid,
        id: str_field(&start, "id")?.to_string(),
        cwd: str_field(&start, "cwd").map(PathBuf::from),
        title: real_title(str_field(&start, "title")).or(first_prompt)?,
        branch: None,
        updated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(v: serde_json::Value) -> String {
        format!("{v}\n")
    }

    fn user(text: &str) -> String {
        line(serde_json::json!({
            "type": "user",
            "cwd": "/repo",
            "gitBranch": "main",
            "message": {"role": "user", "content": text},
        }))
    }

    #[test]
    fn the_harness_is_not_the_user() {
        let head = [
            line(serde_json::json!({"type": "mode", "sessionId": "s"})),
            user("<command-name>/clear</command-name>"),
            user("Caveat: The messages below were generated by the user"),
            user("fix the flaky test\nit fails on CI"),
        ]
        .concat();
        let s = parse_claude("s".into(), &head, "", 7).expect("a session");
        assert_eq!(s.title, "fix the flaky test");
        assert_eq!(s.cwd.as_deref(), Some(Path::new("/repo")));
        assert_eq!(s.branch.as_deref(), Some("main"));
        assert_eq!(s.updated, 7);
    }

    #[test]
    fn a_name_beats_a_generated_title_beats_the_first_prompt() {
        let head = user("first thing asked");
        let titled = [
            line(serde_json::json!({"type": "ai-title", "aiTitle": "Old title"})),
            line(serde_json::json!({"type": "ai-title", "aiTitle": "Flaky test fix"})),
        ]
        .concat();
        let s = parse_claude("s".into(), &head, &titled, 0).unwrap();
        assert_eq!(s.title, "Flaky test fix", "the last title wins");

        let named = format!(
            "{}{titled}",
            line(serde_json::json!({"type": "custom-title", "customTitle": "ci work"}))
        );
        let s = parse_claude("s".into(), &head, &named, 0).unwrap();
        assert_eq!(s.title, "ci work");

        let s = parse_claude("s".into(), &head, "", 0).unwrap();
        assert_eq!(s.title, "first thing asked");
    }

    #[test]
    fn a_session_never_asked_anything_is_not_listed() {
        let head = user("<command-name>/clear</command-name>");
        assert!(parse_claude("s".into(), &head, "", 0).is_none());
    }

    #[test]
    fn a_line_cut_by_the_read_is_skipped_not_fatal() {
        let head = format!("{}{{\"type\":\"user\",\"mess", user("real prompt"));
        let tail = format!("t\":1}}\n{}", user("later"));
        let s = parse_claude("s".into(), &head, &tail, 0).unwrap();
        assert_eq!(s.title, "real prompt");
    }

    #[test]
    fn prompt_parts_and_tool_results() {
        let tool = line(serde_json::json!({
            "type": "user",
            "message": {"content": [{"type": "tool_result", "content": "ok"}]},
        }));
        let parts = line(serde_json::json!({
            "type": "user",
            "message": {"content": [{"type": "text", "text": "look at this"}]},
        }));
        let s = parse_claude("s".into(), &format!("{tool}{parts}"), "", 0).unwrap();
        assert_eq!(s.title, "look at this");
    }

    #[test]
    fn a_long_prompt_is_cut_to_a_title() {
        let long = "x".repeat(TITLE_CHARS + 10);
        let s = parse_claude("s".into(), &user(&long), "", 0).unwrap();
        assert_eq!(s.title.chars().count(), TITLE_CHARS + 1);
        assert!(s.title.ends_with('…'));
    }

    #[test]
    fn scan_reads_sessions_not_subagent_transcripts() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join(".claude/projects/-repo");
        std::fs::create_dir_all(project.join("abc/subagents")).unwrap();
        std::fs::write(project.join("abc.jsonl"), user("hello")).unwrap();
        std::fs::write(project.join("abc/subagents/agent-1.jsonl"), user("sub")).unwrap();
        std::fs::write(project.join("empty.jsonl"), "").unwrap();
        let found = scan(&Roots::under(home.path()), &[]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "abc");
        assert_eq!(found[0].title, "hello");
    }

    fn codex_meta(extra: serde_json::Value) -> String {
        let mut payload = serde_json::json!({
            "id": "0199-abc",
            "cwd": "/work",
            "git": {"branch": "feature"},
        });
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        line(serde_json::json!({"type": "session_meta", "payload": payload}))
    }

    fn codex_user(text: &str) -> String {
        line(serde_json::json!({
            "type": "event_msg",
            "payload": {"type": "user_message", "message": text},
        }))
    }

    const RECOVERED_CODEX_ID: &str = "01a22bfd-78c3-7360-8465-2811cfec935c";

    fn codex_pane_without_id() -> crate::core::machine::PaneRecord {
        let mut pane = crate::core::machine::PaneRecord::new(738);
        pane.cwd = Some("/work".into());
        pane.osc_title = Some("codex | tty7 | Ready | 01a22bfd-78c3-7360-8465-2811c...".into());
        pane.agent = Some(crate::core::machine::AgentFacts {
            program_resume: None,
            agent: CLIAgent::Codex,
            session_id: None,
            launch_argv: Some(vec!["codex".into()]),
            status: None,
        });
        pane
    }

    fn write_recovery_rollout(roots: &Roots, id: &str, extra: Value) -> PathBuf {
        let dir = roots.codex.join("sessions/2026/11/30");
        std::fs::create_dir_all(&dir).unwrap();
        let mut meta = json!({"id": id});
        meta.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let path = dir.join(format!("rollout-time-{id}.jsonl"));
        std::fs::write(&path, codex_meta(meta)).unwrap();
        path
    }

    #[test]
    fn codex_recovery_matches_the_saved_title_without_a_prompt_or_history_limit() {
        let home = tempfile::tempdir().unwrap();
        let roots = Roots::under(home.path());
        write_recovery_rollout(&roots, RECOVERED_CODEX_ID, json!({}));
        for i in 0..=MAX_SESSIONS {
            let id = format!("00000000-0000-0000-0000-{i:012x}");
            write_recovery_rollout(&roots, &id, json!({}));
        }
        let mut panes = [codex_pane_without_id()];
        assert!(recover_codex_sessions(&mut panes, Some(&roots)));
        assert_eq!(
            panes[0].agent.as_ref().unwrap().session_id.as_deref(),
            Some(RECOVERED_CODEX_ID)
        );
        assert!(
            !recover_codex_sessions(&mut panes, Some(&roots)),
            "already captured IDs are unchanged"
        );
    }

    #[test]
    fn codex_recovery_rejects_ambiguous_prefixes_and_other_directories() {
        let home = tempfile::tempdir().unwrap();
        let roots = Roots::under(home.path());
        write_recovery_rollout(&roots, RECOVERED_CODEX_ID, json!({"cwd": "/else"}));
        let mut panes = [codex_pane_without_id()];
        assert!(!recover_codex_sessions(&mut panes, Some(&roots)));
        let other = "01a22bfd-78c3-7360-8465-2811c0000000";
        write_recovery_rollout(&roots, other, json!({}));
        assert!(
            recover_codex_sessions(&mut panes, Some(&roots)),
            "only the same directory matches"
        );
        assert_eq!(
            panes[0].agent.as_ref().unwrap().session_id.as_deref(),
            Some(other)
        );
        panes[0] = codex_pane_without_id();
        write_recovery_rollout(&roots, RECOVERED_CODEX_ID, json!({}));
        assert!(
            !recover_codex_sessions(&mut panes, Some(&roots)),
            "two sessions in the directory cannot be guessed"
        );
    }

    #[test]
    fn codex_recovery_keeps_reported_ids_and_prefers_explicit_resume_arguments() {
        let home = tempfile::tempdir().unwrap();
        let roots = Roots::under(home.path());
        write_recovery_rollout(&roots, RECOVERED_CODEX_ID, json!({}));
        let mut panes = [codex_pane_without_id()];
        let other = "01a0cc92-c783-7732-be55-c22ef2f4ccae";
        panes[0].agent.as_mut().unwrap().launch_argv =
            Some(vec!["codex".into(), "resume".into(), other.into()]);
        assert!(
            recover_codex_sessions(&mut panes, None),
            "argv needs no history or home directory"
        );
        assert_eq!(
            panes[0].agent.as_ref().unwrap().session_id.as_deref(),
            Some(other)
        );
        assert!(!recover_codex_sessions(&mut panes, Some(&roots)));
        assert_eq!(
            panes[0].agent.as_ref().unwrap().session_id.as_deref(),
            Some(other)
        );
    }

    #[test]
    fn codex_recovery_requires_a_valid_saved_identity_and_user_metadata() {
        let home = tempfile::tempdir().unwrap();
        let roots = Roots::under(home.path());
        let path = write_recovery_rollout(
            &roots,
            RECOVERED_CODEX_ID,
            json!({"source": {"subagent": "worker"}}),
        );
        let mut panes = [codex_pane_without_id()];
        assert!(!recover_codex_sessions(&mut panes, Some(&roots)));
        std::fs::write(path, "broken metadata\n").unwrap();
        assert!(!recover_codex_sessions(&mut panes, Some(&roots)));
        write_recovery_rollout(&roots, RECOVERED_CODEX_ID, json!({}));
        for title in [
            "codex | tty7 | Ready",
            "codex | tty7 | Ready | 01a...",
            "task | tty7 | Ready | 01a22bfd...",
            "codex | tty7 | Ready | 01a22bfd",
            "codex | tty7 | Ready | 01a22bfd-zzzz...",
            "codex | tty7 | Ready | 01a22bfd... | other",
        ] {
            panes[0].osc_title = Some(title.into());
            assert!(!recover_codex_sessions(&mut panes, Some(&roots)), "{title}");
        }
        panes[0] = codex_pane_without_id();
        panes[0].cwd = None;
        assert!(!recover_codex_sessions(&mut panes, Some(&roots)));
        panes[0] = codex_pane_without_id();
        panes[0].agent.as_mut().unwrap().agent = CLIAgent::Claude;
        assert!(!recover_codex_sessions(&mut panes, Some(&roots)));
    }

    #[test]
    fn codex_recovery_accepts_full_ids_and_unicode_ellipsis_in_status_titles() {
        let home = tempfile::tempdir().unwrap();
        let roots = Roots::under(home.path());
        write_recovery_rollout(&roots, RECOVERED_CODEX_ID, json!({}));
        for token in [RECOVERED_CODEX_ID, "01a22bfd-78c3-7360-8465-2811c…"] {
            let mut panes = [codex_pane_without_id()];
            panes[0].osc_title = Some(format!("codex | tty7 | Working | {token}"));
            assert!(recover_codex_sessions(&mut panes, Some(&roots)));
            assert_eq!(
                panes[0].agent.as_ref().unwrap().session_id.as_deref(),
                Some(RECOVERED_CODEX_ID)
            );
        }
    }

    #[test]
    fn codex_recovery_does_not_borrow_local_history_for_native_ssh_panes() {
        let home = tempfile::tempdir().unwrap();
        let roots = Roots::under(home.path());
        write_recovery_rollout(&roots, RECOVERED_CODEX_ID, json!({}));
        let mut panes = [codex_pane_without_id()];
        panes[0].ssh_spec = Some(Box::new(
            serde_json::from_value(json!({
                "host": "remote.example",
                "port": 22,
                "user": "dev",
                "auth_mode": "auto"
            }))
            .unwrap(),
        ));
        assert!(!recover_codex_sessions(&mut panes, Some(&roots)));
        assert!(panes[0].agent.as_ref().unwrap().session_id.is_none());
    }

    #[test]
    fn antigravity_recovery_restores_session_id_from_saved_launch_argv() {
        let agy_pane = |argv: Vec<&str>, ssh: bool| {
            let mut pane = crate::core::machine::PaneRecord::new(2);
            pane.cwd = Some("/work".into());
            pane.ssh_spec = ssh.then(|| {
                Box::new(
                    serde_json::from_value(json!({
                        "host": "remote.example",
                        "port": 22,
                        "user": "dev",
                        "auth_mode": "auto"
                    }))
                    .unwrap(),
                )
            });
            pane.agent = Some(crate::core::machine::AgentFacts {
                program_resume: None,
                agent: CLIAgent::Antigravity,
                session_id: None,
                launch_argv: Some(argv.into_iter().map(str::to_string).collect()),
                status: None,
            });
            pane
        };

        let mut panes = [
            agy_pane(vec!["agy", "--conversation", "agy-restored-1"], false),
            agy_pane(vec!["agy", "--continue"], false),
            agy_pane(vec!["agy", "--conversation", "agy-ssh-1"], true),
        ];
        assert!(recover_codex_sessions(&mut panes, None));
        assert_eq!(
            panes[0].agent.as_ref().unwrap().session_id.as_deref(),
            Some("agy-restored-1")
        );
        assert!(panes[1].agent.as_ref().unwrap().session_id.is_none());
        assert!(panes[2].agent.as_ref().unwrap().session_id.is_none());
    }

    #[test]
    fn live_codex_titles_follow_renames_and_match_the_full_session_id() {
        let home = tempfile::tempdir().unwrap();
        let roots = Roots::under(home.path());
        let sessions = roots.codex.join("sessions/2026/11/19");
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::write(
            sessions.join("rollout-time-0199-abc.jsonl"),
            format!("{}{}", codex_meta(json!({})), codex_user("First prompt")),
        )
        .unwrap();
        let mut key = SessionKey {
            agent: CLIAgent::Codex,
            id: "0199-abc".into(),
        };
        assert_eq!(session_title(&roots, &key).as_deref(), Some("First prompt"));
        let other = SessionKey {
            agent: CLIAgent::Codex,
            id: "0199-other".into(),
        };
        std::fs::write(
            sessions.join("rollout-time-0199-other.jsonl"),
            format!(
                "{}{}",
                codex_meta(json!({"id": "0199-other"})),
                codex_user("Another task in the same directory")
            ),
        )
        .unwrap();
        assert_eq!(
            session_title(&roots, &other).as_deref(),
            Some("Another task in the same directory")
        );
        let index = roots.codex.join("session_index.jsonl");
        std::fs::write(
            &index,
            line(json!({"id":"0199-abc", "thread_name":"Generated"})),
        )
        .unwrap();
        assert_eq!(session_title(&roots, &key).as_deref(), Some("Generated"));
        std::fs::write(
            &index,
            format!(
                "{}{}{}",
                line(json!({"id":"0199-abc", "thread_name":"Generated"})),
                line(json!({"id":"0199-abc", "thread_name":"Renamed"})),
                line(json!({"id":"0199-other", "thread_name":"Other chat"})),
            ),
        )
        .unwrap();
        assert_eq!(session_title(&roots, &key).as_deref(), Some("Renamed"));
        assert_eq!(session_title(&roots, &other).as_deref(), Some("Other chat"));
        key.id = "abc".into();
        assert_eq!(
            session_title(&roots, &key),
            None,
            "short IDs cannot match a rollout"
        );
        key.id = "0199-abc".into();
        key.agent = CLIAgent::Claude;
        assert_eq!(
            session_title(&roots, &key),
            None,
            "agent type is part of the identity"
        );
        key.id.clear();
        assert_eq!(session_title(&roots, &key), None);
    }

    #[test]
    fn live_claude_titles_bypass_the_recent_list_cap_and_follow_custom_names() {
        let home = tempfile::tempdir().unwrap();
        let roots = Roots::under(home.path());
        let project = roots.claude.join("projects/-repo");
        std::fs::create_dir_all(&project).unwrap();
        let path = project.join("old-session.jsonl");
        std::fs::write(&path, user("Original request")).unwrap();
        let old = UNIX_EPOCH + std::time::Duration::from_secs(1);
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(old))
            .unwrap();
        for n in 0..MAX_SESSIONS {
            std::fs::write(project.join(format!("new-{n}.jsonl")), user("New chat")).unwrap();
        }
        assert!(!scan(&roots, &[]).iter().any(|s| s.id == "old-session"));
        let key = SessionKey {
            agent: CLIAgent::Claude,
            id: "old-session".into(),
        };
        assert_eq!(
            session_title(&roots, &key).as_deref(),
            Some("Original request")
        );
        std::fs::write(
            &path,
            format!(
                "{}{}{}",
                user("Original request"),
                line(json!({"type":"ai-title", "aiTitle":"Generated title"})),
                line(json!({"type":"custom-title", "customTitle":"My task"})),
            ),
        )
        .unwrap();
        assert_eq!(session_title(&roots, &key).as_deref(), Some("My task"));
        let missing = SessionKey {
            id: "missing".into(),
            ..key
        };
        assert_eq!(session_title(&roots, &missing), None);
    }

    #[test]
    fn a_codex_rollout_is_named_by_what_was_typed_not_the_injected_context() {
        let injected = line(serde_json::json!({
            "type": "response_item",
            "payload": {"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": "<environment_context>…"}]},
        }));
        let head = [
            codex_meta(serde_json::json!({})),
            injected,
            codex_user("add a retry"),
        ]
        .concat();
        let s = parse_codex(&head, 3).expect("a session");
        assert_eq!(s.agent, CLIAgent::Codex);
        assert_eq!(s.id, "0199-abc");
        assert_eq!(s.title, "add a retry");
        assert_eq!(s.cwd.as_deref(), Some(Path::new("/work")));
        assert_eq!(s.branch.as_deref(), Some("feature"));
    }

    #[test]
    fn a_rollout_codex_ran_for_itself_is_not_listed() {
        for extra in [
            serde_json::json!({"source": "subagent"}),
            serde_json::json!({"source": {"subagent": "review"}}),
            serde_json::json!({"thread_source": "automation"}),
        ] {
            let head = format!("{}{}", codex_meta(extra.clone()), codex_user("x"));
            assert!(parse_codex(&head, 0).is_none(), "{extra}");
        }
        let head = format!(
            "{}{}",
            codex_meta(serde_json::json!({"source": "cli"})),
            codex_user("x")
        );
        assert!(parse_codex(&head, 0).is_some());
    }

    #[test]
    fn codex_sessions_take_the_name_from_its_index() {
        let home = tempfile::tempdir().unwrap();
        let codex = home.path().join(".codex");
        let day = codex.join("sessions/2026/09/26");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join("rollout-2026-09-26T10-00-00-0199-abc.jsonl"),
            format!("{}{}", codex_meta(serde_json::json!({})), codex_user("hi")),
        )
        .unwrap();
        std::fs::write(
            codex.join("session_index.jsonl"),
            [
                line(serde_json::json!({"id": "0199-abc", "thread_name": "Old"})),
                line(serde_json::json!({"id": "0199-abc", "thread_name": "Retry logic"})),
            ]
            .concat(),
        )
        .unwrap();
        let found = scan(&Roots::under(home.path()), &[]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].title, "Retry logic");
    }

    use serde_json::json;

    fn lines(records: &[serde_json::Value]) -> String {
        records.iter().map(|r| line(r.clone())).collect()
    }

    #[test]
    fn injected_context_in_front_of_a_prompt_is_not_its_title() {
        assert_eq!(
            prompt_title("<system-reminder>\ntoday is Monday\n</system-reminder>\nfix the build"),
            Some("fix the build".into())
        );
        assert_eq!(prompt_title("<command-name>/clear</command-name>"), None);
    }

    #[test]
    fn qwen_takes_its_name_from_a_custom_title_record_and_skips_cron_turns() {
        let head = lines(&[
            json!({"type": "user", "subtype": "cron", "cwd": "/q", "gitBranch": "dev",
                "message": {"role": "user", "parts": [{"text": "scheduled"}]}}),
            json!({"type": "user", "cwd": "/q",
                "message": {"role": "user", "parts": [{"text": "add tests"}]}}),
        ]);
        let s = parse_qwen("u1".into(), &head, "", 0).unwrap();
        assert_eq!(
            (s.agent, s.title.as_str(), s.branch.as_deref()),
            (CLIAgent::Qwen, "add tests", Some("dev"))
        );
        assert_eq!(s.cwd.as_deref(), Some(Path::new("/q")));
        let tail = line(json!({"type": "system", "subtype": "custom_title",
            "systemPayload": {"customTitle": "Test work"}}));
        assert_eq!(
            parse_qwen("u1".into(), &head, &tail, 0).unwrap().title,
            "Test work"
        );
    }

    #[test]
    fn codebuddy_reads_openai_style_items() {
        let head = lines(&[
            json!({"type": "message", "role": "user", "cwd": "/cb",
                "content": [{"type": "input_text", "text": "internal"}],
                "providerData": {"isMeta": true}}),
            json!({"type": "message", "role": "user", "cwd": "/cb",
                "content": [{"type": "input_text", "text": "refactor auth"}]}),
        ]);
        let s = parse_codebuddy("c1".into(), &head, "", 0).unwrap();
        assert_eq!(
            (s.agent, s.title.as_str()),
            (CLIAgent::CodeBuddy, "refactor auth")
        );
        let tail = line(json!({"type": "ai-title", "aiTitle": "Auth refactor"}));
        assert_eq!(
            parse_codebuddy("c1".into(), &head, &tail, 0).unwrap().title,
            "Auth refactor"
        );
    }

    #[test]
    fn gemini_takes_the_id_from_the_log_and_a_summary_over_the_prompt() {
        let head = lines(&[
            json!({"sessionId": "g-full-id", "projectHash": "h", "startTime": "t"}),
            json!({"id": "m1", "type": "user", "content": [{"text": "/help"}]}),
            json!({"id": "m2", "type": "user", "content": [{"text": "explain the parser"}]}),
        ]);
        let s = parse_gemini(&head, "", Some("/g".into()), 0).unwrap();
        assert_eq!(
            (s.id.as_str(), s.title.as_str()),
            ("g-full-id", "explain the parser")
        );
        assert_eq!(s.cwd.as_deref(), Some(Path::new("/g")));
        let tail = line(json!({"$set": {"summary": "Parser walkthrough"}}));
        assert_eq!(
            parse_gemini(&head, &tail, None, 0).unwrap().title,
            "Parser walkthrough"
        );
    }

    #[test]
    fn pi_and_oh_my_pi_read_the_header_after_an_optional_title_line() {
        let pi = lines(&[
            json!({"type": "session", "version": 3, "id": "p1", "cwd": "/pi"}),
            json!({"type": "custom_message", "content": "extension text"}),
            json!({"type": "message", "message": {"role": "user", "content": "write docs"}}),
        ]);
        let s = parse_pi(CLIAgent::Pi, &pi, "", 0).unwrap();
        assert_eq!((s.id.as_str(), s.title.as_str()), ("p1", "write docs"));
        let named = line(json!({"type": "session_info", "name": "Docs pass"}));
        assert_eq!(
            parse_pi(CLIAgent::Pi, &pi, &named, 0).unwrap().title,
            "Docs pass"
        );

        let omp = format!(
            "{}{pi}",
            line(json!({"type": "title", "v": 1, "title": "Auto title", "source": "auto"}))
        );
        let s = parse_pi(CLIAgent::OhMyPi, &omp, "", 0).unwrap();
        assert_eq!(
            (s.agent, s.title.as_str()),
            (CLIAgent::OhMyPi, "Auto title")
        );
    }

    #[test]
    fn kimi_reads_both_state_shapes_and_leaves_archived_ones_out() {
        let v2 = json!({"id": "session_k1", "cwd": "/k", "title": "New Session",
            "lastPrompt": "port the tests", "updatedAt": 1})
        .to_string();
        let s = parse_kimi("session_k1", &v2, 0).unwrap();
        assert_eq!(
            (s.id.as_str(), s.title.as_str()),
            ("session_k1", "port the tests")
        );
        let v0 = json!({"title": "Porting", "workDir": "/k0"}).to_string();
        let s = parse_kimi("dir-id", &v0, 0).unwrap();
        assert_eq!(
            (s.id.as_str(), s.cwd.as_deref()),
            ("dir-id", Some(Path::new("/k0")))
        );
        let archived = json!({"id": "x", "title": "t", "archived": true}).to_string();
        assert!(parse_kimi("x", &archived, 0).is_none());
    }

    #[test]
    fn copilot_prefers_the_workspace_name_and_skips_autopilot_turns() {
        let head = lines(&[
            json!({"type": "session.start", "data": {"sessionId": "cp1",
                "context": {"cwd": "/cp", "branch": "main"}}}),
            json!({"type": "user.message", "data": {"content": "go on",
                "isAutopilotContinuation": true}}),
            json!({"type": "user.message",
                "data": {"content": "bump deps<system_reminder>x</system_reminder>"}}),
        ]);
        let s = parse_copilot(&head, None, 0).unwrap();
        assert_eq!(
            (s.id.as_str(), s.title.as_str(), s.branch.as_deref()),
            ("cp1", "bump deps", Some("main"))
        );
        let s = parse_copilot(&head, Some("id: cp1\nname: Dependency bump\n"), 0).unwrap();
        assert_eq!(s.title, "Dependency bump");
    }

    #[test]
    fn droid_reads_its_session_start_line() {
        let head = lines(&[
            json!({"type": "session_start", "id": "d1", "title": "", "cwd": "/d", "version": 2}),
            json!({"type": "message", "message": {"role": "user",
                "content": [{"type": "text", "text": "triage the issue"}]}}),
        ]);
        let s = parse_droid(&head, 0).unwrap();
        assert_eq!(
            (s.id.as_str(), s.title.as_str()),
            ("d1", "triage the issue")
        );
    }

    fn opencode_db(path: &Path) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT,
                directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER,
                time_archived INTEGER);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT,
                time_created INTEGER, data TEXT);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT,
                data TEXT);
             INSERT INTO session VALUES
                ('ses_named', 'p', NULL, 'C:/oc', 'Fix login', 0, 2000, NULL),
                ('ses_default', 'p', NULL, '/oc', 'New session - 2026-09-27T10:00:00.000Z',
                    0, 5000, NULL),
                ('ses_child', 'p', 'ses_named', '/oc', 'sub', 0, 9000, NULL),
                ('ses_archived', 'p', NULL, '/oc', 'old', 0, 9000, 1);
             INSERT INTO message VALUES
                ('m1', 'ses_default', 1, '{\"role\":\"user\"}');
             INSERT INTO part VALUES
                ('a', 'm1', 'ses_default', '{\"type\":\"text\",\"text\":\"ctx\",\"synthetic\":true}'),
                ('b', 'm1', 'ses_default', '{\"type\":\"text\",\"text\":\"add dark mode\"}');",
        )
        .unwrap();
        conn
    }

    #[test]
    fn opencode_lists_top_level_sessions_and_names_placeholders_by_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let conn = opencode_db(&dir.path().join("opencode.db"));
        let found: Vec<(String, String, u64)> = read_opencode(&conn)
            .into_iter()
            .map(|s| (s.id, s.title, s.updated))
            .collect();
        assert_eq!(
            found,
            vec![
                ("ses_default".into(), "add dark mode".into(), 5),
                ("ses_named".into(), "Fix login".into(), 2),
            ]
        );
    }

    #[test]
    fn live_antigravity_titles_read_the_cli_database_and_follow_wal_renames() {
        let home = tempfile::tempdir().unwrap();
        let roots = Roots::under(home.path());
        let cli = home.path().join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&cli).unwrap();
        let conn = rusqlite::Connection::open(cli.join("conversation_summaries.db")).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, title TEXT);
             INSERT INTO conversation_summaries VALUES ('agy-session-1', '  Fix sidebar  ');
             INSERT INTO conversation_summaries VALUES ('agy-session-10', 'Other session');",
        )
        .unwrap();
        let ide = home.path().join(".gemini/antigravity");
        std::fs::create_dir_all(&ide).unwrap();
        rusqlite::Connection::open(ide.join("conversation_summaries.db")).unwrap()
            .execute_batch(
                "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, title TEXT);
                 INSERT INTO conversation_summaries VALUES ('agy-session-1', 'Unrelated IDE title');",
            ).unwrap();
        let mut key = SessionKey {
            agent: CLIAgent::Antigravity,
            id: "agy-session-1".into(),
        };
        assert_eq!(session_title(&roots, &key).as_deref(), Some("Fix sidebar"));
        conn.execute(
            "UPDATE conversation_summaries SET title = 'Renamed live' WHERE conversation_id = ?1",
            [&key.id],
        )
        .unwrap();
        assert_eq!(session_title(&roots, &key).as_deref(), Some("Renamed live"));
        for id in ["agy-session", "missing", "' OR 1=1 --"] {
            key.id = id.into();
            assert_eq!(session_title(&roots, &key), None);
        }
        key.id = "agy-session-1".into();
        conn.execute(
            "UPDATE conversation_summaries SET title = '  ' WHERE conversation_id = ?1",
            [&key.id],
        )
        .unwrap();
        assert_eq!(session_title(&roots, &key), None);
    }

    #[test]
    fn live_antigravity_titles_fall_back_to_preview_when_title_is_blank() {
        let home = tempfile::tempdir().unwrap();
        let roots = Roots::under(home.path());
        let cli = home.path().join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&cli).unwrap();
        let conn = rusqlite::Connection::open(cli.join("conversation_summaries.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                preview TEXT NOT NULL DEFAULT ''
             );
             INSERT INTO conversation_summaries VALUES
                ('agy-named', 'Explicit Title', 'Fallback Preview'),
                ('agy-preview', '   ', '  Fallback Preview  '),
                ('agy-empty', '   ', '   ');",
        )
        .unwrap();

        assert_eq!(
            session_title(
                &roots,
                &SessionKey {
                    agent: CLIAgent::Antigravity,
                    id: "agy-named".into(),
                },
            )
            .as_deref(),
            Some("Explicit Title")
        );
        assert_eq!(
            session_title(
                &roots,
                &SessionKey {
                    agent: CLIAgent::Antigravity,
                    id: "agy-preview".into(),
                },
            )
            .as_deref(),
            Some("Fallback Preview")
        );
        assert_eq!(
            session_title(
                &roots,
                &SessionKey {
                    agent: CLIAgent::Antigravity,
                    id: "agy-empty".into(),
                },
            ),
            None
        );
    }

    #[test]
    fn missing_or_corrupt_antigravity_history_does_not_create_a_database() {
        let local = tempfile::tempdir().unwrap();
        let roots = Roots::under(local.path());
        let key = SessionKey {
            agent: CLIAgent::Antigravity,
            id: "same-id".into(),
        };
        assert_eq!(session_title(&roots, &key), None);
        let path = local
            .path()
            .join(".gemini/antigravity-cli/conversation_summaries.db");
        assert!(!path.exists());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "invalid database").unwrap();
        assert_eq!(session_title(&roots, &key), None);
    }

    #[test]
    fn live_opencode_titles_read_the_exact_session_and_see_wal_renames() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("live.db");
        let conn = opencode_db(&db);
        conn.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
        let mut roots = Roots::under(dir.path());
        roots.opencode_db = Some(db);
        let mut key = SessionKey {
            agent: CLIAgent::OpenCode,
            id: "ses_named".into(),
        };
        for n in 0..MAX_SESSIONS {
            conn.execute(
                "INSERT INTO session (id, title, time_updated) VALUES (?1, 'new', 9999)",
                [format!("new-{n}")],
            )
            .unwrap();
        }
        assert!(!read_opencode(&conn).iter().any(|s| s.id == key.id));
        assert_eq!(session_title(&roots, &key).as_deref(), Some("Fix login"));
        conn.execute(
            "UPDATE session SET title = 'Renamed live' WHERE id = ?1",
            [&key.id],
        )
        .unwrap();
        assert_eq!(session_title(&roots, &key).as_deref(), Some("Renamed live"));
        key.id = "ses_default".into();
        assert_eq!(
            session_title(&roots, &key).as_deref(),
            Some("add dark mode")
        );
        for id in ["ses_child", "ses_archived", "missing", "' OR 1=1 --"] {
            key.id = id.into();
            assert_eq!(session_title(&roots, &key), None);
        }
    }

    #[test]
    fn cursor_chats_are_placed_by_the_hash_of_a_known_directory() {
        let home = tempfile::tempdir().unwrap();
        let known = home.path().join("repo");
        let hash = cursor_dir_hash(&known);
        let chat = home
            .path()
            .join(".cursor/chats")
            .join(&hash)
            .join("agent-1");
        std::fs::create_dir_all(&chat).unwrap();
        std::fs::write(
            chat.join("meta.json"),
            json!({"schemaVersion": 1, "hasConversation": true, "title": "Cursor chat",
                "updatedAtMs": 7000})
            .to_string(),
        )
        .unwrap();
        let other = home.path().join(".cursor/chats/ffff/agent-2");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(
            other.join("meta.json"),
            json!({"title": "lost"}).to_string(),
        )
        .unwrap();

        let roots = Roots::under(home.path());
        assert!(scan(&roots, &[]).is_empty(), "nowhere to resume either");
        let found = scan(&roots, &[known.clone()]);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (
                found[0].id.as_str(),
                found[0].cwd.as_deref(),
                found[0].branch.as_deref()
            ),
            ("agent-1", Some(known.as_path()), None)
        );
        assert_eq!(found[0].updated, 7);
    }

    #[test]
    fn the_immutable_fallback_opens_a_path_with_uri_characters_in_it() {
        let dir = tempfile::tempdir().unwrap();
        // `?` is not allowed in a Windows file name.
        let odd = dir.path().join(if cfg!(windows) {
            "50% #1 x"
        } else {
            "50% #1 ?x"
        });
        std::fs::create_dir_all(&odd).unwrap();
        let db = odd.join("opencode.db");
        drop(opencode_db(&db));
        let flags =
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI;
        let conn = rusqlite::Connection::open_with_flags(immutable_uri(&db), flags).unwrap();
        assert_eq!(read_opencode(&conn).len(), 2);
    }

    #[test]
    fn a_codex_rollout_cut_inside_a_character_still_lists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        let meta = codex_meta(json!({"title": "named"}));
        // A second record long enough that the head cap lands one byte into
        // a two-byte character, with no prompt before it.
        let filler = CODEX_HEAD_BYTES as usize - meta.len() - 1;
        let long = format!("{}{}\n", "a".repeat(filler), "é".repeat(8));
        std::fs::write(&path, format!("{meta}{long}")).unwrap();
        let s = read_codex(&path, 0).expect("the metadata was read");
        assert_eq!((s.id.as_str(), s.title.as_str()), ("0199-abc", "named"));
    }

    #[test]
    fn a_cursor_chat_without_a_title_is_named_from_its_store() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("store.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        let value = hex::encode(json!({"agentId": "a", "name": "Stored name"}).to_string());
        conn.execute_batch(&format!(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
             INSERT INTO meta VALUES ('0', '{value}');"
        ))
        .unwrap();
        drop(conn);
        assert_eq!(cursor_store_name(&db).as_deref(), Some("Stored name"));
    }

    #[test]
    fn scan_finds_each_agents_sessions_where_it_keeps_them() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        let write = |rel: &str, text: String| {
            let path = h.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let claude_like = user("hello");
        write(".qoder/projects/-q/q1.jsonl", claude_like);
        write(".qoder-cn/projects/-q/q2.jsonl", user("hello cn"));
        write(
            ".qwen/projects/q/chats/w1.jsonl",
            line(json!({"type": "user", "message": {"parts": [{"text": "hi qwen"}]}})),
        );
        write(".qwen/projects/q/chats/archive/old.jsonl", String::new());
        write(
            ".gemini/tmp/proj/chats/session-2026-09-27T10-00-abcd1234.jsonl",
            lines(&[
                json!({"sessionId": "abcd1234-full"}),
                json!({"type": "user", "content": "hi gemini"}),
            ]),
        );
        write(".gemini/tmp/proj/.project_root", "/gem\n".into());
        write(
            ".pi/agent/sessions/--pi--/t_p1.jsonl",
            lines(&[
                json!({"type": "session", "id": "p1", "cwd": "/pi"}),
                json!({"type": "message", "message": {"role": "user", "content": "hi pi"}}),
            ]),
        );
        write(
            ".omp/agent/sessions/-o/t_o1/sub.jsonl",
            line(json!({"type": "session", "id": "sub"})),
        );
        write(
            ".kimi-code/sessions/wd_x_123/session_k/state.json",
            json!({"title": "hi kimi"}).to_string(),
        );
        write(
            ".copilot/session-state/cp/events.jsonl",
            line(json!({"type": "session.start", "data": {"sessionId": "cp"}})),
        );
        write(
            ".copilot/session-state/cp/workspace.yaml",
            "name: hi copilot\n".into(),
        );
        opencode_db(&{
            std::fs::create_dir_all(h.join(".local/share/opencode")).unwrap();
            h.join(".local/share/opencode/opencode.db")
        });
        write(
            ".factory/sessions/-d/d1.jsonl",
            line(json!({"type": "session_start", "id": "d1", "title": "hi droid"})),
        );

        let mut found: Vec<(CLIAgent, String, String)> = scan(&Roots::under(h), &[])
            .into_iter()
            .map(|s| (s.agent, s.id, s.title))
            .collect();
        found.sort_by(|a, b| a.1.cmp(&b.1));
        assert_eq!(
            found,
            vec![
                (CLIAgent::Gemini, "abcd1234-full".into(), "hi gemini".into()),
                (CLIAgent::Copilot, "cp".into(), "hi copilot".into()),
                (CLIAgent::Droid, "d1".into(), "hi droid".into()),
                (CLIAgent::Pi, "p1".into(), "hi pi".into()),
                (CLIAgent::QoderCLI, "q1".into(), "hello".into()),
                (CLIAgent::QoderCLICn, "q2".into(), "hello cn".into()),
                (
                    CLIAgent::OpenCode,
                    "ses_default".into(),
                    "add dark mode".into()
                ),
                (CLIAgent::OpenCode, "ses_named".into(), "Fix login".into()),
                (CLIAgent::Kimi, "session_k".into(), "hi kimi".into()),
                (CLIAgent::Qwen, "w1".into(), "hi qwen".into()),
            ]
        );
    }

    #[test]
    fn latest_reply_reads_claude_and_codex_ignoring_sidechains() {
        let claude_jsonl = [
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "older"}]}}),
            json!({"type": "assistant", "isSidechain": true, "message": {"content": [{"type": "text", "text": "sidechain"}]}}),
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "final summary"}]}}),
        ]
        .into_iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        assert_eq!(
            claude_latest_reply(&claude_jsonl).as_deref(),
            Some("final summary")
        );

        let codex_jsonl = [
            json!({"type": "event_msg", "payload": {"type": "agent_message", "message": "first"}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "latest codex"}]}}),
        ]
        .into_iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        assert_eq!(
            codex_latest_reply(&codex_jsonl).as_deref(),
            Some("latest codex")
        );
    }

    #[test]
    fn extract_session_context_handles_recent_and_full_scopes_for_claude_and_codex() {
        let dir = tempfile::tempdir().unwrap();
        let h = dir.path();

        let claude_path = h.join(".claude/projects/p1/c1.jsonl");
        std::fs::create_dir_all(claude_path.parent().unwrap()).unwrap();
        let mut claude_records = vec![
            json!({"type": "user", "isMeta": true, "message": {"content": "meta noise"}}),
            json!({"type": "user", "isSidechain": true, "message": {"content": "sidechain noise"}}),
        ];
        for i in 1..=7 {
            claude_records.push(json!({
                "type": "user",
                "message": {"content": format!("<system-reminder>x</system-reminder>prompt {i}")}
            }));
            claude_records.push(json!({
                "type": "assistant",
                "message": {"content": [{"type": "text", "text": format!("reply {i}")}]}
            }));
        }
        std::fs::write(
            &claude_path,
            claude_records
                .into_iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();

        let codex_path = h.join(".codex/sessions/2026/12/02/rollout-x-codex1.jsonl");
        std::fs::create_dir_all(codex_path.parent().unwrap()).unwrap();
        let codex_jsonl = [
            json!({"type": "session_meta", "payload": {"id": "codex1", "cwd": "/work"}}),
            json!({"type": "event_msg", "payload": {"type": "user_message", "message": "codex task 1"}}),
            json!({"type": "event_msg", "payload": {"type": "agent_message", "message": "codex answer 1"}}),
        ]
        .into_iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        std::fs::write(&codex_path, codex_jsonl).unwrap();

        let roots = Roots::under(h);
        let recent = extract_session_context(
            &roots,
            &SessionKey {
                agent: CLIAgent::Claude,
                id: "c1".into(),
            },
            false,
        )
        .unwrap();
        assert_eq!(recent.user_prompts.len(), 5);
        assert_eq!(recent.user_prompts[0], "prompt 3");
        assert_eq!(recent.assistant_replies, vec!["reply 6", "reply 7"]);

        let full = extract_session_context(
            &roots,
            &SessionKey {
                agent: CLIAgent::Claude,
                id: "c1".into(),
            },
            true,
        )
        .unwrap();
        assert_eq!(full.user_prompts.len(), 7);
        assert_eq!(full.user_prompts[0], "prompt 1");
        assert_eq!(full.assistant_replies.len(), 3);
        let md = full.to_markdown();
        assert!(md.contains("用户指令脉络"));
        assert!(md.contains("近期助手结论"));

        let codex_ctx = extract_session_context(
            &roots,
            &SessionKey {
                agent: CLIAgent::Codex,
                id: "codex1".into(),
            },
            false,
        )
        .unwrap();
        assert_eq!(codex_ctx.user_prompts, vec!["codex task 1"]);
        assert_eq!(codex_ctx.assistant_replies, vec!["codex answer 1"]);
    }

    #[test]
    fn scan_includes_antigravity_cli_sessions_and_isolates_ide_db() {
        let home = tempfile::tempdir().unwrap();
        let roots = Roots::under(home.path());
        let cli = home.path().join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&cli).unwrap();
        let conn = rusqlite::Connection::open(cli.join("conversation_summaries.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                preview TEXT NOT NULL DEFAULT '',
                last_modified_time DATETIME NOT NULL,
                workspace_uris TEXT NOT NULL DEFAULT '[]',
                parent_conversation_id TEXT NOT NULL DEFAULT '',
                nesting_depth INTEGER NOT NULL DEFAULT 0
             );
             INSERT INTO conversation_summaries VALUES
                ('agy-1', 'Recent sidebar task', 'fallback preview', '2026-12-02 10:11:01.647235+00:00', '[\"file:///Users/me/my%20repo/%E4%B8%AD%E6%96%87\"]', '', 0),
                ('agy-2', '  ', 'Use preview when title is blank', '2026-12-02 09:00:00+00:00', '[\"file://localhost/Users/me/tty7\"]', '', 0),
                ('agy-sub', 'Child subagent', 'ignore', '2026-12-02 11:00:00+00:00', '[\"file:///Users/me/tty7\"]', 'agy-1', 1);",
        )
        .unwrap();

        let ide = home.path().join(".gemini/antigravity");
        std::fs::create_dir_all(&ide).unwrap();
        rusqlite::Connection::open(ide.join("conversation_summaries.db"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE conversation_summaries (
                    conversation_id TEXT PRIMARY KEY,
                    title TEXT NOT NULL DEFAULT '',
                    preview TEXT NOT NULL DEFAULT '',
                    last_modified_time DATETIME NOT NULL,
                    workspace_uris TEXT NOT NULL DEFAULT '[]',
                    parent_conversation_id TEXT NOT NULL DEFAULT '',
                    nesting_depth INTEGER NOT NULL DEFAULT 0
                 );
                 INSERT INTO conversation_summaries VALUES
                    ('ide-only', 'IDE session', '', '2026-12-02 12:00:00+00:00', '[\"file:///Users/me/ide\"]', '', 0);",
            )
            .unwrap();

        let found = scan(&roots, &[]);
        assert_eq!(found.len(), 2, "only top-level CLI sessions should appear");
        assert_eq!(found[0].agent, CLIAgent::Antigravity);
        assert_eq!(found[0].id, "agy-1");
        assert_eq!(found[0].title, "Recent sidebar task");
        assert_eq!(
            found[0].cwd.as_deref(),
            Some(Path::new("/Users/me/my repo/中文"))
        );
        assert_eq!(found[0].updated, 1796206261);
        assert_eq!(found[1].id, "agy-2");
        assert_eq!(found[1].title, "Use preview when title is blank");
        assert_eq!(found[1].cwd.as_deref(), Some(Path::new("/Users/me/tty7")));
        assert!(
            !found
                .iter()
                .any(|s| s.id == "agy-sub" || s.id == "ide-only")
        );
    }

    #[test]
    fn claude_latest_reply_skips_synthetic_and_joins_streaming_message_chunks() {
        let jsonl = lines(&[
            json!({
                "type": "user",
                "message": {"content": "first question"}
            }),
            json!({
                "type": "assistant",
                "message": {"id": "msg_old", "model": "claude-opus-4-6", "content": [{"type": "text", "text": "old turn reply"}]}
            }),
            json!({
                "type": "user",
                "message": {"content": "review this change"}
            }),
            json!({
                "type": "assistant",
                "message": {"id": "msg_prev", "model": "claude-opus-4-6", "content": [{"type": "text", "text": "Let me inspect files first."}]}
            }),
            json!({
                "type": "assistant",
                "message": {"id": "msg_final", "model": "claude-opus-4-6", "content": [{"type": "text", "text": "### 总体裁决：需修复"}]}
            }),
            json!({
                "type": "assistant",
                "message": {"id": "msg_final", "model": "claude-opus-4-6", "content": [{"type": "thinking", "thinking": "hidden"}]}
            }),
            json!({
                "type": "assistant",
                "message": {"id": "msg_final", "model": "claude-opus-4-6", "content": [{"type": "text", "text": "- P0: 修复竞态"}, {"type": "text", "text": "- P1: 补充测试"}]}
            }),
            json!({
                "type": "assistant",
                "message": {"id": "msg_syn", "model": "<synthetic>", "content": [{"type": "text", "text": "No response requested."}]}
            }),
        ]);
        assert_eq!(
            claude_latest_reply(&jsonl).as_deref(),
            Some("### 总体裁决：需修复\n\n- P0: 修复竞态\n\n- P1: 补充测试")
        );
    }

    #[test]
    fn codex_latest_reply_prefers_final_answer_and_task_complete_after_latest_user_turn() {
        let with_task_complete = lines(&[
            json!({"type": "event_msg", "payload": {"type": "user_message", "message": "old prompt"}}),
            json!({"type": "event_msg", "payload": {"type": "task_complete", "last_agent_message": "old result"}}),
            json!({"type": "event_msg", "payload": {"type": "user_message", "message": "review now"}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "phase": "commentary", "content": [{"type": "output_text", "text": "Checking diff..."}]}}),
            json!({"type": "event_msg", "payload": {"type": "task_complete", "last_agent_message": "### 总体裁决：通过\n无 P0/P1 问题"}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "phase": "commentary", "content": [{"type": "output_text", "text": "trailing note"}]}}),
        ]);
        assert_eq!(
            codex_latest_reply(&with_task_complete).as_deref(),
            Some("### 总体裁决：通过\n无 P0/P1 问题")
        );

        let with_final_phase = lines(&[
            json!({"type": "event_msg", "payload": {"type": "user_message", "message": "review now"}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "phase": "final_answer", "content": [{"type": "output_text", "text": "### 总体裁决：有条件通过"}, {"type": "output_text", "text": "- P1: 增加空值检查"}]}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "phase": "commentary", "content": [{"type": "output_text", "text": "done"}]}}),
        ]);
        assert_eq!(
            codex_latest_reply(&with_final_phase).as_deref(),
            Some("### 总体裁决：有条件通过\n\n- P1: 增加空值检查")
        );
    }

    #[test]
    fn latest_assistant_reply_reads_opencode_and_pi_sessions() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        let roots = Roots::under(h);

        let oc_dir = h.join(".local/share/opencode");
        std::fs::create_dir_all(&oc_dir).unwrap();
        let conn = opencode_db(&oc_dir.join("opencode.db"));
        conn.execute_batch(
            "INSERT INTO message VALUES
                ('m_user', 'ses_named', 10, '{\"role\":\"user\"}'),
                ('m_asst_1', 'ses_named', 20, '{\"role\":\"assistant\"}'),
                ('m_asst_2', 'ses_named', 30, '{\"role\":\"assistant\"}');
             INSERT INTO part VALUES
                ('p1', 'm_asst_1', 'ses_named', '{\"type\":\"text\",\"text\":\"earlier\"}'),
                ('p2', 'm_asst_2', 'ses_named', '{\"type\":\"text\",\"text\":\"sys\",\"synthetic\":true}'),
                ('p3', 'm_asst_2', 'ses_named', '{\"type\":\"text\",\"text\":\"### 总体裁决：需修改\"}'),
                ('p4', 'm_asst_2', 'ses_named', '{\"type\":\"text\",\"text\":\"- P0: 修复溢出\"}');",
        )
        .unwrap();
        drop(conn);

        let oc_reply = latest_assistant_reply(
            &roots,
            &SessionKey {
                agent: CLIAgent::OpenCode,
                id: "ses_named".into(),
            },
        );
        assert_eq!(
            oc_reply.as_deref(),
            Some("### 总体裁决：需修改\n\n- P0: 修复溢出")
        );

        let pi_path = h.join(".pi/agent/sessions/--proj--/2026-12-03_pi-rev-1.jsonl");
        std::fs::create_dir_all(pi_path.parent().unwrap()).unwrap();
        std::fs::write(
            &pi_path,
            lines(&[
                json!({"type": "session", "id": "pi-rev-1", "cwd": "/proj"}),
                json!({"type": "message", "message": {"role": "user", "content": "review"}}),
                json!({"type": "message", "message": {"role": "assistant", "content": [{"type": "thinking", "thinking": "..."}, {"type": "text", "text": "### 总体裁决：通过"}, {"type": "text", "text": "建议补充单测"}]}}),
            ]),
        )
        .unwrap();

        let pi_reply = latest_assistant_reply(
            &roots,
            &SessionKey {
                agent: CLIAgent::Pi,
                id: "pi-rev-1".into(),
            },
        );
        assert_eq!(
            pi_reply.as_deref(),
            Some("### 总体裁决：通过\n\n建议补充单测")
        );
    }
}
