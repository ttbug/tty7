//! Session handoff data model, Markdown document builder, and reply extraction.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::cli_agent::CLIAgent;
use crate::core::machine::TabId;

/// Exact prompt sent to the source agent to distill a concise 3-part handoff.
pub const HANDOFF_SUMMARY_PROMPT: &str = "\
请先不要修改任何代码或执行命令，直接用极简 Markdown 输出 3 段阶段交接摘要（供下一新会话直接承接，总计控制在 400 字内）：\n\
1. 当前目标与未完成项\n\
2. 已验证决策与已排除方案（说明为何不走旧路）\n\
3. 关键文件路径、符号名与下一步具体动作";

/// One session node inside a relay handoff chain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffNode {
    pub tab_id: TabId,
    pub baton_index: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<CLIAgent>,
    #[serde(default)]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub handed_off: bool,
}

/// Ordered sequence of sessions passing a task baton forward.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffChain {
    pub id: String,
    pub nodes: Vec<HandoffNode>,
}

impl HandoffChain {
    pub fn node(&self, tab_id: TabId) -> Option<&HandoffNode> {
        self.nodes.iter().find(|n| n.tab_id == tab_id)
    }

    pub fn node_mut(&mut self, tab_id: TabId) -> Option<&mut HandoffNode> {
        self.nodes.iter_mut().find(|n| n.tab_id == tab_id)
    }

    pub fn previous_of(&self, tab_id: TabId) -> Option<&HandoffNode> {
        let pos = self.nodes.iter().position(|n| n.tab_id == tab_id)?;
        pos.checked_sub(1).and_then(|prev| self.nodes.get(prev))
    }

    pub fn next_of(&self, tab_id: TabId) -> Option<&HandoffNode> {
        let pos = self.nodes.iter().position(|n| n.tab_id == tab_id)?;
        self.nodes.get(pos + 1)
    }

    pub fn doc_for(&self, tab_id: TabId) -> Option<&Path> {
        self.node(tab_id)
            .and_then(|n| n.doc_path.as_deref())
            .or_else(|| self.nodes.iter().rev().find_map(|n| n.doc_path.as_deref()))
    }
}

pub struct HandoffDocInput<'a> {
    pub from_baton: u32,
    pub to_baton: u32,
    pub from_agent: Option<CLIAgent>,
    pub to_agent: CLIAgent,
    pub origin_label: &'a str,
    pub cwd: Option<&'a Path>,
    pub goal: Option<&'a str>,
    pub summary_markdown: &'a str,
    pub git_status: Option<&'a str>,
    pub git_diff_stat: Option<&'a str>,
    pub unix_secs: u64,
}

/// Relative `.tmp/handoffs/...` path inside the project workspace.
pub fn handoff_doc_relative_path(
    from_agent: Option<CLIAgent>,
    to_agent: CLIAgent,
    unix_secs: u64,
    to_baton: u32,
) -> PathBuf {
    let stamp = format_utc_stamp(unix_secs);
    let from_slug = from_agent.map_or("agent", |a| a.slug());
    let to_slug = to_agent.slug();
    PathBuf::from(".tmp")
        .join("handoffs")
        .join(format!("{stamp}-b{to_baton}-{from_slug}-to-{to_slug}.md"))
}

/// Build the Markdown document saved under `.tmp/handoffs/`.
pub fn build_handoff_markdown(input: &HandoffDocInput<'_>) -> String {
    let from_name = input.from_agent.map_or("Agent", |a| a.display_name());
    let to_name = input.to_agent.display_name();
    let stamp = format_utc_human(input.unix_secs);
    let mut out = String::new();
    out.push_str(&format!(
        "# 阶段交接摘要（第 {} 棒 -> 第 {} 棒）\n\n",
        input.from_baton, input.to_baton
    ));
    out.push_str(&format!("- 交接链路：{from_name} -> {to_name}\n"));
    out.push_str(&format!("- 生成时间：{stamp} UTC\n"));
    if !input.origin_label.trim().is_empty() {
        out.push_str(&format!("- 来源会话：{}\n", input.origin_label.trim()));
    }
    if let Some(cwd) = input.cwd {
        out.push_str(&format!("- 工作目录：`{}`\n", cwd.display()));
    }
    if let Some(goal) = input.goal.map(str::trim).filter(|g| !g.is_empty()) {
        out.push_str(&format!("- 下一阶段目标：{goal}\n"));
    }

    out.push_str("\n## 阶段交接摘要\n\n");
    let summary = input.summary_markdown.trim();
    if summary.is_empty() {
        out.push_str("（未能自动提取原会话回复正文，请结合下方 Git 变更与原会话上下文继续。）\n");
    } else {
        out.push_str(summary);
        out.push('\n');
    }

    let status = input.git_status.map(str::trim).filter(|s| !s.is_empty());
    let diff_stat = input.git_diff_stat.map(str::trim).filter(|s| !s.is_empty());
    if status.is_some() || diff_stat.is_some() {
        out.push_str("\n## 客观 Git 变更\n");
        if let Some(status) = status {
            out.push_str("\n### 工作区状态 (`git status --short`)\n\n```text\n");
            out.push_str(status);
            out.push_str("\n```\n");
        }
        if let Some(diff_stat) = diff_stat {
            out.push_str("\n### 变更统计 (`git diff --stat`)\n\n```text\n");
            out.push_str(diff_stat);
            out.push_str("\n```\n");
        }
    }
    out
}

