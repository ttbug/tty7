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
use crate::core::config::Config;
use crate::core::handoff::compact_label;
use crate::core::machine::TabId;
use crate::core::review::{
    ReviewContextDocInput, ReviewLink, ReviewScope, build_review_context_markdown,
    build_review_guide_prompt, build_review_plan_markdown, build_send_back_fix_prompt,
    extract_review_plan_from_terminal_diff, extract_terminal_context_lines,
    review_context_relative_path, review_plan_relative_path,
};
use crate::core::worktree::setup;
use crate::terminal::view::TerminalView;
use crate::ui::app::{Tab, Tty7App, new_terminal};
use crate::ui::dialog::{self, Tone};
use crate::ui::host_ops::{HostOps, SharedHost};
use crate::ui::i18n::{L10nKey, t, t_fmt};
use crate::ui::pane::{Pane, PaneSlot};
use crate::ui::right_panel::{META, TEXT};

const REVIEW_POLL_INTERVAL: Duration = Duration::from_millis(250);
const REVIEW_SETTLE_DELAY: Duration = Duration::from_millis(800);
const REVIEW_QUIET_TICKS: u32 = 32; // ~8.0s of quiet output for unhooked agents
const REVIEW_HOOK_GRACE: Duration = Duration::from_secs(15);
const REVIEW_GUIDE_WAIT: Duration = Duration::from_secs(12);
const REVIEW_GUIDE_SETTLE: Duration = Duration::from_millis(1200);

