//! Independent code review data model, context/plan builders, and reply extraction.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::cli_agent::CLIAgent;
use crate::core::handoff::{
    common_prefix_len, format_utc_human, format_utc_stamp, is_tui_chrome_line,
};
use crate::core::machine::TabId;

/// Maximum byte size of raw `git diff` embedded in `.tmp/reviews/*-context.md`.
pub const MAX_REVIEW_DIFF_BYTES: usize = 24 * 1024;

/// How much context from the source session is packaged for the independent reviewer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReviewScope {
    #[default]
    Recent,
    FullSession,
}

impl ReviewScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::Recent => "最近变更与近期指令",
            Self::FullSession => "整个会话",
        }
    }
}

/// Persistent parent-child relationship between a source session and an independent review sub-session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewLink {
    pub id: String,
    pub source_tab_id: TabId,
    pub review_tab_id: TabId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_agent: Option<CLIAgent>,
    pub reviewer_agent: CLIAgent,
    #[serde(default)]
    pub source_label: String,
    #[serde(default)]
    pub scope: ReviewScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<String>,
    pub context_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_path: Option<PathBuf>,
    #[serde(default)]
    pub created_at: u64,
}

pub struct ReviewContextDocInput<'a> {
    pub source_agent: Option<CLIAgent>,
    pub reviewer_agent: CLIAgent,
    pub source_label: &'a str,
    pub cwd: Option<&'a Path>,
    pub scope: ReviewScope,
    pub focus: Option<&'a str>,
    pub session_context_markdown: Option<&'a str>,
    pub git_status: Option<&'a str>,
    pub git_diff_stat: Option<&'a str>,
    pub git_diff: Option<&'a str>,
    pub git_recent_log: Option<&'a str>,
    pub unix_secs: u64,
}

/// Relative `.tmp/reviews/...-context.md` path inside the project workspace.
pub fn review_context_relative_path(
    source_agent: Option<CLIAgent>,
    reviewer: CLIAgent,
    unix_secs: u64,
    seq: u64,
) -> PathBuf {
    let stamp = format_utc_stamp(unix_secs);
    let from_slug = source_agent.map_or("agent", |a| a.slug());
    let to_slug = reviewer.slug();
    PathBuf::from(".tmp").join("reviews").join(format!(
        "{stamp}-r{seq}-{from_slug}-by-{to_slug}-context.md"
    ))
}

/// Derive the corresponding `.tmp/reviews/...-plan.md` path from a context path.
pub fn review_plan_relative_path(context_path: &Path) -> PathBuf {
    let file_name = context_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("review-context.md");
    let plan_name = if let Some(prefix) = file_name.strip_suffix("-context.md") {
        format!("{prefix}-plan.md")
    } else if let Some(stem) = file_name.strip_suffix(".md") {
        format!("{stem}-plan.md")
    } else {
        format!("{file_name}-plan.md")
    };
    match context_path.parent() {
        Some(parent) => parent.join(plan_name),
        None => PathBuf::from(plan_name),
    }
}

/// Truncate `s` to at most `max_bytes` on a UTF-8 char boundary.
pub fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> (&str, bool) {
    if s.len() <= max_bytes {
        return (s, false);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (&s[..end], true)
}

/// Build the Markdown context file consumed by the independent reviewer.
pub fn build_review_context_markdown(input: &ReviewContextDocInput<'_>) -> String {
    let from_name = input.source_agent.map_or("Agent", |a| a.display_name());
    let to_name = input.reviewer_agent.display_name();
    let stamp = format_utc_human(input.unix_secs);
    let mut out = String::new();
    out.push_str("# 独立审查上下文\n\n");
    out.push_str(&format!(
        "- 审查关系：{from_name} <- {to_name}（独立方案先行审查）\n"
    ));
    out.push_str(&format!("- 采集时间：{stamp} UTC\n"));
    out.push_str(&format!("- 上下文范围：{}\n", input.scope.label()));
    if !input.source_label.trim().is_empty() {
        out.push_str(&format!("- 来源会话：{}\n", input.source_label.trim()));
    }
    if let Some(cwd) = input.cwd {
        out.push_str(&format!("- 工作目录：`{}`\n", cwd.display()));
    }
    if let Some(focus) = input.focus.map(str::trim).filter(|f| !f.is_empty()) {
        out.push_str(&format!("- 补充审查重点：{focus}\n"));
    }

    out.push_str("\n## 来源会话意图与上下文\n\n");
    if let Some(ctx) = input
        .session_context_markdown
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push_str(ctx);
        out.push('\n');
    } else {
        out.push_str("（未采集到文本会话上下文，请直接核对下方 Git 变更与仓库代码。）\n");
    }

    let status = input.git_status.map(str::trim).filter(|s| !s.is_empty());
    let diff_stat = input.git_diff_stat.map(str::trim).filter(|s| !s.is_empty());
    let diff_raw = input.git_diff.map(str::trim).filter(|s| !s.is_empty());
    let recent_log = input
        .git_recent_log
        .map(str::trim)
        .filter(|s| !s.is_empty());

    out.push_str("\n## 客观代码变更\n");
    if status.is_none() && diff_stat.is_none() && diff_raw.is_none() && recent_log.is_none() {
        out.push_str("\n（当前工作区无未提交变更，且未读取到近期提交记录。）\n");
        return out;
    }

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
    if let Some(diff) = diff_raw {
        let (excerpt, truncated) = truncate_utf8_bytes(diff, MAX_REVIEW_DIFF_BYTES);
        out.push_str("\n### 变更详情 (`git diff`)\n\n```diff\n");
        out.push_str(excerpt.trim_end());
        out.push_str("\n```\n");
        if truncated {
            out.push_str(&format!(
                "\n> 注：`git diff` 超过 {} KB 上限已截断，请按上文变更统计直接读取相关源文件进行完整核对。\n",
                MAX_REVIEW_DIFF_BYTES / 1024
            ));
        }
    }
    if let Some(log) = recent_log {
        out.push_str("\n### 近期提交 (`git log`)\n\n```text\n");
        out.push_str(log);
        out.push_str("\n```\n");
    }
    out
}

