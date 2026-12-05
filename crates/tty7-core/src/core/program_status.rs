//! Program Status Protocol, revision 0.4 (OSC 7501).
//! <https://www.superlogical.com/rex/docs/build/program-status>

use base64::Engine as _;
use serde::{Deserialize, Serialize};

use super::cli_agent::CLIAgent;

pub const FEATURE_REPLY: &[u8] =
    b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
    Clear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Permission,
    Question,
    Auth,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub state: State,
    pub id: String,
    pub app: Option<String>,
    pub kind: Option<Kind>,
    pub progress: Option<u8>,
    pub title: Option<String>,
    pub msg: Option<String>,
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(&b))
}

fn record_id(value: &str) -> bool {
    value.len() <= 128 && value.split('/').count() <= 8 && value.split('/').all(identifier)
}

fn text(value: &str, encoded_limit: usize, decoded_limit: usize) -> Option<String> {
    if value.len() > encoded_limit {
        return None;
    }
    let engine = base64::engine::general_purpose::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        base64::engine::general_purpose::GeneralPurposeConfig::new()
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
    );
    let bytes = engine.decode(value).ok()?;
    if bytes.len() > decoded_limit {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    (!text.chars().any(char::is_control)).then_some(text)
}

/// The payload includes `7501;`, but excludes ESC ] and its terminator.
/// Reserve four framing bytes (ST); BEL reports use the same bounded limit.
pub fn parse(payload: &[u8]) -> Option<Report> {
    if payload.len() > 4092 {
        return None;
    }
    let body = payload.strip_prefix(b"7501;")?;
    let mut report = Report {
        state: State::Idle,
        id: String::new(),
        app: None,
        kind: None,
        progress: None,
        title: None,
        msg: None,
    };
    let mut state = None;
    for pair in body.split(|b| *b == b':') {
        let Ok(pair) = std::str::from_utf8(pair) else {
            continue;
        };
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if key.len() > 16 {
            return None;
        }
        // Never let a malformed child address fall back to the root record,
        // even if its value would otherwise be skipped as a malformed pair.
        if key == "id" && !record_id(value) {
            return None;
        }
        if key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_lowercase())
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.,+/=-".contains(&b))
        {
            continue;
        }
        match key {
            "state" => state = Some(value),
            "id" => {
                report.id = value.into();
            }
            "app" => {
                if value.len() > 32 {
                    return None;
                }
                report.app = identifier(value).then(|| value.into());
            }
            "kind" => {
                report.kind = match value {
                    "permission" => Some(Kind::Permission),
                    "question" => Some(Kind::Question),
                    "auth" => Some(Kind::Auth),
                    _ => None,
                }
            }
            "progress" => {
                report.progress = if value.bytes().all(|b| b.is_ascii_digit()) {
                    value.parse::<u8>().ok().filter(|n| *n <= 100)
                } else {
                    None
                };
            }
            "title" => report.title = Some(text(value, 256, 192)?),
            "msg" => report.msg = Some(text(value, 2732, 2048)?),
            _ => {}
        }
    }
    report.state = match state? {
        "idle" => State::Idle,
        "working" => State::Working,
        "done" => State::Done,
        "blocked" => State::Blocked,
        "error" => State::Error,
        "clear" => State::Clear,
        _ => return None,
    };
    if report.state != State::Blocked {
        report.kind = None;
    }
    if !matches!(report.state, State::Blocked | State::Working) {
        report.progress = None;
    }
    Some(report)
}