/// Build the single-line read guide delivered to the receiving agent.
pub fn build_handoff_guide_prompt(doc_path_display: &str, goal: Option<&str>) -> String {
    let doc = doc_path_display.trim();
    let goal = goal.map(str::trim).filter(|g| !g.is_empty());
    match goal {
        Some(goal) => format!(
            "请先读取交接文档 `{doc}` 中的阶段交接摘要与客观 Git 变更，承接上下文后推进下一阶段目标：{goal}"
        ),
        None => format!(
            "请先读取交接文档 `{doc}` 中的阶段交接摘要与客观 Git 变更，承接上下文后继续当前任务。"
        ),
    }
}

/// Short single-line label used for titles and relay timeline pills.
pub fn compact_label(text: &str, max_chars: usize) -> String {
    let single_line: String = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut out = String::new();
    let mut count = 0;
    for ch in single_line.chars() {
        if count >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
        count += 1;
    }
    out
}

/// Extract the assistant's reply after sending [`HANDOFF_SUMMARY_PROMPT`] by
/// comparing terminal lines captured before and after the turn.
pub fn extract_reply_from_terminal_diff(before: &[String], after: &[String]) -> Option<String> {
    if after.is_empty() {
        return None;
    }

    // Prefer locating the tail of the echoed handoff prompt so we never include
    // the prompt itself or earlier conversation lines.
    let prompt_anchors = [
        "3. 关键文件路径、符号名与下一步具体动作",
        "关键文件路径、符号名与下一步具体动作",
        "直接用极简 Markdown 输出 3 段阶段交接摘要",
    ];
    let start = prompt_anchors
        .iter()
        .filter_map(|anchor| {
            after
                .iter()
                .rposition(|line| line.contains(anchor))
                .map(|i| i + 1)
        })
        .max()
        .unwrap_or_else(|| common_prefix_len(before, after));

    let mut lines: Vec<&str> = after[start..]
        .iter()
        .map(|l| l.trim_end())
        .filter(|l| !is_tui_chrome_line(l))
        .collect();

    while lines.first().is_some_and(|l| l.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }

    if lines.is_empty() {
        return None;
    }
    Some(lines.join("\n"))
}

pub(crate) fn common_prefix_len(before: &[String], after: &[String]) -> usize {
    before
        .iter()
        .zip(after.iter())
        .take_while(|(a, b)| a == b)
        .count()
}

pub(crate) fn is_tui_chrome_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.chars().all(|c| {
        matches!(
            c,
            '─' | '━'
                | '═'
                | '│'
                | '┃'
                | '╭'
                | '╮'
                | '╰'
                | '╯'
                | '┌'
                | '┐'
                | '└'
                | '┘'
        )
    }) {
        return true;
    }
    if matches!(trimmed, ">" | "❯" | "›" | "»") {
        return true;
    }
    if let Some(first) = trimmed.chars().next()
        && matches!(
            first,
            '⠋' | '⠙' | '⠹' | '⠸' | '⠼' | '⠴' | '⠦' | '⠧' | '⠇' | '⠏'
        )
    {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("thought for ")
        || lower.starts_with("baked for ")
        || lower.starts_with("brewed for ")
        || lower.starts_with("worked for ")
        || lower.contains("esc to interrupt")
        || lower.contains("? for shortcuts")
        || lower.contains("shift+tab to cycle")
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    (y, m as u32, d as u32)
}