/// Build the single-line plan-first guide prompt delivered to the review sub-session.
pub fn build_review_guide_prompt(rel_context_path: &str, focus: Option<&str>) -> String {
    let doc = rel_context_path.trim();
    let focus_line = focus.map(|f| {
        f.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    });
    match focus_line.as_deref().filter(|f| !f.is_empty()) {
        Some(focus) => format!(
            "请先读取独立审查上下文文件 `{doc}` 完成独立质量审查，本轮仅输出总体裁决与 P0/P1/P2 分级修复方案，暂不修改项目代码或执行 Git 变更。补充审查重点：{focus}"
        ),
        None => format!(
            "请先读取独立审查上下文文件 `{doc}` 完成独立质量审查，本轮仅输出总体裁决与 P0/P1/P2 分级修复方案，暂不修改项目代码或执行 Git 变更。"
        ),
    }
}

/// Build the persisted Markdown review plan document under `.tmp/reviews/`.
pub fn build_review_plan_markdown(
    source_label: &str,
    reviewer: CLIAgent,
    plan_body: &str,
    unix_secs: u64,
) -> String {
    let stamp = format_utc_human(unix_secs);
    let mut out = String::new();
    out.push_str("# 独立审查方案\n\n");
    out.push_str(&format!("- 审查 Agent：{}\n", reviewer.display_name()));
    out.push_str(&format!("- 生成时间：{stamp} UTC\n"));
    if !source_label.trim().is_empty() {
        out.push_str(&format!("- 对应源会话：{}\n", source_label.trim()));
    }
    out.push_str("\n## 审查结论与分级修复方案\n\n");
    let body = plan_body.trim();
    if body.is_empty() {
        out.push_str("（尚未提取到审查回复正文，请切换至审查子会话确认输出。）\n");
    } else {
        out.push_str(body);
        out.push('\n');
    }
    out
}

/// Build the single-line fix prompt sent back to the parent session.
pub fn build_send_back_fix_prompt(rel_plan_path: &str) -> String {
    let plan = rel_plan_path.trim();
    format!("请先读取独立审查方案 `{plan}`，核对其中指出的 P0/P1/P2 问题并逐项修复后重新验证。")
}

/// Clean captured terminal buffer lines for fallback review context.
pub fn extract_terminal_context_lines(lines: &[String], max_lines: usize) -> Option<String> {
    if lines.is_empty() || max_lines == 0 {
        return None;
    }
    let mut cleaned: Vec<&str> = lines
        .iter()
        .map(|l| l.trim_end())
        .filter(|l| !is_tui_chrome_line(l))
        .collect();
    while cleaned.first().is_some_and(|l| l.trim().is_empty()) {
        cleaned.remove(0);
    }
    while cleaned.last().is_some_and(|l| l.trim().is_empty()) {
        cleaned.pop();
    }
    if cleaned.is_empty() {
        return None;
    }
    let start = cleaned.len().saturating_sub(max_lines);
    let body = cleaned[start..].join("\n");
    Some(format!("### 终端屏幕摘录\n\n```text\n{body}\n```"))
}

