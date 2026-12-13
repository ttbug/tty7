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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GitScope {
    #[default]
    Working,
    Last,
    Commit,
    Range,
    Branch,
    Files,
}

#[derive(Default)]
pub struct ReviewGit {
    pub target: String,
    pub status: String,
    pub stat: String,
    pub diff: String,
}

#[derive(Debug)]
pub struct InvalidTarget;

/// Resolve mutable refs before collecting either the stat or the patch.
pub fn collect_review_git(
    host: &dyn crate::host::Host,
    cwd: &Path,
    scope: GitScope,
    input: &str,
) -> Result<ReviewGit, InvalidTarget> {
    use GitScope::*;
    let run = |args: &[&str]| {
        let output = host.git(cwd, args).map_err(|_| InvalidTarget)?;
        if !output.success() {
            return Err(InvalidTarget);
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let resolve = |name: &str| {
        if name.is_empty()
            || name.starts_with('-')
            || name.contains("..")
            || name.chars().any(char::is_whitespace)
        {
            return Err(InvalidTarget);
        }
        let id = run(&[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{name}^{{commit}}"),
        ])?;
        Ok(id.trim().to_owned())
    };
    let input = input.trim();
    let mut git = ReviewGit::default();
    let mut revisions = Vec::new();
    let mut paths = Vec::new();
    match scope {
        Working | Files => {
            if scope == Files {
                for line in input.lines().map(str::trim).filter(|s| !s.is_empty()) {
                    if Path::new(line)
                        .components()
                        .any(|p| !matches!(p, std::path::Component::Normal(_)))
                    {
                        return Err(InvalidTarget);
                    }
                    paths.push(line);
                }
                if paths.is_empty() {
                    return Err(InvalidTarget);
                }
            }
            let mut status = vec![
                "--literal-pathspecs",
                "status",
                "--short",
                "--untracked-files=all",
                "--",
            ];
            status.extend_from_slice(&paths);
            git.status = run(&status)?;
            if scope == Files && git.status.trim().is_empty() {
                return Err(InvalidTarget);
            }
            if let Ok(head) = resolve("HEAD") {
                revisions.push(head);
            }
            git.target = format!(
                "工作区相对 {}，范围：{}",
                revisions.first().map(String::as_str).unwrap_or("空仓库"),
                if paths.is_empty() {
                    "整个仓库".to_string()
                } else {
                    paths.join("、")
                }
            );
        }
        Commit | Last => {
            let id = resolve(if scope == Last { "HEAD" } else { input })?;
            git.target = format!("单次提交 {id}（合并提交相对第一父提交）");
            revisions.push(id);
        }
        Range | Branch => {
            let (base, end) = if scope == Range {
                input.split_once("..").ok_or(InvalidTarget)?
            } else {
                (input, "HEAD")
            };
            let mut base = resolve(base.trim())?;
            let end = resolve(end.trim())?;
            if scope == Branch {
                base = run(&["merge-base", &base, &end])?.trim().to_owned();
            }
            git.target = format!("{base}..{end}");
            revisions.extend([base, end]);
        }
    }
    let patch = |stat: bool, cached: bool| {
        let mut args = vec!["--literal-pathspecs"];
        if matches!(scope, Commit | Last) {
            args.extend(["show", "--format=", "--first-parent", "--root"]);
        } else {
            args.push("diff");
        }
        args.extend(["--no-color", "--no-ext-diff", "--no-textconv"]);
        if stat {
            args.push("--stat");
        }
        if cached {
            args.push("--cached");
        }
        args.extend(revisions.iter().map(String::as_str));
        args.push("--");
        args.extend_from_slice(&paths);
        run(&args)
    };
    let read = |stat| {
        let mut text = String::new();
        if revisions.is_empty() {
            text.push_str(&patch(stat, true)?);
        }
        text.push_str(&patch(stat, false)?);
        Ok::<_, InvalidTarget>(text)
    };
    git.stat = read(true)?;
    git.diff = read(false)?;
    Ok(git)
}

/// How much context from the source session is packaged for the independent reviewer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReviewScope {
    #[default]
    Recent,
    FullSession,
    None,
}

impl ReviewScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::Recent => "近期指令与回复",
            Self::FullSession => "整个会话（受采集上限限制）",
            Self::None => "不附带会话记录",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewBinding {
    pub host_id: u64,
    pub source_pane: u64,
    pub source_session: Option<String>,
    pub source_cwd: Option<PathBuf>,
    pub review_pane: Option<u64>,
}

impl ReviewBinding {
    pub fn matches_source(
        &self,
        host: u64,
        pane: u64,
        cwd: Option<&Path>,
        session: Option<&str>,
    ) -> bool {
        self.host_id == host
            && self.source_pane == pane
            && self.source_cwd.as_deref() == cwd
            && self
                .source_session
                .as_deref()
                .is_none_or(|id| Some(id) == session)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IssueStatus {
    Open,
    Sent,
    Verified,
    Reopened,
    Deferred,
    Dismissed,
    Unverified,
}

impl IssueStatus {
    pub fn selectable(self) -> bool {
        matches!(self, Self::Open | Self::Reopened | Self::Unverified)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewIssue {
    pub number: u32,
    pub priority: String,
    pub title: String,
    pub status: IssueStatus,
    pub evidence: String,
    #[serde(skip)]
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewProgress {
    pub items: Vec<ReviewIssue>,
    pub reviewer_session: Option<String>,
    pub clean: bool,
    pub round: u32,
    pub checking: bool,
    pub latest_report: Option<PathBuf>,
}

fn issue_rows(body: &str) -> Option<Vec<(u32, &str, &str)>> {
    let mut rows = Vec::new();
    for line in body.lines() {
        let line = line
            .trim()
            .trim_start_matches("- ")
            .trim_matches('|')
            .trim();
        let Some(rest) = line.strip_prefix('R') else {
            continue;
        };
        if !rest.starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        let mut fields = rest.splitn(3, '|').map(str::trim);
        let id = fields.next()?.parse::<u32>().ok()?;
        let kind = fields.next()?;
        let detail = fields.next()?;
        if id == 0 || detail.is_empty() || rows.iter().any(|(n, _, _)| *n == id) {
            return None;
        }
        rows.push((id, kind, detail));
    }
    Some(rows)
}

impl ReviewProgress {
    pub fn from_report(body: &str, reviewer_session: Option<String>) -> Self {
        let mut result = Self {
            reviewer_session,
            ..Default::default()
        };
        let Some(rows) = issue_rows(body) else {
            return result;
        };
        if rows
            .iter()
            .any(|(_, priority, _)| !matches!(*priority, "P0" | "P1" | "P2"))
        {
            return result;
        }
        result.clean = rows.is_empty() && body.lines().any(|l| l.trim() == "NO_FINDINGS");
        result.items = rows
            .into_iter()
            .map(|(number, priority, title)| ReviewIssue {
                number,
                priority: priority.into(),
                title: title.into(),
                status: IssueStatus::Open,
                evidence: String::new(),
                selected: false,
            })
            .collect();
        result
    }

    fn ids(&self, matches: impl Fn(&ReviewIssue) -> bool) -> Option<String> {
        let ids = self
            .items
            .iter()
            .filter(|i| matches(i))
            .map(|i| format!("R{}", i.number))
            .collect::<Vec<_>>();
        (!ids.is_empty()).then(|| ids.join(", "))
    }

    pub fn fix_prompt(&self, path: &str) -> Option<String> {
        if self.checking {
            return None;
        }
        let ids = self.ids(|i| i.selected && i.status.selectable())?;
        Some(format!(
            "请读取独立审查方案 `{path}`，仅核对并修复这些编号：{ids}。其他问题保持不动。逐项报告修改、验证命令和结果，无法修复时说明原因。"
        ))
    }

    pub fn mark_sent(&mut self) {
        for i in &mut self.items {
            if i.selected && i.status.selectable() {
                i.status = IssueStatus::Sent;
                i.selected = false;
            }
        }
    }

    pub fn begin_recheck(&mut self, path: &str) -> Option<String> {
        if self.checking {
            return None;
        }
        let ids = self.ids(|i| i.status == IssueStatus::Sent)?;
        self.round += 1;
        self.checking = true;
        Some(format!(
            "只读复审原方案 `{path}` 中的 {ids}。根据当前工作区和后续提交实际核对修复与回归，不能仅依据旧快照。禁止修改文件或 Git 状态。每项单独一行，严格输出 编号 | PASS、FAIL 或 UNKNOWN | 证据与验证结果。仅确认修复后使用 PASS，无法核实时用 UNKNOWN。不得省略、增加或重复编号。"
        ))
    }

    pub fn apply_recheck(&mut self, body: &str) -> bool {
        if !self.checking {
            return false;
        }
        let Some(rows) = issue_rows(body) else {
            return false;
        };
        let sent = self.items.iter().filter(|i| i.status == IssueStatus::Sent);
        if rows.is_empty()
            || rows.len() != sent.clone().count()
            || rows.iter().any(|(n, k, _)| {
                !matches!(*k, "PASS" | "FAIL" | "UNKNOWN") || !sent.clone().any(|i| i.number == *n)
            })
        {
            return false;
        }
        for (number, kind, evidence) in rows {
            let issue = self.items.iter_mut().find(|i| i.number == number).unwrap();
            issue.status = match kind {
                "PASS" => IssueStatus::Verified,
                "FAIL" => IssueStatus::Reopened,
                _ => IssueStatus::Unverified,
            };
            issue.evidence = evidence.into();
        }
        self.checking = false;
        true
    }
}

/// Persistent parent-child relationship between a source session and an independent review sub-session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewLink {
    pub id: String,
    pub source_tab_id: TabId,
    pub review_tab_id: TabId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<ReviewBinding>,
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
    pub progress: ReviewProgress,
    #[serde(default)]
    pub created_at: u64,
}

impl ReviewLink {
    pub fn result_tag(&self) -> String {
        if self.progress.checking {
            format!("{}-check-{}", self.id, self.progress.round)
        } else {
            self.id.clone()
        }
    }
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
    pub git_target: &'a str,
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

    out.push_str(&format!(
        "- Git 审查范围：{}。仅审查该范围内的变更，不混入其他工作区或历史改动。\n",
        input.git_target
    ));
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
    out.push_str("\n## 客观代码变更\n");
    if status.is_none() && diff_stat.is_none() && diff_raw.is_none() {
        out.push_str("\n（所选范围未采集到代码变更。）\n");
        return out;
    }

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
    if let Some(diff) = diff_raw {
        let (excerpt, truncated) = truncate_utf8_bytes(diff, MAX_REVIEW_DIFF_BYTES);
        out.push_str("\n### 变更详情\n\n```diff\n");
        out.push_str(excerpt.trim_end());
        out.push_str("\n```\n");
        if truncated {
            out.push_str(&format!(
                "\n> 注：`git diff` 超过 {} KB 上限已截断，请按所选 Git 范围补读差异，无法核实时注明遗漏。\n",
                MAX_REVIEW_DIFF_BYTES / 1024
            ));
        }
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
    let guide = match focus_line.as_deref().filter(|f| !f.is_empty()) {
        Some(focus) => format!(
            "请先读取独立审查上下文文件 `{doc}` 完成独立质量审查，本轮仅输出总体裁决与 P0/P1/P2 分级修复方案，暂不修改项目代码或执行 Git 变更。补充审查重点：{focus}"
        ),
        None => format!(
            "请先读取独立审查上下文文件 `{doc}` 完成独立质量审查，本轮仅输出总体裁决与 P0/P1/P2 分级修复方案，暂不修改项目代码或执行 Git 变更。"
        ),
    };
    format!(
        "{guide} 总体裁决后每个问题以独立纯文本行开头，格式为 R1 | P0 | 文件:行号 标题，编号从 R1 递增且唯一，级别用 P0/P1/P2。后续分行说明证据、影响、修复建议与验证方式。无问题则单独输出 NO_FINDINGS，说明审查限制。"
    )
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
    fn review_targets_isolate_history_worktree_and_literal_paths() {
        use GitScope::*;
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        let host = crate::host::local::LocalHost::new();
        let run = |args: &[&str]| assert!(host.git(cwd, args).unwrap().success(), "{args:?}");
        let commit = || {
            run(&[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "--no-gpg-sign",
                "-m",
                "fixture",
            ])
        };
        let collect = |scope, input: &str| collect_review_git(&*host, cwd, scope, input);
        run(&["init", "-b", "main"]);
        std::fs::write(cwd.join("a[1]"), "first\n").unwrap();
        run(&["add", "."]);
        assert!(collect(Working, "").unwrap().diff.contains("+first"));
        commit();
        run(&["switch", "-c", "topic"]);
        std::fs::write(cwd.join("a[1]"), "second\n").unwrap();
        run(&["add", "."]);
        commit();
        std::fs::write(cwd.join("a[1]"), "staged\n").unwrap();
        run(&["add", "."]);
        std::fs::write(cwd.join("other"), "untracked\n").unwrap();
        for (scope, input) in [
            (Last, ""),
            (Commit, "HEAD"),
            (Range, "main..HEAD"),
            (Branch, "main"),
        ] {
            let snapshot = collect(scope, input).unwrap();
            assert!(snapshot.diff.contains("+second"));
            assert!(!snapshot.diff.contains("staged"));
            assert!(snapshot.status.is_empty());
        }
        assert!(collect(Commit, "main").unwrap().diff.contains("+first"));
        let snapshot = collect(Files, "a[1]").unwrap();
        assert!(snapshot.diff.contains("+staged"));
        assert!(!snapshot.status.contains("other"));
        assert!(collect(Working, "").unwrap().status.contains("?? other"));
        for (scope, input) in [
            (Commit, "--help"),
            (Branch, "missing"),
            (Range, "main...HEAD"),
            (Range, "main.."),
            (Files, "../other"),
            (Files, ""),
            (Files, "missing"),
        ] {
            assert!(collect(scope, input).is_err(), "{input}");
        }
    }

    #[test]
    fn review_binding_rejects_reused_panes_and_lost_identity() {
        let b = ReviewBinding {
            host_id: 1,
            source_pane: 7,
            source_cwd: Some("/repo".into()),
            source_session: Some("one".into()),
            review_pane: Some(8),
        };
        let cwd = Some(Path::new("/repo"));
        assert!(b.matches_source(1, 7, cwd, Some("one")));
        assert!(!b.matches_source(2, 7, cwd, Some("one")));
        assert!(!b.matches_source(1, 8, cwd, Some("one")));
        assert!(!b.matches_source(1, 7, None, Some("one")));
        assert!(!b.matches_source(1, 7, cwd, None));
        assert!(!b.matches_source(1, 7, cwd, Some("two")));
    }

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
    fn selective_fix_and_recheck_require_exact_ids_and_evidence() {
        let mut progress = ReviewProgress::from_report(
            "总体裁决\nR1 | P0 | src/a:1 race\nR2 | P1 | src/b:2 stale\nR3 | P2 | later",
            Some("reviewer".into()),
        );
        assert_eq!(progress.items.len(), 3);
        assert!(progress.fix_prompt("plan.md").is_none());
        progress.items[1].selected = true;
        progress.items[0].selected = true;
        let prompt = progress.fix_prompt("plan.md").unwrap();
        assert!(prompt.contains("R1, R2"));
        assert!(!prompt.contains("R3"));
        progress.mark_sent();
        assert!(progress.fix_prompt("plan.md").is_none());
        assert!(progress.begin_recheck("plan.md").is_some());
        assert!(progress.begin_recheck("plan.md").is_none());
        for bad in [
            "R1 | PASS | ok",
            "R1 | PASS | ok\nR1 | FAIL | no",
            "R1 | PASS | ok\nR3 | PASS | ok",
            "R1 | PASS | ok\nR2 | PASS | ",
        ] {
            let old = progress.clone();
            assert!(!progress.apply_recheck(bad));
            assert_eq!(progress, old);
        }
        assert!(progress.apply_recheck("R2 | FAIL | still stale\nR1 | PASS | regression passed"));
        assert_eq!(progress.items[0].status, IssueStatus::Verified);
        assert_eq!(progress.items[1].status, IssueStatus::Reopened);
        assert_eq!(progress.items[2].status, IssueStatus::Open);
        assert!(!progress.apply_recheck("R1 | PASS | old"));
        assert!(
            ReviewProgress::from_report("R1 | P0 | a\nR1 | P1 | b", None)
                .items
                .is_empty()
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
            git_target: "工作区",
            unix_secs: 1_764_640_000,
        });
        assert!(md.contains("Antigravity <- Codex"));
        assert!(md.contains("近期指令与回复"));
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