pub(crate) struct ReviewPrompt {
    source_tab_id: TabId,
    source_pane: Entity<TerminalView>,
    origin_label: String,
    agents: Vec<CLIAgent>,
    selected: usize,
    scope: ReviewScope,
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
    if has_rich || status == Some(AgentStatus::Working) {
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
    SendBackToParent,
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
            prompt.source_pane,
            target_agent,
            scope,
            focus,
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
            };
            (
                view.host(cx),
                view.spawnable_cwd(),
                view.host_cwd(),
                view.shell_spec(),
                view.agent(),
                view.agent_session().and_then(|s| s.session_id),
                view.remote_context().is_none(),
                view.snapshot_tail_lines(tail_count),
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
            self.finish_review_launch(
                seq,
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
            return;
        };

        let doc_path_for_task = full_context_path.clone();
        let origin_for_task = origin_label.clone();
        let focus_for_task = focus.clone();
        let cwd_for_task = host_cwd.clone();

        HostOps::run_in(
            host,
            window,
            cx,
            move |h| {
                let mut session_ctx = None;
                if is_local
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
                if session_ctx.is_none() {
                    let max_lines = match scope {
                        ReviewScope::Recent => 180,
                        ReviewScope::FullSession => 600,
                    };
                    session_ctx = extract_terminal_context_lines(&tail_lines, max_lines);
                }

                let run_git = |cwd: &Path, args: &[&str]| {
                    h.git(cwd, args)
                        .ok()
                        .filter(|o| o.success())
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                        .filter(|s| !s.trim().is_empty())
                };
                let (git_status, git_diff_stat, git_diff, git_recent_log) =
                    match cwd_for_task.as_deref() {
                        Some(cwd) => {
                            let status = run_git(cwd, &["status", "--short"]);
                            let stat = run_git(cwd, &["diff", "--stat"]);
                            let diff = run_git(cwd, &["diff", "HEAD"]).or_else(|| {
                                let cached = run_git(cwd, &["diff", "--cached"]);
                                let unstaged = run_git(cwd, &["diff"]);
                                match (cached, unstaged) {
                                    (Some(a), Some(b)) => Some(format!("{a}\n{b}")),
                                    (Some(a), None) => Some(a),
                                    (None, Some(b)) => Some(b),
                                    (None, None) => None,
                                }
                            });
                            let log = if scope == ReviewScope::FullSession {
                                run_git(cwd, &["log", "--oneline", "-n", "10"])
                            } else if diff.is_none() {
                                run_git(cwd, &["log", "-n", "3", "--stat"])
                            } else {
                                None
                            };
                            (status, stat, diff, log)
                        }
                        None => (None, None, None, None),
                    };

                let markdown = build_review_context_markdown(&ReviewContextDocInput {
                    source_agent,
                    reviewer_agent: target_agent,
                    source_label: &origin_for_task,
                    cwd: cwd_for_task.as_deref(),
                    scope,
                    focus: focus_for_task.as_deref(),
                    session_context_markdown: session_ctx.as_deref(),
                    git_status: git_status.as_deref(),
                    git_diff_stat: git_diff_stat.as_deref(),
                    git_diff: git_diff.as_deref(),
                    git_recent_log: git_recent_log.as_deref(),
                    unix_secs: now_secs,
                });
                if let Some(parent) = doc_path_for_task.parent() {
                    h.create_dir(parent, true).map_err(|e| e.to_string())?;
                }
                h.write_file(&doc_path_for_task, markdown.as_bytes())
                    .map_err(|e| e.to_string())?;
                Ok::<_, String>(doc_path_for_task)
            },
            move |app, result, window, cx| {
                if let Err(err) = result {
                    log::warn!("review context write failed: {err}");
                    window
                        .push_notification(t_fmt(L10nKey::ReviewDocMissing, &[("path", &err)]), cx);
                }
                app.finish_review_launch(
                    seq,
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
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_review_launch(
        &mut self,
        seq: u64,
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

        let guide = build_review_guide_prompt(&rel_context_display, focus.as_deref());
        let overrides = &cx.global::<Config>().agent_launch;
        if target_agent.prompt_args(&guide).is_some() {
            let cmd = setup::agent_line(target_agent, &guide, overrides);
            crate::ui::agent_launch::run_when_ready(&new_slot, cmd, cx);
        } else {
            let cmd = target_agent.launch_command(overrides);
            crate::ui::agent_launch::run_when_ready(&new_slot, cmd, cx);
            if let PaneSlot::Ready(view) = &new_slot {
                let view = view.downgrade();
                let guide = guide.clone();
                cx.spawn(async move |_, cx| {
                    let deadline = std::time::Instant::now() + REVIEW_GUIDE_WAIT;
                    loop {
                        let ready = view
                            .read_with(cx, |v, _| v.agent() == Some(target_agent))
                            .unwrap_or(false);
                        if ready {
                            cx.background_executor().timer(REVIEW_GUIDE_SETTLE).await;
                            let _ = view.read_with(cx, |v, _| v.send_agent_prompt(&guide));
                            break;
                        }
                        if std::time::Instant::now() >= deadline {
                            break;
                        }
                        cx.background_executor().timer(REVIEW_POLL_INTERVAL).await;
                    }
                })
                .detach();
            }
        }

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

        self.review_links.push(ReviewLink {
            id: format!("review-{created_at}-{seq}"),
            source_tab_id,
            review_tab_id: new_tab_id,
            source_agent,
            reviewer_agent: target_agent,
            source_label: compact_label(&origin_label, 48),
            scope,
            focus,
            context_path: full_context_path.clone(),
            plan_path: None,
            created_at,
        });

        self.focus_active(window, cx);
        self.save_session(cx);
        cx.notify();

        if let Some(review_pane) = review_pane {
            self.start_review_plan_watcher(new_tab_id, review_pane, before_lines, window, cx);
        }
    }

    fn start_review_plan_watcher(
        &mut self,
        review_tab_id: TabId,
        review_pane: Entity<TerminalView>,
        before_lines: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_review_plans.insert(
            review_tab_id,
            PendingReviewPlan {
                review_pane,
                before_lines: before_lines.clone(),
                capturing: false,
                started_at: std::time::Instant::now(),
                captured_turns: 0,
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
                    if status == Some(AgentStatus::Working) {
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
                            app.pending_review_plans.remove(&review_tab_id);
                        });
                        break;
                    }
                    Ok(None) | Err(_) => break,
                }
            }
        })
        .detach();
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
        if let Some(pending) = self.pending_review_plans.get_mut(&review_tab_id) {
            if pending.capturing && after_action.is_none() {
                return;
            }
            pending.capturing = true;
        }
        let before_lines = self
            .pending_review_plans
            .get(&review_tab_id)
            .map(|p| p.before_lines.clone())
            .unwrap_or_default();

        let review_view = self
            .tabs
            .iter()
            .find(|t| t.tree_id.get() == review_tab_id)
            .and_then(|t| t.pane.focused_or_first(window, cx));

        let Some(review_view) = review_view else {
            self.pending_review_plans.remove(&review_tab_id);
            return;
        };

        let (host, session_id, current_turns, is_working, is_local, after_lines) = {
            let view = review_view.read(cx);
            let session = view.agent_session();
            (
                view.host(cx),
                session.as_ref().and_then(|s| s.session_id.clone()),
                session.as_ref().map_or(0, |s| s.turns),
                session
                    .as_ref()
                    .is_some_and(|s| s.status == AgentStatus::Working),
                view.remote_context().is_none(),
                view.snapshot_tail_lines(1500),
            )
        };

        if after_action.is_none() && is_working {
            if let Some(pending) = self.pending_review_plans.get_mut(&review_tab_id) {
                pending.capturing = false;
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
        if plan_body.is_none() {
            plan_body = extract_review_plan_from_terminal_diff(&before_lines, &after_lines);
        }

        let Some(plan_body) = plan_body.filter(|s| !s.trim().is_empty()) else {
            if let Some(pending) = self.pending_review_plans.get_mut(&review_tab_id) {
                pending.capturing = false;
            }
            if let Some(action) = after_action {
                if let Some(existing_path) = link.plan_path.filter(|p| !is_local || p.exists()) {
                    match action {
                        ReviewPlanAction::OpenDoc => {
                            self.open_review_doc(existing_path, window, cx);
                        }
                        ReviewPlanAction::SendBackToParent => {
                            self.deliver_review_plan_to_parent(
                                review_tab_id,
                                existing_path,
                                window,
                                cx,
                            );
                        }
                    }
                } else {
                    window.push_notification(t(L10nKey::ReviewPlanEmpty), cx);
                }
            }
            return;
        };

        let plan_path = link
            .plan_path
            .clone()
            .unwrap_or_else(|| review_plan_relative_path(&link.context_path));
        let plan_markdown = build_review_plan_markdown(
            &link.source_label,
            link.reviewer_agent,
            &plan_body,
            unix_secs_now(),
        );

        let Some(host) = host else {
            if let Some(pending) = self.pending_review_plans.get_mut(&review_tab_id) {
                pending.capturing = false;
            }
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
                if !app.tabs.iter().any(|t| t.tree_id.get() == review_tab_id) {
                    app.pending_review_plans.remove(&review_tab_id);
                } else if let Some(pending) = app.pending_review_plans.get_mut(&review_tab_id) {
                    pending.capturing = false;
                    if result.is_ok() {
                        pending.captured_turns = pending.captured_turns.max(current_turns);
                        pending.last_quiet_capture_lines = quiet_snapshot;
                    }
                }
                match result {
                    Ok(written_path) => {
                        if let Some(l) = app.review_link_for_tab_mut(review_tab_id) {
                            l.plan_path = Some(written_path.clone());
                        }
                        app.save_session(cx);
                        cx.notify();
                        match after_action {
                            Some(ReviewPlanAction::OpenDoc) => {
                                app.open_review_doc(written_path, window, cx);
                            }
                            Some(ReviewPlanAction::SendBackToParent) => {
                                app.deliver_review_plan_to_parent(
                                    review_tab_id,
                                    written_path,
                                    window,
                                    cx,
                                );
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

    pub(crate) fn send_review_plan_to_parent(
        &mut self,
        review_tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(link) = self.review_link_for_tab(review_tab_id).cloned() else {
            return;
        };
        if !self
            .tabs
            .iter()
            .any(|t| t.tree_id.get() == link.source_tab_id)
        {
            window.push_notification(t(L10nKey::ReviewParentClosed), cx);
            return;
        }
        self.capture_review_plan(
            review_tab_id,
            Some(ReviewPlanAction::SendBackToParent),
            window,
            cx,
        );
    }

    fn deliver_review_plan_to_parent(
        &mut self,
        review_tab_id: TabId,
        plan_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(link) = self.review_link_for_tab(review_tab_id).cloned() else {
            return;
        };
        let Some(parent_idx) = self
            .tabs
            .iter()
            .position(|t| t.tree_id.get() == link.source_tab_id)
        else {
            window.push_notification(t(L10nKey::ReviewParentClosed), cx);
            return;
        };
        let rel_plan = display_review_rel_path(&plan_path);
        let prompt = build_send_back_fix_prompt(&rel_plan);
        self.activate(parent_idx, window, cx);
        if let Some(parent_pane) = self.tabs[parent_idx].pane.focused_or_first(window, cx) {
            parent_pane.read(cx).send_agent_prompt(&prompt);
            window.push_notification(t(L10nKey::ReviewSentBackNotice), cx);
        }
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
            ]
            .into_iter()
            .enumerate()
            .map(|(idx, (scope_val, label_key))| {
                let selected = p.scope == scope_val;
                h_flex()
                    .id(("review-scope-pill", idx))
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

        let card = dialog::card(
            "review-prompt-card",
            t(L10nKey::ReviewDialogTitle),
            480.,
            cx,
        )
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(dialog::header(t(L10nKey::ReviewDialogTitle), cx))
        .child(
            dialog::body()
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
                    t(L10nKey::ReviewDialogConfirm),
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
                                this.send_review_plan_to_parent(active_tab_id, window, cx);
                            }))
                            .child(Icon::new(IconName::ChevronLeft).size(px(11.)))
                            .child(t(L10nKey::ReviewBannerSendBack)),
                    ),
            );

        Some(bar.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
