//! Carry only approved task sections across related sessions.
use super::review::{IssueStatus, ReviewLink};
use crate::host::Host;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskReceipt {
    pub host: u64,
    pub pane: Option<u64>,
    pub session: Option<String>,
    pub digest: [u8; 32],
}

impl TaskReceipt {
    pub fn new(host: u64, pane: Option<u64>, document: &str) -> Self {
        Self {
            host,
            pane,
            session: None,
            digest: Sha256::digest(document.as_bytes()).into(),
        }
    }

    pub fn matches(&self, host: u64, pane: u64, session: Option<&str>) -> bool {
        self.host == host
            && self.pane == Some(pane)
            && self.session.as_deref().is_none_or(|s| Some(s) == session)
    }
}

#[derive(Default)]
pub struct TaskSource {
    pub previous: Option<(PathBuf, TaskReceipt)>,
    pub unavailable: bool,
    issues: Vec<TaskIssue>,
}

struct TaskIssue {
    key: String,
    status: Option<&'static str>,
    // Only the current session may introduce a new issue. Ancestors can refresh status.
    detail: Option<String>,
}

const ISSUE_LABELS: [(IssueStatus, &str); 5] = [
    (IssueStatus::Open, "待处理"),
    (IssueStatus::Sent, "已发回，待复审"),
    (IssueStatus::Reopened, "复审未通过"),
    (IssueStatus::Unverified, "未能验证"),
    (IssueStatus::Deferred, "暂缓，未经确认不要执行"),
];

const HEADINGS: [&str; 5] = [
    "原始需求与约束",
    "关键决策与排除方案",
    "验证记录",
    "当前进度与下一步",
    "未关闭的审查问题",
];

fn sections(text: &str) -> [String; 5] {
    let mut parts: [String; 5] = Default::default();
    let mut current: Option<usize> = None;
    for line in text.lines() {
        let line = line.trim();
        if line == "## 客观 Git 变更" {
            break;
        }
        if line.starts_with("## ") {
            current = None;
            continue;
        }
        if let Some(name) = line.strip_prefix("### ") {
            current = HEADINGS.iter().position(|h| *h == name.trim());
        } else if let Some(index) = current
            && !line.is_empty()
        {
            if !parts[index].is_empty() {
                parts[index].push('\n');
            }
            parts[index].push_str(line);
        }
    }
    parts
}

impl TaskSource {
    pub fn include_review(&mut self, link: &ReviewLink, current: bool) {
        for i in &link.progress.items {
            let key = format!("[{}/R{}]", link.id, i.number);
            let status = ISSUE_LABELS
                .iter()
                .find_map(|&(state, label)| (state == i.status).then_some(label));
            let detail = (current && status.is_some()).then(|| {
                let mut detail = format!("{} · {}", i.priority, i.title);
                if !i.evidence.is_empty() {
                    detail.push_str(&format!(" · 上次复审：{}", i.evidence));
                }
                if let Some(path) = &link.plan_path {
                    detail.push_str(&format!(" · 方案：{}", path.display()));
                }
                detail
            });
            self.issues.push(TaskIssue {
                key,
                status,
                detail,
            });
        }
    }

