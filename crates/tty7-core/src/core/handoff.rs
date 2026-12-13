//! Session handoff data model, Markdown document builder, and reply extraction.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::cli_agent::CLIAgent;
use crate::core::machine::TabId;

/// The agent supplies facts, tty7 merges the approved history and review status.
pub const HANDOFF_SUMMARY_PROMPT: &str = "\
不要修改代码或执行命令。用简短 Markdown 输出以下四个三级标题与正文，严格保留标题。仅记录有依据的事实，未知写待确认，排除密钥、凭据和自动注入指令。已接手的任务只补充本阶段新增或变更的需求、决策和验证，旧记录由 tty7 继承。\n\
### 原始需求与约束\n用户的原始目标、限制和验收标准。\n\
### 关键决策与排除方案\n说明取舍和排除原因。\n\
### 验证记录\n列出实际执行的命令、结果、失败和未验证项。\n\
### 当前进度与下一步\n已完成、阻塞、关键路径及下一步动作。";

/// Put the closing marker first so an echoed instruction cannot match itself.
pub fn relay_prompt(prompt: &str, tag: &str) -> String {
    format!(
        "{prompt} 请将完整正文包在一对标签内，结束标签为 </{tag}>，开始标签为 <{tag}>，两个标签各占一行。"
    )
}

pub fn relay_result<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let (_, tail) = text.rsplit_once(&format!("<{tag}>"))?;
    let (body, _) = tail.split_once(&format!("</{tag}>"))?;
    let body = body.trim();
    (!body.is_empty()).then_some(body)
}

/// One session node inside a relay handoff chain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffNode {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<super::task_context::TaskReceipt>,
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

    pub fn awaiting_receipt(&self, tab_id: TabId) -> bool {
        self.previous_of(tab_id).is_some_and(|p| !p.handed_off)
    }

    pub fn confirm_receipt(&mut self, tab_id: TabId) {
        if let Some(previous) = self.previous_of(tab_id).map(|p| p.tab_id)
            && let Some(source) = self.node_mut(previous)
        {
            source.handed_off = true;
        }
    }

    /// Detach only the unconfirmed tail, leaving the terminal and document intact.
    pub fn cancel_receipt(&mut self, source: TabId) {
        if let Some(target) = self.nodes.last().map(|n| n.tab_id)
            && self
                .previous_of(target)
                .is_some_and(|p| p.tab_id == source && !p.handed_off)
        {
            self.nodes.pop();
        }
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
    request_id: u64,
) -> PathBuf {
    let stamp = format_utc_stamp(unix_secs);
    let from_slug = from_agent.map_or("agent", |a| a.slug());
    let to_slug = to_agent.slug();
    PathBuf::from(".tmp").join("handoffs").join(format!(
        "{stamp}-b{to_baton}-{request_id}-{from_slug}-to-{to_slug}.md"
    ))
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
            out.push_str("\n### 变更统计\n\n```text\n");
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
            "请先读取交接文档 `{doc}`，按原始需求、约束和下一阶段目标继续任务。核对关键决策、验证记录、未关闭的审查问题与当前 Git 状态，暂缓项不自动执行，历史验证不能代替当前验证。"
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
        "已完成、阻塞、关键路径及下一步动作。",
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
    fn relay_result_requires_a_complete_current_nonempty_block() {
        assert!(relay_result(&relay_prompt("test", "t2"), "t2").is_none());
        for text in [
            "old",
            "<t1>old</t1>",
            "<t2>partial",
            "<t2>   </t2>",
            "<t2>old</t2><t2>partial",
        ] {
            assert_eq!(relay_result(text, "t2"), None);
        }
        assert_eq!(
            relay_result("echo\n<t2>\nready\n</t2>\nstatus", "t2"),
            Some("ready")
        );
    }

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
        let mut chain = HandoffChain {
            id: "c1".into(),
            nodes: vec![
                HandoffNode {
                    receipt: None,
                    tab_id: a,
                    baton_index: 1,
                    agent: Some(CLIAgent::Antigravity),
                    label: "第一棒".into(),
                    doc_path: None,
                    goal: None,
                    handed_off: false,
                },
                HandoffNode {
                    receipt: None,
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
        assert!(chain.awaiting_receipt(b));
        let mut cancelled = chain.clone();
        cancelled.cancel_receipt(b);
        assert_eq!(cancelled, chain);
        cancelled.cancel_receipt(a);
        assert_eq!(cancelled.nodes.len(), 1);
        chain.confirm_receipt(TabId::new());
        assert!(chain.awaiting_receipt(b));
        chain.confirm_receipt(b);
        chain.cancel_receipt(a);
        assert_eq!(chain.nodes.len(), 2);
        assert!(!chain.awaiting_receipt(b));
        assert!(chain.node(a).unwrap().handed_off);
        assert!(!chain.node(b).unwrap().handed_off);
        assert_eq!(chain.previous_of(a), None);
        assert_eq!(chain.previous_of(b).map(|n| n.tab_id), Some(a));
        assert_eq!(chain.next_of(a).map(|n| n.tab_id), Some(b));
        assert_eq!(chain.doc_for(b), Some(doc.as_path()));
    }
}
