//! Independent code review modal, bypass context capture, plan watcher, and top banner.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{AnyElement, App, Context, Entity, Subscription, Window, div, prelude::*, px, rems};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme as _, Icon, IconName, WindowExt as _, h_flex, v_flex};

use crate::core::agent_history::{
    Roots, SessionKey, extract_session_context, latest_assistant_reply,
};
use crate::core::cli_agent::{AgentStatus, CLIAgent};
use crate::core::handoff::{compact_label, relay_prompt, relay_result};
use crate::core::machine::TabId;
use crate::core::review::{
    GitScope, MAX_REVIEW_DIFF_BYTES, ReviewBinding, ReviewContextDocInput, ReviewGit, ReviewLink,
    ReviewScope, build_review_context_markdown, build_review_guide_prompt,
    build_review_plan_markdown, build_send_back_fix_prompt, collect_review_git,
    extract_review_plan_from_terminal_diff, extract_terminal_context_lines,
    review_context_relative_path, review_plan_relative_path,
};
use crate::terminal::view::TerminalView;
use crate::ui::app::{Tab, Tty7App, new_terminal};
use crate::ui::dialog::{self, Tone};
use crate::ui::handoff_prompt::relay_busy;
use crate::ui::host_ops::{HostOps, SharedHost};
use crate::ui::i18n::{L10nKey, t, t_fmt};
use crate::ui::pane::Pane;
use crate::ui::right_panel::{META, TEXT};

const REVIEW_POLL_INTERVAL: Duration = Duration::from_millis(250);
const REVIEW_SETTLE_DELAY: Duration = Duration::from_millis(800);
const REVIEW_QUIET_TICKS: u32 = 32; // ~8.0s of quiet output for unhooked agents
const REVIEW_HOOK_GRACE: Duration = Duration::from_secs(15);

pub(crate) struct ReviewPrompt {
    source_tab_id: TabId,
    source_pane: Entity<TerminalView>,
    origin_label: String,
    agents: Vec<CLIAgent>,
    selected: usize,
    scope: ReviewScope,
    git_scope: GitScope,
    git_input: Entity<InputState>,
    focus: Entity<InputState>,
    _sub: Subscription,
}

pub(crate) struct PendingReviewPlan {
    pub(crate) review_pane: Entity<TerminalView>,
    pub(crate) before_lines: Vec<String>,
    pub(crate) capturing: bool,
    pub(crate) started_at: std::time::Instant,
    pub(crate) captured_turns: u64,
    pub(crate) last_quiet_capture_lines: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
fn should_trigger_quiet_review_capture(
    agent: CLIAgent,
    has_rich: bool,
    status: Option<AgentStatus>,
    elapsed: Duration,
    quiet_ticks: u32,
    before_lines: &[String],
    now_lines: &[String],
    last_quiet_capture_lines: &[String],
) -> bool {
    if has_rich || relay_busy(status) {
        return false;
    }
    let supports_hooks = crate::core::agent_hooks::HookAgent::of_detected(agent).is_some();
    if supports_hooks && elapsed < REVIEW_HOOK_GRACE {
        return false;
    }
    if quiet_ticks < REVIEW_QUIET_TICKS || now_lines == last_quiet_capture_lines {
        return false;
    }
    extract_review_plan_from_terminal_diff(before_lines, now_lines).is_some()
}

#[derive(Clone, Copy)]
enum ReviewPlanAction {
    OpenDoc,
    Issues,
}

fn unix_secs_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn display_review_rel_path(path: &Path) -> String {
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && parent.ends_with(".tmp/reviews")
    {
        return PathBuf::from(".tmp")
            .join("reviews")
            .join(name)
            .to_string_lossy()
            .into_owned();
    }
    path.to_string_lossy().into_owned()
}

pub(crate) fn default_reviewer_index(agents: &[CLIAgent], source_agent: Option<CLIAgent>) -> usize {
    if let Some(src) = source_agent
        && let Some(pos) = agents.iter().position(|&a| a != src)
    {
        return pos;
    }
    0
}

fn render_agent_icon(
    agent: CLIAgent,
    active: bool,
    muted: gpui::Hsla,
    fg: gpui::Hsla,
) -> AnyElement {
    if let Some(path) = agent.colour_icon_path() {
        gpui::img(path)
            .flex_shrink_0()
            .size(px(15.))
            .into_any_element()
    } else {
        gpui::svg()
            .path(agent.icon_path())
            .flex_shrink_0()
            .size(px(15.))
            .text_color(if active { fg } else { muted })
            .into_any_element()
    }
}

impl Tty7App {
    pub(crate) fn review_link_for_tab(&self, tab_id: TabId) -> Option<&ReviewLink> {
        self.review_links.iter().find(|l| l.review_tab_id == tab_id)
    }

    pub(crate) fn review_link_for_tab_mut(&mut self, tab_id: TabId) -> Option<&mut ReviewLink> {
        self.review_links
            .iter_mut()
            .find(|l| l.review_tab_id == tab_id)
    }

    pub(crate) fn active_review_count_for_parent(&self, parent_tab_id: TabId) -> usize {
        self.review_links
            .iter()
            .filter(|link| {
                link.source_tab_id == parent_tab_id
                    && self
                        .tabs
                        .iter()
                        .any(|t| t.tree_id.get() == link.review_tab_id)
            })
            .count()
    }

    pub(crate) fn review_candidate_agents(
        &self,
        source_agent: Option<CLIAgent>,
        cx: &App,
    ) -> Vec<CLIAgent> {
        crate::ui::handoff_prompt::filter_relay_candidates(
            self.offered_agents(cx),
            source_agent,
            false,
        )
    }