fn utc_parts(unix_secs: u64) -> (i64, u32, u32, u64, u64, u64) {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    let h = rem / 3600;
    let min = (rem % 3600) / 60;
    let s = rem % 60;
    (y, m, d, h, min, s)
}

pub(crate) fn format_utc_stamp(unix_secs: u64) -> String {
    let (y, m, d, h, min, s) = utc_parts(unix_secs);
    format!("{y:04}{m:02}{d:02}-{h:02}{min:02}{s:02}")
}

pub(crate) fn format_utc_human(unix_secs: u64) -> String {
    let (y, m, d, h, min, s) = utc_parts(unix_secs);
    format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_markdown_includes_summary_goal_and_git_sections() {
        let md = build_handoff_markdown(&HandoffDocInput {
            from_baton: 1,
            to_baton: 2,
            from_agent: Some(CLIAgent::Antigravity),
            to_agent: CLIAgent::Claude,
            origin_label: "打包构建个 dmg",
            cwd: Some(Path::new("/work/tty7")),
            goal: Some("进入编码阶段"),
            summary_markdown: "1. 完成调研\n2. 排除旧路\n3. 修改 app.rs",
            git_status: Some("M src/ui/app.rs"),
            git_diff_stat: Some(" src/ui/app.rs | 12 ++++++"),
            unix_secs: 1_764_640_000,
        });
        assert!(md.contains("第 1 棒 -> 第 2 棒"));
        assert!(md.contains("Antigravity -> Claude Code"));
        assert!(md.contains("下一阶段目标：进入编码阶段"));
        assert!(md.contains("1. 完成调研"));
        assert!(md.contains("M src/ui/app.rs"));
        assert!(md.contains("src/ui/app.rs | 12 ++++++"));
    }

    #[test]
    fn guide_prompt_stays_single_line() {
        let without_goal = build_handoff_guide_prompt(".tmp/handoffs/a.md", None);
        assert!(!without_goal.contains('\n'));
        assert!(without_goal.contains(".tmp/handoffs/a.md"));

        let with_goal = build_handoff_guide_prompt(".tmp/handoffs/a.md", Some("补齐测试"));
        assert!(!with_goal.contains('\n'));
        assert!(with_goal.contains("补齐测试"));
    }

    #[test]
    fn terminal_diff_extracts_reply_after_prompt_anchor_and_drops_chrome() {
        let before = vec!["Earlier output".to_string(), "> old prompt".to_string()];
        let after = vec![
            "Earlier output".to_string(),
            "> old prompt".to_string(),
            "请先不要修改任何代码或执行命令，直接用极简 Markdown 输出 3 段阶段交接摘要".to_string(),
            "3. 关键文件路径、符号名与下一步具体动作".to_string(),
            "Thought for 4s".to_string(),
            "".to_string(),
            "1. 当前目标：实现交接功能".to_string(),
            "2. 已验证决策：统一投递 1 行引导".to_string(),
            "3. 下一步：修改 `src/ui/app.rs`".to_string(),
            "────────────────────────".to_string(),
            "❯".to_string(),
            "  ? for shortcuts".to_string(),
        ];
        let reply = extract_reply_from_terminal_diff(&before, &after).unwrap();
        assert_eq!(
            reply,
            "1. 当前目标：实现交接功能\n2. 已验证决策：统一投递 1 行引导\n3. 下一步：修改 `src/ui/app.rs`"
        );
    }

    #[test]
    fn chain_navigation_finds_previous_next_and_doc() {
        let a = TabId::new();
        let b = TabId::new();
        let doc = PathBuf::from(".tmp/handoffs/b2.md");
        let chain = HandoffChain {
            id: "c1".into(),
            nodes: vec![
                HandoffNode {
                    tab_id: a,
                    baton_index: 1,
                    agent: Some(CLIAgent::Antigravity),
                    label: "第一棒".into(),
                    doc_path: None,
                    goal: None,
                    handed_off: true,
                },
                HandoffNode {
                    tab_id: b,
                    baton_index: 2,
                    agent: Some(CLIAgent::Claude),
                    label: "第二棒".into(),
                    doc_path: Some(doc.clone()),
                    goal: Some("编码".into()),
                    handed_off: false,
                },
            ],
        };
        assert_eq!(chain.previous_of(a), None);
        assert_eq!(chain.previous_of(b).map(|n| n.tab_id), Some(a));
        assert_eq!(chain.next_of(a).map(|n| n.tab_id), Some(b));
        assert_eq!(chain.doc_for(b), Some(doc.as_path()));
    }
}