pub fn agent(app: &str) -> Option<CLIAgent> {
    CLIAgent::from_slug(app).or_else(|| CLIAgent::detect_from_argv(&[app.to_owned()]))
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Records {
    // Oldest first; replacing a record also updates its eviction order.
    records: Vec<Report>,
    /// Sticky until the running instance ends, including across `clear`.
    pub authoritative: bool,
    /// A shell prompt/process exit ended the instance, even when it left
    /// no terminal result behind. Needed where no foreground PID is known.
    #[serde(default)]
    pub finished: bool,
}

impl Records {
    pub fn apply(&mut self, report: Report) {
        if report.state == State::Clear {
            self.records.retain(|r| !descendant(&r.id, &report.id));
            return;
        }
        self.finished = false;
        self.records.retain(|r| r.id != report.id);
        if self.records.len() == 256 {
            self.records.remove(0);
        }
        self.records.push(report);
    }

    /// Active records expire at a shell prompt/process exit. Finished ones
    /// remain available until replaced, cleared, or a new instance starts.
    pub fn finish(&mut self) {
        self.records
            .retain(|r| matches!(r.state, State::Done | State::Error));
        self.authoritative = false;
        self.finished = true;
    }

    pub fn selected(&self, current: CLIAgent) -> Option<Report> {
        let selected = self
            .records
            .iter()
            .filter(|r| {
                self.app_for(&r.id)
                    .is_none_or(|app| agent(app) == Some(current))
            })
            .max_by_key(|r| match r.state {
                State::Blocked => 5,
                State::Working => 4,
                State::Error => 3,
                State::Done => 2,
                State::Idle => 1,
                State::Clear => 0,
            })?;
        let mut report = selected.clone();
        report.app = self.app_for(&selected.id).map(String::from);
        Some(report)
    }

    fn app_for(&self, id: &str) -> Option<&str> {
        self.records
            .iter()
            .filter(|r| descendant(id, &r.id) && r.app.is_some())
            .max_by_key(|r| r.id.len())
            .and_then(|r| r.app.as_deref())
    }
}

fn descendant(id: &str, parent: &str) -> bool {
    parent.is_empty() || id == parent || id.strip_prefix(parent).is_some_and(|s| s.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(body: &str) -> Report {
        parse(format!("7501;{body}").as_bytes()).unwrap()
    }

    #[test]
    fn parses_states_and_optional_fields() {
        let r = report("state=blocked:kind=question:app=claude-code:progress=40:msg=5L2g5aW9");
        assert_eq!(r.state, State::Blocked);
        assert_eq!(r.kind, Some(Kind::Question));
        assert_eq!(r.msg.as_deref(), Some("你好"));
        assert_eq!(r.progress, Some(40));
        let r = report("state=working:state=done:kind=auth:progress=40:future=x");
        assert_eq!(r.state, State::Done);
        assert_eq!(r.kind, None);
        assert_eq!(r.progress, None);
        assert_eq!(report("state=idle:msg=YQ").msg.as_deref(), Some("a"));
    }

    #[test]
    fn rejects_invalid_reports_without_applying_partial_values() {
        for body in [
            "?",
            "app=codex",
            "state=future",
            "state=working:id=a//b",
            "state=working:id=bad?",
            "state=working:id=.. /bad",
            "state=working:id=a/b/c/d/e/f/g/h/i",
            "state=working:msg=AA==",
            "state=working:title=/w==",
            "state=working:msg=bad",
            "state=working:abcdefghijklmnopq=x",
        ] {
            assert!(parse(format!("7501;{body}").as_bytes()).is_none(), "{body}");
        }
        assert!(
            parse(format!("7501;state=working:msg={}", "YQ==".repeat(700)).as_bytes()).is_none()
        );
        assert_eq!(
            report("garbage:state=working:bad key=x:progress=101").progress,
            None
        );
    }

    #[test]
    fn enforces_wire_and_text_limits_at_the_boundary() {
        use base64::engine::general_purpose::STANDARD;
        for (key, limit) in [("title", 192), ("msg", 2048)] {
            let at_limit = STANDARD.encode("a".repeat(limit));
            assert!(parse(format!("7501;state=working:{key}={at_limit}").as_bytes()).is_some());
            let too_long = STANDARD.encode("a".repeat(limit + 1));
            assert!(parse(format!("7501;state=working:{key}={too_long}").as_bytes()).is_none());
        }
        let header = "7501;state=working:future=";
        let payload = format!("{header}{}", "a".repeat(4092 - header.len()));
        assert!(parse(payload.as_bytes()).is_some());
        assert!(parse(format!("{payload}a").as_bytes()).is_none());
        assert!(parse(b"7501;state=working:future=\xff").is_some());
        assert_eq!(report("state=working:progress=+1").progress, None);
        assert_eq!(agent("claude-code"), Some(CLIAgent::Claude));
        assert_eq!(agent("codex-cli"), Some(CLIAgent::Codex));
    }

    #[test]
    fn replaces_inherits_and_clears_only_addressed_subtrees() {
        let mut records = Records::default();
        records.apply(report("state=done:app=claude-code:msg=YQ=="));
        records.apply(report("state=working:id=worker"));
        records.apply(report("state=blocked:id=worker/question:kind=question"));
        records.apply(report("state=done:id=worker2"));
        let selected = records.selected(CLIAgent::Claude).unwrap();
        assert_eq!(selected.state, State::Blocked);
        assert_eq!(selected.app.as_deref(), Some("claude-code"));
        records.apply(report("state=clear:id=worker"));
        assert_eq!(records.records.len(), 2);
        records.apply(report("state=idle:app=claude-code"));
        assert!(
            records
                .records
                .iter()
                .find(|r| r.id.is_empty())
                .unwrap()
                .msg
                .is_none()
        );
        records.apply(report("state=clear"));
        assert!(records.records.is_empty());
    }

    #[test]
    fn bounds_records_and_preserves_terminal_results_at_exit() {
        let mut records = Records::default();
        for n in 0..260 {
            records.apply(report(&format!("state=working:id=job{n}")));
        }
        assert_eq!(records.records.len(), 256);
        assert_eq!(records.records[0].id, "job4");
        records.apply(report("state=error:id=failed"));
        records.authoritative = true;
        records.finish();
        assert!(!records.authoritative);
        assert_eq!(records.records.len(), 1);
        assert_eq!(records.records[0].state, State::Error);
    }
}