/// Extract the reviewer's reply from terminal lines captured before/after the review turn.
pub fn extract_review_plan_from_terminal_diff(
    before: &[String],
    after: &[String],
) -> Option<String> {
    if after.is_empty() {
        return None;
    }
    let anchors = [
        "暂不修改项目代码或执行 Git 变更",
        "暂不修改项目代码",
        "P0/P1/P2 分级修复方案",
        "分级修复方案",
        "本轮仅输出总体裁决与 P0/P1/P2 分级修复方案",
        "本轮仅输出总体裁决",
        "完成独立质量审查",
        "请先读取独立审查上下文文件",
        "-context.md",
    ];
    let start = anchors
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_and_plan_paths_stay_under_tmp_reviews() {
        let ctx = review_context_relative_path(
            Some(CLIAgent::Antigravity),
            CLIAgent::Claude,
            1_764_640_000,
            7,
        );
        assert_eq!(
            ctx,
            PathBuf::from(".tmp/reviews/20251202-014640-r7-antigravity-by-claude-context.md")
        );
        assert_eq!(
            review_plan_relative_path(&ctx),
            PathBuf::from(".tmp/reviews/20251202-014640-r7-antigravity-by-claude-plan.md")
        );
    }

    #[test]
    fn guide_and_send_back_prompts_stay_single_line() {
        let guide = build_review_guide_prompt(
            ".tmp/reviews/demo-context.md",
            Some("重点看并发竞态\n以及权限校验"),
        );
        assert!(!guide.contains('\n'));
        assert!(guide.contains(".tmp/reviews/demo-context.md"));
        assert!(guide.contains("P0/P1/P2"));
        assert!(guide.contains("重点看并发竞态 以及权限校验"));

        let guide_plain = build_review_guide_prompt(".tmp/reviews/demo-context.md", None);
        assert!(!guide_plain.contains('\n'));
        assert!(!guide_plain.contains("补充审查重点"));

        let fix = build_send_back_fix_prompt(".tmp/reviews/demo-plan.md");
        assert!(!fix.contains('\n'));
        assert!(fix.contains(".tmp/reviews/demo-plan.md"));
        assert!(fix.contains("P0/P1/P2"));
    }

    #[test]
    fn context_markdown_truncates_oversized_diff_safely_on_utf8_boundary() {
        let big_diff = "中".repeat(MAX_REVIEW_DIFF_BYTES / 3 + 100);
        let md = build_review_context_markdown(&ReviewContextDocInput {
            source_agent: Some(CLIAgent::Antigravity),
            reviewer_agent: CLIAgent::Codex,
            source_label: "交接文档",
            cwd: Some(Path::new("/work/tty7")),
            scope: ReviewScope::Recent,
            focus: Some("关注内存泄漏"),
            session_context_markdown: Some("1. 实现审查功能"),
            git_status: Some("M src/ui/app.rs"),
            git_diff_stat: Some(" src/ui/app.rs | 10 +++"),
            git_diff: Some(&big_diff),
            git_recent_log: None,
            unix_secs: 1_764_640_000,
        });
        assert!(md.contains("Antigravity <- Codex"));
        assert!(md.contains("最近变更与近期指令"));
        assert!(md.contains("关注内存泄漏"));
        assert!(md.contains("已截断"));
    }

    #[test]
    fn terminal_context_and_plan_diff_strip_tui_chrome() {
        let ctx = extract_terminal_context_lines(
            &[
                "────────────────".into(),
                "❯".into(),
                "用户：请实现审查功能".into(),
                "助手：已完成设计".into(),
                "  ? for shortcuts".into(),
            ],
            10,
        )
        .unwrap();
        assert!(ctx.contains("用户：请实现审查功能"));
        assert!(!ctx.contains("? for shortcuts"));

        let before = vec!["Claude Code".into()];
        let after = vec![
            "Claude Code".into(),
            "> 请先读取独立审查上下文文件 `.tmp/reviews/a.md` 完成独立质量审查，本轮仅输出总体裁决与 P0/P1/P2 分级修复方案，暂不修改项目代码或执行 Git 变更。".into(),
            "Thought for 3s".into(),
            "### 总体裁决：有条件通过".into(),
            "- P0：修复空指针".into(),
            "────────────────".into(),
            "❯".into(),
        ];
        let plan = extract_review_plan_from_terminal_diff(&before, &after).unwrap();
        assert_eq!(plan, "### 总体裁决：有条件通过\n- P0：修复空指针");
    }

    #[test]
    fn extract_review_plan_skips_hard_wrapped_guide_lines() {
        let before = vec!["OpenCode".into()];
        let after = vec![
            "OpenCode".into(),
            "> 请先读取独立审查上下文文件 `.tmp/reviews/20261203-r1-codex-by-opencode-".into(),
            "context.md` 完成独立质量审查，本轮仅输出总体裁决与 P0/P1/P2 分级修复方案，".into(),
            "暂不修改项目代码或执行 Git 变更。".into(),
            "⠋ Reading files...".into(),
            "### 总体裁决：需修复".into(),
            "- P0：补全最终裁决回写".into(),
            "- P1：支持多轮刷新".into(),
            "────────────────".into(),
        ];
        let plan = extract_review_plan_from_terminal_diff(&before, &after).unwrap();
        assert_eq!(
            plan,
            "### 总体裁决：需修复\n- P0：补全最终裁决回写\n- P1：支持多轮刷新"
        );
    }
}