    /// Reuse the last approved file only. Never recursively copy Git snapshots or follow links.
    pub fn render(mut self, host: &dyn Host, summary: Option<&str>) -> (String, bool) {
        let mut parts: [String; 5] = Default::default();
        if let Some((path, receipt)) = self.previous {
            let saved = host
                .read_file(&path, 2 * 1024 * 1024)
                .ok()
                .filter(|bytes| <[u8; 32]>::from(Sha256::digest(bytes)) == receipt.digest)
                .and_then(|v| String::from_utf8(v).ok());
            if let Some(text) = saved {
                parts = sections(&text);
                if summary.is_none()
                    && let Some(goal) = text
                        .lines()
                        .take_while(|l| !l.starts_with("## "))
                        .find_map(|l| l.strip_prefix("- 下一阶段目标："))
                {
                    parts[3].push_str(&format!("\n本阶段目标：{goal}"));
                }
                self.unavailable |= parts.iter().all(String::is_empty);
            } else {
                self.unavailable = true;
            }
        }
        if let Some(summary) = summary {
            let fresh = sections(summary);
            if fresh[..4].iter().all(String::is_empty) {
                parts[3] = summary.trim().to_owned();
            } else {
                for idx in 0..4 {
                    if idx == 3 && !fresh[idx].is_empty() {
                        parts[idx].clear();
                    }
                    for line in fresh[idx].lines() {
                        if !parts[idx].lines().any(|old| old == line) {
                            if !parts[idx].is_empty() {
                                parts[idx].push('\n');
                            }
                            parts[idx].push_str(line);
                        }
                    }
                }
            }
        }
        let mut issues: Vec<String> = parts[4].lines().map(str::to_owned).collect();
        for TaskIssue {
            key,
            status,
            detail,
        } in self.issues
        {
            if let Some(index) = issues.iter().position(|line| line.starts_with(&key)) {
                if let Some(status) = status {
                    let approved = issues[index][key.len()..].trim_start();
                    let first = approved.split_whitespace().next().unwrap_or_default();
                    issues[index] = if ISSUE_LABELS.iter().any(|&(_, label)| label == first) {
                        format!("{key} {status}{}", &approved[first.len()..])
                    } else if approved.is_empty() {
                        format!("{key} {status}")
                    } else {
                        format!("{key} {status} · {approved}")
                    };
                } else {
                    issues.remove(index);
                }
            } else if let (Some(status), Some(detail)) = (status, detail) {
                issues.push(format!("{key} {status} · {detail}"));
            }
        }
        parts[4] = issues.join("\n");
        let mut out = String::new();
        for (heading, body) in HEADINGS.into_iter().zip(parts) {
            if !body.is_empty() {
                out.push_str(&format!("### {heading}\n\n{body}\n\n"));
            }
        }
        (out, self.unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_refresh_preserves_notes_before_the_first_separator() {
        let host = crate::host::local::LocalHost::new();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("approved.md");
        let doc = "### 未关闭的审查问题\n[a/R1] 待处理 先核对日志 · 修订标题\n[a/R2] 只读核查";
        std::fs::write(&path, doc).unwrap();
        let source = TaskSource {
            previous: Some((path, TaskReceipt::new(1, Some(2), doc))),
            issues: ["[a/R1]", "[a/R2]"]
                .into_iter()
                .map(|key| TaskIssue {
                    key: key.into(),
                    status: Some("复审未通过"),
                    detail: None,
                })
                .collect(),
            ..Default::default()
        };
        let (next, missing) = source.render(&*host, None);
        assert!(!missing);
        assert!(next.contains("[a/R1] 复审未通过 先核对日志 · 修订标题"));
        assert!(next.contains("[a/R2] 复审未通过 · 只读核查"));
    }

    #[test]
    fn handoff_carries_approved_sections_once_and_rejects_modified_documents() {
        let host = crate::host::local::LocalHost::new();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("handoff.md");
        let doc = "- 下一阶段目标：执行回归\n### 原始需求与约束\n用户修订\n### 关键决策与排除方案\n保留旧接口\n### 验证记录\n验证一\n### 当前进度与下一步\n旧进度\n### 未关闭的审查问题\n[a/R1] closed\n[b/R1] 待处理 · retained\n## 客观 Git 变更\nold diff";
        std::fs::write(&path, doc).unwrap();
        let mut receipt = TaskReceipt::new(1, Some(2), doc);
        receipt.session = Some("s".into());
        assert!(receipt.matches(1, 2, Some("s")));
        assert!(!receipt.matches(1, 3, Some("s")));
        assert!(!receipt.matches(1, 2, None));
        let source = || TaskSource {
            previous: Some((path.clone(), receipt.clone())),
            issues: vec![
                TaskIssue {
                    key: "[a/R1]".into(),
                    status: None,
                    detail: None,
                },
                TaskIssue {
                    key: "[a/R2]".into(),
                    status: Some("待处理"),
                    detail: None,
                },
                TaskIssue {
                    key: "[b/R1]".into(),
                    status: Some("复审未通过"),
                    detail: None,
                },
                TaskIssue {
                    key: "[c/R1]".into(),
                    status: Some("待处理"),
                    detail: Some("new".into()),
                },
            ],
            ..Default::default()
        };
        let (review, missing) = source().render(&*host, None);
        assert!(!missing && review.contains("本阶段目标：执行回归"));
        let update = "### 关键决策与排除方案\n保留旧接口\n### 验证记录\n验证二\n### 当前进度与下一步\n新进度";
        let (next, missing) = source().render(&*host, Some(update));
        assert!(!missing);
        for expected in [
            "用户修订",
            "保留旧接口",
            "验证一",
            "验证二",
            "新进度",
            "[b/R1] 复审未通过 · retained",
            "[c/R1]",
        ] {
            assert_eq!(next.matches(expected).count(), 1);
        }
        for excluded in ["旧进度", "old diff", "[a/R1]", "[a/R2]"] {
            assert!(!next.contains(excluded));
        }
        std::fs::write(&path, &next).unwrap();
        let third = TaskSource {
            previous: Some((path.clone(), TaskReceipt::new(1, Some(3), &next))),
            ..Default::default()
        };
        assert_eq!(third.render(&*host, Some(update)), (next, false));
        std::fs::write(&path, "### 原始需求与约束\nchanged").unwrap();
        let (text, missing) = source().render(&*host, None);
        assert!(missing && !text.contains("changed"));
    }
}