    pub(crate) fn open_review_prompt(
        &mut self,
        index: usize,
        source: Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let source_tab_id = tab.tree_id.get();
        let source_agent = source.read(cx).agent();
        let origin_label = self
            .full_tab_label(tab, Some(window), cx)
            .unwrap_or_else(|| {
                source_agent
                    .map(|a| a.display_name().to_string())
                    .unwrap_or_else(|| t(L10nKey::WindowUntitled).to_string())
            });

        let agents = self.review_candidate_agents(source_agent, cx);
        let selected = default_reviewer_index(&agents, source_agent);

        let focus = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(L10nKey::ReviewDialogFocusPlaceholder))
        });
        focus.update(cx, |state, cx| state.focus(window, cx));
        let sub = cx.subscribe_in(
            &focus,
            window,
            |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } => this.submit_review_prompt(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            },
        );

        self.review_prompt = Some(ReviewPrompt {
            source_tab_id,
            source_pane: source,
            origin_label,
            agents,
            selected,
            scope: ReviewScope::Recent,
            git_scope: GitScope::Working,
            git_input: cx.new(|cx| InputState::new(window, cx).multi_line(true).auto_grow(1, 3)),
            focus,
            _sub: sub,
        });
        cx.notify();
    }

    pub(crate) fn cancel_review_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.review_prompt.take().is_some() {
            self.focus_active(window, cx);
            cx.notify();
        }
    }

    pub(crate) fn submit_review_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.review_prompt.take() else {
            return;
        };
        let target_agent = prompt.agents[prompt.selected];
        let scope = prompt.scope;
        let focus = prompt.focus.read(cx).value().trim().to_string();
        let focus = (!focus.is_empty()).then_some(focus);
        let Some(source_index) = self
            .tabs
            .iter()
            .position(|t| t.tree_id.get() == prompt.source_tab_id)
        else {
            self.focus_active(window, cx);
            cx.notify();
            return;
        };
        self.start_independent_review(
            source_index,
            prompt.source_pane.clone(),
            target_agent,
            scope,
            focus,
            Some(prompt),
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_independent_review(
        &mut self,
        index: usize,
        source: Entity<TerminalView>,
        target_agent: CLIAgent,
        scope: ReviewScope,
        focus: Option<String>,
        custom: Option<ReviewPrompt>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let source_tab_id = tab.tree_id.get();

        // Read-only bypass snapshot: never write prompts into or alter the source session.
        let (
            host,
            spawn_cwd,
            host_cwd,
            shell,
            source_agent,
            source_session_id,
            is_local,
            tail_lines,
        ) = {
            let view = source.read(cx);
            let tail_count = match scope {
                ReviewScope::Recent => 200,
                ReviewScope::FullSession => 800,
                ReviewScope::None => 0,
            };
            (
                view.host(cx),
                view.spawnable_cwd(),
                view.host_cwd(),
                view.shell_spec(),
                view.agent(),
                view.agent_session().and_then(|s| s.session_id),
                view.remote_context().is_none(),
                if tail_count == 0 {
                    Vec::new()
                } else {
                    view.snapshot_tail_lines(tail_count)
                },
            )
        };

        let origin_label = self
            .full_tab_label(tab, Some(window), cx)
            .unwrap_or_else(|| {
                source_agent
                    .map(|a| a.display_name().to_string())
                    .unwrap_or_else(|| t(L10nKey::WindowUntitled).to_string())
            });

        self.review_seq = self.review_seq.wrapping_add(1);
        let seq = self.review_seq;
        let now_secs = unix_secs_now();
        let rel_context_path =
            review_context_relative_path(source_agent, target_agent, now_secs, seq);
        let base_dir = host_cwd
            .clone()
            .or_else(|| spawn_cwd.clone())
            .unwrap_or_else(|| PathBuf::from("."));
        let full_context_path = base_dir.join(&rel_context_path);
        let rel_display = rel_context_path.to_string_lossy().into_owned();

        let Some(host) = host else {
            window.push_notification(t(L10nKey::RelayUnavailable), cx);
            return;
        };
        let source_view = source.read(cx);
        let binding = ReviewBinding {
            host_id: source_view.host_id().0,
            source_pane: source_view.pane_id,
            source_session: source_session_id.clone(),
            source_cwd: host_cwd.clone(),
            review_pane: None,
        };

        let doc_path_for_task = full_context_path.clone();
        let origin_for_task = origin_label.clone();
        let focus_for_task = focus.clone();
        let cwd_for_task = host_cwd.clone();

        let task =
            (scope != ReviewScope::None).then(|| self.task_source(source_tab_id, source_view));
        let preview = custom.is_some();
        let (git_scope, git_input) = custom
            .as_ref()
            .map(|p| (p.git_scope, p.git_input.read(cx).value().to_string()))
            .unwrap_or_default();
        cx.notify();
        HostOps::run_in(
            host.clone(),
            window,
            cx,
            move |h| {
                let mut session_ctx = None;
                if scope != ReviewScope::None
                    && is_local
                    && let (Some(agent), Some(sid), Some(roots)) =
                        (source_agent, source_session_id.as_deref(), Roots::local())
                {
                    session_ctx = extract_session_context(
                        &roots,
                        &SessionKey {
                            agent,
                            id: sid.to_string(),
                        },
                        scope == ReviewScope::FullSession,
                    )
                    .map(|snap| snap.to_markdown());
                }
                let native = session_ctx.is_some();
                if session_ctx.is_none() && scope != ReviewScope::None {
                    let max_lines = match scope {
                        ReviewScope::Recent => 180,
                        ReviewScope::FullSession => 600,
                        ReviewScope::None => 0,
                    };
                    session_ctx = extract_terminal_context_lines(&tail_lines, max_lines);
                }

                let source = if native {
                    L10nKey::RelayTranscript
                } else if session_ctx.is_some() {
                    L10nKey::RelayTerminal
                } else {
                    L10nKey::RelayNoContext
                };
                let (shared, unavailable) = task.map(|t| t.render(h, None)).unwrap_or_default();
                let inherited = !shared.is_empty();
                if inherited {
                    session_ctx = Some(format!(
                        "### 共享任务上下文（仅作背景，以本次审查范围为准）\n\n{shared}{}",
                        session_ctx.unwrap_or_default()
                    ));
                }
                let snapshot = cwd_for_task
                    .as_deref()
                    .and_then(|cwd| collect_review_git(h, cwd, git_scope, &git_input).ok());
                let git_available = snapshot.is_some();
                let git = match snapshot {
                    Some(git) => git,
                    None if git_scope == GitScope::Working => ReviewGit {
                        target: "Git 数据不可用".into(),
                        ..Default::default()
                    },
                    None => return None,
                };
                let untracked = git.status.lines().filter(|l| l.starts_with("?? ")).count();
                let bytes = git.diff.trim().len();
                let markdown = build_review_context_markdown(&ReviewContextDocInput {
                    source_agent,
                    reviewer_agent: target_agent,
                    source_label: if scope == ReviewScope::None {
                        ""
                    } else {
                        &origin_for_task
                    },
                    cwd: cwd_for_task.as_deref(),
                    scope,
                    focus: focus_for_task.as_deref(),
                    session_context_markdown: session_ctx.as_deref(),
                    git_status: Some(&git.status),
                    git_diff_stat: Some(&git.stat),
                    git_diff: Some(&git.diff),
                    git_target: &git.target,
                    unix_secs: now_secs,
                });
                Some((
                    markdown,
                    source,
                    untracked,
                    bytes,
                    git_available,
                    inherited,
                    unavailable,
                ))
            },
            move |app, result, window, cx| {
                let Some((
                    markdown,
                    source,
                    untracked,
                    bytes,
                    git_available,
                    inherited,
                    unavailable,
                )) = result
                else {
                    window.push_notification(t(L10nKey::ReviewInvalidGit), cx);
                    if let Some(prompt) = custom
                        && app.review_prompt.is_none()
                        && app.relay_preview.is_none()
                        && app.review_seq == seq
                    {
                        prompt
                            .git_input
                            .update(cx, |input, cx| input.focus(window, cx));
                        app.review_prompt = Some(prompt);
                        cx.notify();
                    }
                    return;
                };
                let launch = Box::new(
                    move |app: &mut Tty7App, window: &mut Window, cx: &mut Context<Tty7App>| {
                        app.finish_review_launch(
                            seq,
                            binding,
                            source_tab_id,
                            source_agent,
                            target_agent,
                            origin_label,
                            scope,
                            focus,
                            spawn_cwd,
                            shell,
                            full_context_path,
                            rel_display,
                            now_secs,
                            window,
                            cx,
                        );
                    },
                );
                let mut summary = format!(
                    "{} · {} · Diff {} B",
                    target_agent.display_name(),
                    t(source),
                    bytes
                );
                if inherited {
                    summary.push_str(&format!(" · {}", t(L10nKey::RelayTaskIncluded)));
                }
                if unavailable {
                    summary.push_str(&format!(" · {}", t(L10nKey::RelayTaskUnavailable)));
                }
                if !git_available {
                    summary.push_str(&format!(" · {}", t(L10nKey::RelayNoGit)));
                }
                if bytes > MAX_REVIEW_DIFF_BYTES {
                    summary.push_str(&format!(" · {}", t(L10nKey::ReviewDiffCut)));
                }
                if untracked > 0 {
                    summary.push_str(&format!(" · {untracked} {}", t(L10nKey::RelayUntracked)));
                }
                let input = crate::ui::relay_preview::preview_input(markdown, window, cx);
                let draft = crate::ui::relay_preview::RelayPreview {
                    host,
                    path: doc_path_for_task,
                    summary,
                    launch,
                    handoff: None,
                    input,
                };
                if !preview && !unavailable {
                    let content = draft.input.read(cx).value().to_string();
                    app.write_relay(draft, content, window, cx);
                    return;
                }
                app.show_relay_preview(draft, window, cx);
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_review_launch(
        &mut self,
        seq: u64,
        mut binding: ReviewBinding,
        source_tab_id: TabId,
        source_agent: Option<CLIAgent>,
        target_agent: CLIAgent,
        origin_label: String,
        scope: ReviewScope,
        focus: Option<String>,
        cwd: Option<PathBuf>,
        shell: Option<crate::daemon::protocol::ShellSpec>,
        full_context_path: PathBuf,
        rel_context_display: String,
        created_at: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source_index) = self
            .tabs
            .iter()
            .position(|t| t.tree_id.get() == source_tab_id)
        else {
            cx.notify();
            return;
        };

        let source_group = self.tabs[source_index].group.get();
        let spawn_group = self.spawn_group(cwd.as_deref(), cx);

        let new_slot = match new_terminal(
            self.window_workspace(cx),
            Some(self.workspace),
            self.font_size,
            cwd,
            None,
            shell,
            window,
            cx,
        ) {
            Ok(slot) => slot,
            Err(e) => {
                log::error!("review spawn failed: {e}");
                window.push_notification(
                    crate::ui::host_ops::failure(
                        t_fmt(L10nKey::AppOpenTerminalFailed, &[("error", &e.to_string())]),
                        &e,
                    ),
                    cx,
                );
                cx.notify();
                return;
            }
        };

        let id = format!("review-{created_at}-{seq}");
        let guide = relay_prompt(&build_review_guide_prompt(&rel_context_display, None), &id);
        crate::ui::handoff_prompt::launch_relay(&new_slot, target_agent, guide, window, cx);
        let review_pane = new_slot.terminal().cloned();
        let before_lines = review_pane
            .as_ref()
            .map(|p| p.read(cx).snapshot_tail_lines(200))
            .unwrap_or_default();

        self.remember_active_pane(window, cx);
        self.maximized = None;
        let new_tab = Tab::new(Pane::leaf(new_slot));
        let new_tab_id = new_tab.tree_id.get();
        if source_group.is_some() {
            new_tab.group.set(source_group);
        } else {
            spawn_group.seat(&new_tab);
        }

        // Insert right below the source tab and any existing contiguous review children of it.
        let mut insert_at = source_index + 1;
        while insert_at < self.tabs.len() {
            let tid = self.tabs[insert_at].tree_id.get();
            if self
                .review_link_for_tab(tid)
                .is_some_and(|l| l.source_tab_id == source_tab_id)
            {
                insert_at += 1;
            } else {
                break;
            }
        }
        self.tabs.insert(insert_at, new_tab);
        self.active = insert_at;
        self.sidebar_reveal.set(Some(new_tab_id));

        binding.review_pane = review_pane.as_ref().map(|p| p.read(cx).pane_id);
        self.review_links.push(ReviewLink {
            id,
            binding: Some(binding),
            source_tab_id,
            review_tab_id: new_tab_id,
            source_agent,
            reviewer_agent: target_agent,
            source_label: compact_label(&origin_label, 48),
            scope,
            focus,
            context_path: full_context_path.clone(),
            plan_path: None,
            progress: Default::default(),
            created_at,
        });

        self.focus_active(window, cx);
        self.save_session(cx);
        cx.notify();

        if let Some(review_pane) = review_pane {
            self.start_review_plan_watcher(new_tab_id, review_pane, before_lines, window, cx);
        }
    }

    pub(super) fn start_review_plan_watcher(
        &mut self,
        review_tab_id: TabId,
        review_pane: Entity<TerminalView>,
        before_lines: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(link) = self.review_link_for_tab(review_tab_id) else {
            return;
        };
        let round = link.progress.round;
        let baseline = if link.progress.checking {
            review_pane.read(cx).agent_session().map_or(0, |s| s.turns)
        } else {
            0
        };
        self.pending_review_plans.insert(
            review_tab_id,
            PendingReviewPlan {
                review_pane,
                before_lines: before_lines.clone(),
                capturing: false,
                started_at: std::time::Instant::now(),
                captured_turns: baseline,
                last_quiet_capture_lines: Vec::new(),
            },
        );

        enum WatcherTick {
            Wait,
            Capture,
            Closed,
        }

        cx.spawn_in(window, async move |this, cx| {
            let mut last_lines = before_lines;
            let mut saw_output = false;
            let mut quiet_ticks = 0u32;

            loop {
                cx.background_executor().timer(REVIEW_POLL_INTERVAL).await;

                let state = this.update(cx, |app, cx| {
                    if !app.tabs.iter().any(|t| t.tree_id.get() == review_tab_id) {
                        return Some(WatcherTick::Closed);
                    }
                    let Some(link) = app.review_link_for_tab(review_tab_id) else {
                        return Some(WatcherTick::Closed);
                    };
                    if link.progress.round != round {
                        return None;
                    }
                    if link.plan_path.is_some() && !link.progress.checking {
                        return Some(WatcherTick::Closed);
                    }
                    let reviewer_agent = link.reviewer_agent;
                    let pending = app.pending_review_plans.get(&review_tab_id)?;
                    if pending.capturing {
                        return Some(WatcherTick::Wait);
                    }
                    let view = pending.review_pane.read(cx);
                    let session = view.agent_session();
                    let has_rich = session.as_ref().is_some_and(|s| s.rich);
                    let status = session.as_ref().map(|s| s.status);
                    if has_rich {
                        quiet_ticks = 0;
                        let hook_done = session.as_ref().is_some_and(|s| {
                            s.turns > pending.captured_turns
                                && s.status == AgentStatus::Done
                                && !s.inferred
                        });
                        return Some(if hook_done {
                            WatcherTick::Capture
                        } else {
                            WatcherTick::Wait
                        });
                    }
                    let now_lines = view.snapshot_tail_lines(1500);
                    if now_lines != last_lines {
                        last_lines = now_lines;
                        saw_output = true;
                        quiet_ticks = 0;
                        return Some(WatcherTick::Wait);
                    }
                    if relay_busy(status) {
                        saw_output = true;
                        quiet_ticks = 0;
                        return Some(WatcherTick::Wait);
                    }
                    let elapsed = pending.started_at.elapsed();
                    let supports_hooks =
                        crate::core::agent_hooks::HookAgent::of_detected(reviewer_agent).is_some();
                    if supports_hooks && elapsed < REVIEW_HOOK_GRACE {
                        quiet_ticks = 0;
                        return Some(WatcherTick::Wait);
                    }
                    if saw_output {
                        quiet_ticks += 1;
                        if should_trigger_quiet_review_capture(
                            reviewer_agent,
                            has_rich,
                            status,
                            elapsed,
                            quiet_ticks,
                            &pending.before_lines,
                            &now_lines,
                            &pending.last_quiet_capture_lines,
                        ) {
                            return Some(WatcherTick::Capture);
                        }
                    }
                    Some(WatcherTick::Wait)
                });

                match state {
                    Ok(Some(WatcherTick::Capture)) => {
                        cx.background_executor().timer(REVIEW_SETTLE_DELAY).await;
                        let _ = this.update_in(cx, |app, window, cx| {
                            if app
                                .review_link_for_tab(review_tab_id)
                                .is_some_and(|link| link.progress.round == round)
                                && app
                                    .pending_review_plans
                                    .get(&review_tab_id)
                                    .is_some_and(|p| !p.capturing)
                            {
                                app.capture_review_plan(review_tab_id, None, window, cx);
                            }
                        });
                        quiet_ticks = 0;
                    }
                    Ok(Some(WatcherTick::Wait)) => continue,
                    Ok(Some(WatcherTick::Closed)) => {
                        let _ = this.update(cx, |app, _| {
                            if app
                                .review_link_for_tab(review_tab_id)
                                .is_none_or(|link| link.progress.round == round)
                            {
                                app.pending_review_plans.remove(&review_tab_id);
                            }
                        });
                        break;
                    }
                    Ok(None) | Err(_) => break,
                }
            }
        })
        .detach();
    }

    pub(super) fn refresh_review_issues(
        &mut self,
        id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capture_review_plan(id, Some(ReviewPlanAction::Issues), window, cx);
    }

    fn capture_review_plan(
        &mut self,
        review_tab_id: TabId,
        after_action: Option<ReviewPlanAction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(link) = self.review_link_for_tab(review_tab_id).cloned() else {
            return;
        };
        if let (Some(path), Some(ReviewPlanAction::OpenDoc)) = (&link.plan_path, after_action) {
            self.open_review_doc(path.clone(), window, cx);
            return;
        }
        if link.plan_path.is_some() && !link.progress.checking {
            if after_action.is_some() {
                self.show_review_issues(review_tab_id, window, cx);
            }
            return;
        }
        let Some(review_view) = self.bound_reviewer(&link, cx) else {
            if after_action.is_some() {
                window.push_notification(t(L10nKey::RelayChanged), cx);
            }
            return;
        };
        let before_lines = self
            .pending_review_plans
            .get(&review_tab_id)
            .map(|p| p.before_lines.clone())
            .unwrap_or_default();

        let (host, session_id, current_turns, is_working, is_local, after_lines) = {
            let view = review_view.read(cx);
            let session = view.agent_session();
            (
                view.host(cx),
                session.as_ref().and_then(|s| s.session_id.clone()),
                session.as_ref().map_or(0, |s| s.turns),
                relay_busy(session.as_ref().map(|s| s.status)),
                view.remote_context().is_none(),
                view.snapshot_tail_lines(1500),
            )
        };

        if is_working {
            if after_action.is_some() {
                window.push_notification(t(L10nKey::RelayBusy), cx);
            }
            return;
        }
        if self
            .pending_review_plans
            .get(&review_tab_id)
            .is_some_and(|p| p.capturing)
        {
            if after_action.is_some() {
                window.push_notification(t(L10nKey::ReviewPlanEmpty), cx);
            }
            return;
        }
        let mut plan_body = None;
        if is_local && let (Some(sid), Some(roots)) = (session_id.as_deref(), Roots::local()) {
            plan_body = latest_assistant_reply(
                &roots,
                &SessionKey {
                    agent: link.reviewer_agent,
                    id: sid.to_string(),
                },
            );
        }
        let tag = link.result_tag();
        let Some(plan_body) = plan_body
            .as_deref()
            .and_then(|body| relay_result(body, &tag))
            .map(str::to_owned)
            .or_else(|| {
                extract_review_plan_from_terminal_diff(&before_lines, &after_lines)
                    .and_then(|text| relay_result(&text, &tag).map(str::to_owned))
            })
        else {
            if let Some(pending) = self.pending_review_plans.get_mut(&review_tab_id) {
                pending.captured_turns = current_turns;
                pending.last_quiet_capture_lines = after_lines;
            }
            if after_action.is_some() {
                window.push_notification(t(L10nKey::ReviewPlanEmpty), cx);
            }
            return;
        };
        let recheck = link.progress.checking;
        let mut progress = link.progress.clone();
        let mut plan_path = review_plan_relative_path(&link.context_path);
        if recheck {
            if !progress.apply_recheck(&plan_body) {
                if let Some(pending) = self.pending_review_plans.get_mut(&review_tab_id) {
                    pending.captured_turns = current_turns;
                    pending.last_quiet_capture_lines = after_lines;
                }
                window.push_notification(t(L10nKey::ReviewInvalidResult), cx);
                return;
            }
            plan_path.set_extension(format!("check-{}.md", progress.round));
            progress.latest_report = Some(plan_path.clone());
        } else {
            progress = crate::core::review::ReviewProgress::from_report(&plan_body, session_id);
        }
        if let Some(pending) = self.pending_review_plans.get_mut(&review_tab_id) {
            pending.capturing = true;
        }
        let plan_markdown = if recheck {
            format!("# 复审 #{}\n\n{}\n", progress.round, plan_body)
        } else {
            build_review_plan_markdown(
                &link.source_label,
                link.reviewer_agent,
                &plan_body,
                unix_secs_now(),
            )
        };

        let Some(host) = host else {
            if let Some(pending) = self.pending_review_plans.get_mut(&review_tab_id) {
                pending.capturing = false;
            }
            window.push_notification(t(L10nKey::RelayUnavailable), cx);
            return;
        };

        let path_for_task = plan_path.clone();
        let quiet_snapshot = after_lines;
        HostOps::run_in(
            host,
            window,
            cx,
            move |h| {
                if let Some(parent) = path_for_task.parent() {
                    h.create_dir(parent, true).map_err(|e| e.to_string())?;
                }
                h.write_file(&path_for_task, plan_markdown.as_bytes())
                    .map_err(|e| e.to_string())?;
                Ok::<_, String>(path_for_task)
            },
            move |app, result, window, cx| {
                if app
                    .review_link_for_tab(review_tab_id)
                    .is_none_or(|l| l.result_tag() != tag)
                {
                    return;
                }
                if !app.tabs.iter().any(|t| t.tree_id.get() == review_tab_id) {
                    app.pending_review_plans.remove(&review_tab_id);
                    return;
                } else if let Some(pending) = app.pending_review_plans.get_mut(&review_tab_id) {
                    pending.capturing = false;
                    pending.captured_turns = pending.captured_turns.max(current_turns);
                    pending.last_quiet_capture_lines = quiet_snapshot;
                }
                match result {
                    Ok(written_path) => {
                        if let Some(l) = app.review_link_for_tab_mut(review_tab_id) {
                            if !recheck {
                                l.plan_path = Some(written_path.clone());
                            }
                            l.progress = progress;
                        }
                        app.save_session(cx);
                        cx.notify();
                        match after_action {
                            Some(ReviewPlanAction::OpenDoc) => {
                                app.open_review_doc(written_path, window, cx);
                            }
                            Some(ReviewPlanAction::Issues) => {
                                app.show_review_issues(review_tab_id, window, cx)
                            }
                            None if recheck => {
                                window.push_notification(t(L10nKey::ReviewResultReady), cx);
                            }
                            None => {}
                        }
                    }
                    Err(err) => {
                        log::warn!("review plan write failed: {err}");
                        window.push_notification(
                            t_fmt(L10nKey::ReviewDocMissing, &[("path", &err)]),
                            cx,
                        );
                    }
                }
            },
        );
    }

    pub(crate) fn jump_to_review_parent(
        &mut self,
        review_tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(link) = self.review_link_for_tab(review_tab_id) else {
            return;
        };
        let parent_id = link.source_tab_id;
        if let Some(idx) = self.tabs.iter().position(|t| t.tree_id.get() == parent_id) {
            self.activate(idx, window, cx);
        } else {
            window.push_notification(t(L10nKey::ReviewParentClosed), cx);
        }
    }

    pub(crate) fn open_review_doc(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host): Option<SharedHost> = self.active_host(cx) else {
            return;
        };
        if host.id().is_local() && !path.exists() {
            window.push_notification(
                t_fmt(
                    L10nKey::ReviewDocMissing,
                    &[("path", &path.display().to_string())],
                ),
                cx,
            );
            return;
        }
        self.editor_open_on_host(host, &path, window, cx);
    }

    pub(crate) fn open_or_capture_review_plan(
        &mut self,
        review_tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.review_link_for_tab(review_tab_id).is_none() {
            return;
        }
        self.capture_review_plan(review_tab_id, Some(ReviewPlanAction::OpenDoc), window, cx);
    }

    pub(super) fn bound_parent(
        &self,
        link: &ReviewLink,
        cx: &App,
    ) -> Result<(usize, Entity<TerminalView>), L10nKey> {
        let parent_idx = self
            .tabs
            .iter()
            .position(|t| t.tree_id.get() == link.source_tab_id)
            .ok_or(L10nKey::ReviewParentClosed)?;
        let binding = link.binding.as_ref().ok_or(L10nKey::RelayChanged)?;
        let parent = self.tabs[parent_idx]
            .pane
            .terminals()
            .into_iter()
            .find(|pane| {
                let view = pane.read(cx);
                let session = view.agent_session();
                view.agent().is_some()
                    && view.agent() == link.source_agent
                    && binding.matches_source(
                        view.host_id().0,
                        view.pane_id,
                        view.host_cwd().as_deref(),
                        session.as_ref().and_then(|s| s.session_id.as_deref()),
                    )
            });
        let parent = parent.ok_or(L10nKey::RelayChanged)?;
        if relay_busy(parent.read(cx).agent_session().map(|s| s.status)) {
            return Err(L10nKey::RelayBusy);
        }
        Ok((parent_idx, parent))
    }

    pub(super) fn deliver_review_plan_to_parent(
        &mut self,
        id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(link) = self.review_link_for_tab(id) else {
            return;
        };
        let Some(path) = link.plan_path.as_ref() else {
            return;
        };
        let Some(reviewer) = self.bound_reviewer(link, cx) else {
            window.push_notification(t(L10nKey::RelayChanged), cx);
            return;
        };
        if link.progress.checking || relay_busy(reviewer.read(cx).agent_session().map(|s| s.status))
        {
            window.push_notification(t(L10nKey::RelayBusy), cx);
            return;
        }
        let (parent_idx, parent) = match self.bound_parent(link, cx) {
            Ok(pair) => pair,
            Err(key) => {
                window.push_notification(t(key), cx);
                return;
            }
        };
        if parent.read(cx).host_id().is_local() && !path.is_file() {
            window.push_notification(
                t_fmt(
                    L10nKey::ReviewDocMissing,
                    &[("path", &path.display().to_string())],
                ),
                cx,
            );
            return;
        }
        let rel = display_review_rel_path(path);
        let prompt = if link.progress.items.is_empty() && !link.progress.clean {
            build_send_back_fix_prompt(&rel)
        } else if let Some(prompt) = link.progress.fix_prompt(&rel) {
            prompt
        } else {
            return;
        };
        self.review_issues = None;
        self.activate(parent_idx, window, cx);
        window.focus(&parent.read(cx).focus_handle.clone(), cx);
        parent.read(cx).send_agent_prompt(&prompt);
        if let Some(l) = self.review_link_for_tab_mut(id) {
            l.progress.mark_sent();
        }
        self.save_session(cx);
        cx.notify();
        window.push_notification(t(L10nKey::ReviewSentBackNotice), cx);
    }

    pub(crate) fn render_review_prompt_overlay(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let p = self.review_prompt.as_ref()?;
        let muted = cx.theme().muted_foreground;
        let success = cx.theme().success;
        let fg = cx.theme().foreground;
        let rungs = dialog::popover_rungs(cx);

        let origin_sub = t_fmt(L10nKey::ReviewDialogSource, &[("origin", &p.origin_label)]);

        let agent_pills =
            h_flex()
                .flex_wrap()
                .gap(px(8.))
                .children(p.agents.iter().enumerate().map(|(idx, &agent)| {
                    let selected = idx == p.selected;
                    h_flex()
                        .id(("review-agent-pill", idx))
                        .items_center()
                        .gap(px(6.))
                        .h(px(30.))
                        .px(px(10.))
                        .rounded(crate::ui::rounding::ROW_RADIUS)
                        .border_1()
                        .cursor_pointer()
                        .border_color(if selected {
                            success.opacity(0.65)
                        } else {
                            cx.theme().border
                        })
                        .bg(if selected {
                            success.opacity(0.14)
                        } else {
                            dialog::well_fill(cx)
                        })
                        .text_size(rems(TEXT))
                        .font_weight(if selected {
                            gpui::FontWeight::MEDIUM
                        } else {
                            gpui::FontWeight::NORMAL
                        })
                        .text_color(if selected { fg } else { muted })
                        .hover(|s| s.border_color(success.opacity(0.45)))
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(prompt) = this.review_prompt.as_mut() {
                                prompt.selected = idx;
                                cx.notify();
                            }
                        }))
                        .child(render_agent_icon(agent, selected, muted, fg))
                        .child(agent.display_name())
                }));

        let scope_pills = h_flex().flex_wrap().gap(px(8.)).children(
            [
                (ReviewScope::Recent, L10nKey::ReviewDialogScopeRecent),
                (ReviewScope::FullSession, L10nKey::ReviewDialogScopeFull),
                (ReviewScope::None, L10nKey::RelayNoContext),
            ]
            .into_iter()
            .enumerate()
            .map(|(idx, (scope_val, label_key))| {
                let selected = p.scope == scope_val;
                h_flex()
                    .id(("review-scope-pill", idx))
                    .debug_selector(move || format!("review-scope-{idx}"))
                    .items_center()
                    .h(px(30.))
                    .px(px(10.))
                    .rounded(crate::ui::rounding::ROW_RADIUS)
                    .border_1()
                    .cursor_pointer()
                    .border_color(if selected {
                        success.opacity(0.65)
                    } else {
                        cx.theme().border
                    })
                    .bg(if selected {
                        success.opacity(0.14)
                    } else {
                        dialog::well_fill(cx)
                    })
                    .text_size(rems(TEXT))
                    .font_weight(if selected {
                        gpui::FontWeight::MEDIUM
                    } else {
                        gpui::FontWeight::NORMAL
                    })
                    .text_color(if selected { fg } else { muted })
                    .hover(|s| s.border_color(success.opacity(0.45)))
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(prompt) = this.review_prompt.as_mut() {
                            prompt.scope = scope_val;
                            cx.notify();
                        }
                    }))
                    .child(t(label_key))
            }),
        );

        let git_pills = h_flex().flex_wrap().gap(px(6.)).children(
            [
                (GitScope::Working, L10nKey::ReviewWorking),
                (GitScope::Last, L10nKey::ReviewLast),
                (GitScope::Commit, L10nKey::ReviewCommit),
                (GitScope::Range, L10nKey::ReviewRange),
                (GitScope::Branch, L10nKey::ReviewBranch),
                (GitScope::Files, L10nKey::ReviewFiles),
            ]
            .into_iter()
            .enumerate()
            .map(|(i, (scope, key))| {
                let selected = p.git_scope == scope;
                h_flex()
                    .id(("review-git", i))
                    .debug_selector(move || format!("review-git-{i}"))
                    .cursor_pointer()
                    .h(px(28.))
                    .px(px(9.))
                    .rounded(crate::ui::rounding::ROW_RADIUS)
                    .border_1()
                    .border_color(if selected { success } else { cx.theme().border })
                    .bg(if selected {
                        success.opacity(0.14)
                    } else {
                        dialog::well_fill(cx)
                    })
                    .text_size(rems(TEXT))
                    .text_color(if selected { fg } else { muted })
                    .child(t(key))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(p) = this.review_prompt.as_mut()
                            && p.git_scope != scope
                        {
                            p.git_scope = scope;
                            p.git_input.update(cx, |state, cx| {
                                state.set_value("", window, cx);
                                if !matches!(scope, GitScope::Working | GitScope::Last) {
                                    state.focus(window, cx);
                                }
                            });
                            cx.notify();
                        }
                    }))
            }),
        );
        let hint = match p.git_scope {
            GitScope::Working | GitScope::Last => None,
            GitScope::Commit => Some("SHA / HEAD~1"),
            GitScope::Range => Some("base..end"),
            GitScope::Branch => Some("main / origin/main → HEAD"),
            GitScope::Files => Some(t(L10nKey::ReviewFilesHint)),
        };
        let card = dialog::card(
            "review-prompt-card",
            t(L10nKey::ReviewDialogTitle),
            580.,
            cx,
        )
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .max_h(gpui::relative(0.85))
        .max_w(gpui::relative(0.94))
        .child(dialog::header(t(L10nKey::ReviewDialogTitle), cx))
        .child(
            dialog::body()
                .id("review-scroll")
                .overflow_y_scroll()
                .min_h_0()
                .child(
                    div()
                        .truncate()
                        .text_size(rems(META))
                        .text_color(muted)
                        .child(origin_sub),
                )
                .child(
                    v_flex()
                        .gap(px(8.))
                        .child(dialog::label(t(L10nKey::ReviewDialogTargetAgent), cx))
                        .child(agent_pills),
                )
                .child(
                    v_flex()
                        .gap(px(8.))
                        .child(dialog::label(t(L10nKey::ReviewDialogScopeLabel), cx))
                        .child(scope_pills),
                )
                .child(
                    v_flex()
                        .gap(px(6.))
                        .child(dialog::label(t(L10nKey::ReviewGitLabel), cx))
                        .child(git_pills),
                )
                .when_some(hint, |body, hint| {
                    body.child(dialog::labelled(hint, Input::new(&p.git_input), cx))
                })
                .child(dialog::labelled(
                    t(L10nKey::ReviewDialogFocusLabel),
                    Input::new(&p.focus),
                    cx,
                )),
        )
        .child(
            dialog::footer(cx)
                .child(dialog::button(
                    "review-cancel",
                    t(L10nKey::Cancel),
                    Tone::Secondary,
                    true,
                    rungs,
                    cx,
                    cx.listener(|this, _, window, cx| this.cancel_review_prompt(window, cx)),
                ))
                .child(dialog::button(
                    "review-confirm",
                    t(L10nKey::RelayPreviewButton),
                    Tone::Primary,
                    true,
                    rungs,
                    cx,
                    cx.listener(|this, _, window, cx| this.submit_review_prompt(window, cx)),
                )),
        );

        Some(
            div()
                .absolute()
                .inset_0()
                .bg(crate::ui::presets::scrim_fill(cx))
                .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                    if ev.keystroke.key == "escape" {
                        this.cancel_review_prompt(window, cx);
                    }
                }))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _: &gpui::MouseDownEvent, window, cx| {
                        this.cancel_review_prompt(window, cx)
                    }),
                )
                .flex()
                .flex_col()
                .items_center()
                .justify_start()
                .pt(px(crate::ui::switcher::CARD_TOP))
                .child(card)
                .into_any_element(),
        )
    }

    pub(crate) fn render_review_banner(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let active_tab_id = self.tabs.get(self.active)?.tree_id.get();
        let link = self.review_link_for_tab(active_tab_id)?;
        let success = cx.theme().success;
        let muted = cx.theme().muted_foreground;
        let divider = cx.theme().sidebar_border;

        let source_agent_name = link.source_agent.map_or("Agent", |a| a.display_name());
        let source_summary = t_fmt(
            L10nKey::ReviewBannerFrom,
            &[("origin", &link.source_label), ("agent", source_agent_name)],
        );
        let context_path = link.context_path.clone();
        let has_plan = link.plan_path.is_some();
        let guide = (!has_plan && link.binding.is_some()).then(|| {
            relay_prompt(
                &build_review_guide_prompt(&display_review_rel_path(&context_path), None),
                &link.id,
            )
        });

        let bar = h_flex()
            .w_full()
            .h(px(34.))
            .flex_shrink_0()
            .px(px(12.))
            .items_center()
            .justify_between()
            .gap(px(8.))
            .bg(cx.theme().foreground.opacity(0.02))
            .border_b(crate::ui::theme::hairline(window))
            .border_color(divider.opacity(0.65))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(4.))
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(success.opacity(0.45))
                            .bg(success.opacity(0.14))
                            .text_size(px(11.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(success)
                            .child(
                                gpui::svg()
                                    .path("icons/eye.svg")
                                    .flex_shrink_0()
                                    .size(px(11.))
                                    .text_color(success),
                            )
                            .child(t(L10nKey::ReviewBannerBadge)),
                    )
                    .child(
                        div()
                            .id("review-banner-parent")
                            .debug_selector(|| "review-banner-parent".into())
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(muted)
                            .cursor_pointer()
                            .hover(|s| s.text_color(cx.theme().foreground))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.jump_to_review_parent(active_tab_id, window, cx);
                            }))
                            .child(source_summary),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(6.))
                    .when_some(guide, |bar, guide| {
                        bar.child(
                            div()
                                .id("review-copy-guide")
                                .cursor_pointer()
                                .text_size(px(11.))
                                .child(t(L10nKey::RelayCopyGuide))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        guide.clone(),
                                    ))
                                }),
                        )
                    })
                    .child(
                        h_flex()
                            .id("review-banner-context")
                            .debug_selector(|| "review-banner-context".into())
                            .items_center()
                            .gap(px(4.))
                            .px(px(8.))
                            .h(px(22.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(divider)
                            .bg(cx.theme().foreground.opacity(0.04))
                            .text_size(px(11.))
                            .text_color(cx.theme().foreground)
                            .cursor_pointer()
                            .hover(|s| s.bg(cx.theme().foreground.opacity(0.08)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_review_doc(context_path.clone(), window, cx);
                            }))
                            .child(Icon::empty().path("icons/file.svg").size(px(11.)))
                            .child(t(L10nKey::ReviewBannerContextDoc)),
                    )
                    .child(
                        h_flex()
                            .id("review-banner-plan")
                            .debug_selector(|| "review-banner-plan".into())
                            .items_center()
                            .gap(px(4.))
                            .px(px(8.))
                            .h(px(22.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(if has_plan {
                                success.opacity(0.45)
                            } else {
                                divider
                            })
                            .bg(cx.theme().foreground.opacity(0.04))
                            .text_size(px(11.))
                            .text_color(cx.theme().foreground)
                            .cursor_pointer()
                            .hover(|s| s.bg(cx.theme().foreground.opacity(0.08)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_or_capture_review_plan(active_tab_id, window, cx);
                            }))
                            .child(Icon::empty().path("icons/file.svg").size(px(11.)))
                            .child(t(L10nKey::ReviewBannerPlanDoc))
                            .when(has_plan, |btn| {
                                btn.child(
                                    Icon::new(IconName::Check).size(px(11.)).text_color(success),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .id("review-banner-send-back")
                            .debug_selector(|| "review-banner-send-back".into())
                            .items_center()
                            .gap(px(4.))
                            .px(px(8.))
                            .h(px(22.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(success.opacity(0.55))
                            .bg(success.opacity(0.16))
                            .text_size(px(11.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(cx.theme().foreground)
                            .cursor_pointer()
                            .hover(|s| s.bg(success.opacity(0.24)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if has_plan {
                                    this.show_review_issues(active_tab_id, window, cx);
                                } else {
                                    this.refresh_review_issues(active_tab_id, window, cx);
                                }
                            }))
                            .child(Icon::new(IconName::ChevronLeft).size(px(11.)))
                            .child(if link.progress.checking {
                                t(L10nKey::ReviewChecking).to_string()
                            } else {
                                format!(
                                    "{} · {}",
                                    t(L10nKey::ReviewIssues),
                                    link.progress.items.len()
                                )
                            }),
                    ),
            );

        Some(bar.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn review_preview_inherits_only_the_confirmed_task_when_requested(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::core::handoff::{HandoffChain, HandoffNode};
        use crate::core::task_context::TaskReceipt;
        use crate::daemon::protocol::DaemonMsg;
        use std::time::Instant;
        let (app, mut vcx, mut streams) = crate::ui::app::test_window::harness_with_tabs(cx, 2);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("approved.md");
        let doc = "### 原始需求与约束\noriginal-request\n### 验证记录\nunit-check\n## 客观 Git 变更\nold-diff";
        std::fs::write(&path, doc).unwrap();
        DaemonMsg::Agent(Some(CLIAgent::Codex))
            .encode(&mut streams[1])
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !app.update(&mut vcx, |app, cx| {
            app.tabs[1].pane.terminals()[0].read(cx).agent() == Some(CLIAgent::Codex)
        }) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        app.update(&mut vcx, |app, cx| {
            let host = app.tabs[1].pane.terminals()[0].read(cx).host_id().0;
            let nodes = app
                .tabs
                .iter()
                .enumerate()
                .map(|(i, tab)| HandoffNode {
                    tab_id: tab.tree_id.get(),
                    baton_index: i as u32 + 1,
                    label: format!("stage {i}"),
                    agent: Some(CLIAgent::Codex),
                    handed_off: false,
                    goal: None,
                    doc_path: Some(path.clone()),
                    receipt: (i == 1).then(|| TaskReceipt::new(host, Some(2), doc)),
                })
                .collect();
            app.handoff_chains.push(HandoffChain {
                id: "confirmed".into(),
                nodes,
            });
            app.active = 1;
            let id = app.tabs[1].tree_id.get();
            app.handoff_chains[0].nodes[1].agent = Some(CLIAgent::Claude);
            assert!(!app.confirm_handoff(id, cx));
            assert!(app.handoff_chains[0].awaiting_receipt(id));
            cx.notify();
        });
        vcx.run_until_parked();
        let confirm = vcx.debug_bounds("handoff-confirm").unwrap();
        vcx.simulate_click(confirm.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        // Wait for the mismatch notification to dismiss before retrying.
        vcx.executor().advance_clock(Duration::from_secs(6));
        vcx.run_until_parked();
        app.update(&mut vcx, |app, cx| {
            assert!(!app.handoff_chains[0].nodes[0].handed_off);
            app.handoff_chains[0].nodes[1].agent = Some(CLIAgent::Codex);
            cx.notify();
        });
        vcx.run_until_parked();
        let confirm = vcx.debug_bounds("handoff-confirm").unwrap();
        vcx.simulate_click(confirm.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        app.update(&mut vcx, |app, _| {
            assert!(app.handoff_chains[0].nodes[0].handed_off)
        });
        for scope in [ReviewScope::Recent, ReviewScope::None] {
            app.update_in(&mut vcx, |app, window, cx| {
                let pane = app.tabs[1].pane.terminals()[0].clone();
                app.open_review_prompt(1, pane, window, cx);
                app.review_prompt.as_mut().unwrap().scope = scope;
                app.submit_review_prompt(window, cx);
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                vcx.run_until_parked();
                if let Some(text) = app.update(&mut vcx, |app, cx| {
                    app.relay_preview
                        .as_ref()
                        .map(|p| p.input.read(cx).value().to_string())
                }) {
                    assert_eq!(
                        text.contains("original-request"),
                        scope == ReviewScope::Recent
                    );
                    assert_eq!(text.contains("unit-check"), scope == ReviewScope::Recent);
                    assert!(!text.contains("old-diff"));
                    break;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(2));
            }
            let cancel = vcx.debug_bounds("relay-preview-cancel").unwrap();
            vcx.simulate_click(cancel.center(), gpui::Modifiers::none());
            vcx.run_until_parked();
        }
    }

    #[gpui::test]
    fn review_code_and_conversation_scopes_change_independently(cx: &mut gpui::TestAppContext) {
        let (app, mut vcx, _streams) = crate::ui::app::test_window::harness_with_tabs(cx, 1);
        app.update_in(&mut vcx, |app, window, cx| {
            let view = app.tabs[0].pane.terminals()[0].clone();
            app.open_review_prompt(0, view, window, cx);
        });
        for selector in ["review-scope-2", "review-git-3"] {
            vcx.run_until_parked();
            let button = vcx.debug_bounds(selector).unwrap();
            vcx.simulate_click(button.center(), gpui::Modifiers::none());
        }
        vcx.run_until_parked();
        app.update(&mut vcx, |app, _| {
            let prompt = app.review_prompt.as_ref().unwrap();
            assert_eq!(prompt.scope, ReviewScope::None);
            assert_eq!(prompt.git_scope, GitScope::Range);
        });
    }

    #[test]
    fn review_candidates_allow_only_configured_relay_agents_and_keep_allowed_sources() {
        let filtered = crate::ui::handoff_prompt::filter_relay_candidates(
            vec![
                CLIAgent::Gemini,
                CLIAgent::Codex,
                CLIAgent::Qwen,
                CLIAgent::Crush,
                CLIAgent::Cursor,
                CLIAgent::OhMyPi,
                CLIAgent::Pi,
                CLIAgent::OpenCode,
                CLIAgent::Grok,
                CLIAgent::Kimi,
                CLIAgent::Claude,
            ],
            Some(CLIAgent::Qwen),
            false,
        );
        assert_eq!(
            filtered,
            vec![
                CLIAgent::Codex,
                CLIAgent::Pi,
                CLIAgent::OpenCode,
                CLIAgent::Grok,
                CLIAgent::Kimi,
                CLIAgent::Claude,
            ]
        );

        let appended = crate::ui::handoff_prompt::filter_relay_candidates(
            vec![CLIAgent::Codex, CLIAgent::Gemini, CLIAgent::Cursor],
            Some(CLIAgent::Pi),
            false,
        );
        assert_eq!(appended, vec![CLIAgent::Codex, CLIAgent::Pi]);
        assert_eq!(default_reviewer_index(&appended, Some(CLIAgent::Pi)), 0);

        let appended_grok = crate::ui::handoff_prompt::filter_relay_candidates(
            vec![CLIAgent::Grok, CLIAgent::Codex],
            Some(CLIAgent::Grok),
            false,
        );
        assert_eq!(appended_grok, vec![CLIAgent::Grok, CLIAgent::Codex]);
        assert_eq!(
            default_reviewer_index(&appended_grok, Some(CLIAgent::Grok)),
            1
        );

        let appended_kimi = crate::ui::handoff_prompt::filter_relay_candidates(
            vec![CLIAgent::Codex],
            Some(CLIAgent::Kimi),
            false,
        );
        assert_eq!(appended_kimi, vec![CLIAgent::Codex, CLIAgent::Kimi]);
        assert_eq!(
            default_reviewer_index(&appended_kimi, Some(CLIAgent::Kimi)),
            0
        );

        let fallback = crate::ui::handoff_prompt::filter_relay_candidates(
            vec![CLIAgent::Gemini, CLIAgent::OhMyPi, CLIAgent::Cursor],
            Some(CLIAgent::OhMyPi),
            false,
        );
        assert_eq!(
            fallback,
            crate::ui::handoff_prompt::ALLOWED_RELAY_AGENTS.to_vec()
        );
    }

    #[test]
    fn quiet_capture_gate_suppresses_working_grace_and_duplicate_snapshots() {
        let before = vec!["Claude Code".into()];
        let chrome_or_guide_only = vec![
            "Claude Code".into(),
            "> 请先读取独立审查上下文文件 `.tmp/reviews/a-context.md`".into(),
            "────────────────".into(),
            "❯".into(),
        ];
        let with_reply = vec![
            "Claude Code".into(),
            "> 请先读取独立审查上下文文件 `.tmp/reviews/a-context.md`".into(),
            "### 总体裁决：通过".into(),
            "未发现阻断问题。".into(),
        ];

        assert!(!should_trigger_quiet_review_capture(
            CLIAgent::Claude,
            true,
            Some(AgentStatus::Done),
            Duration::from_secs(30),
            REVIEW_QUIET_TICKS,
            &before,
            &with_reply,
            &[],
        ));

        assert!(!should_trigger_quiet_review_capture(
            CLIAgent::Claude,
            false,
            Some(AgentStatus::Working),
            Duration::from_secs(30),
            REVIEW_QUIET_TICKS,
            &before,
            &with_reply,
            &[],
        ));

        assert!(!should_trigger_quiet_review_capture(
            CLIAgent::Claude,
            false,
            None,
            Duration::from_secs(5),
            REVIEW_QUIET_TICKS,
            &before,
            &with_reply,
            &[],
        ));

        assert!(!should_trigger_quiet_review_capture(
            CLIAgent::Claude,
            false,
            Some(AgentStatus::Idle),
            Duration::from_secs(20),
            REVIEW_QUIET_TICKS,
            &before,
            &chrome_or_guide_only,
            &[],
        ));

        assert!(should_trigger_quiet_review_capture(
            CLIAgent::Claude,
            false,
            Some(AgentStatus::Idle),
            Duration::from_secs(20),
            REVIEW_QUIET_TICKS,
            &before,
            &with_reply,
            &[],
        ));

        assert!(!should_trigger_quiet_review_capture(
            CLIAgent::Claude,
            false,
            Some(AgentStatus::Idle),
            Duration::from_secs(20),
            REVIEW_QUIET_TICKS,
            &before,
            &with_reply,
            &with_reply,
        ));
    }
}
