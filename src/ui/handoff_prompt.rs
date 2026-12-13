//! Session handoff modal, async summary relay workflow, and top relay banner.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{AnyElement, Context, Entity, Subscription, Window, div, prelude::*, px, rems};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme as _, Icon, IconName, WindowExt as _, h_flex, v_flex};

use crate::core::agent_history::{Roots, SessionKey, latest_assistant_reply};
use crate::core::cli_agent::{AgentStatus, CLIAgent};
use crate::core::config::Config;
use crate::core::handoff::{
    HANDOFF_SUMMARY_PROMPT, HandoffChain, HandoffDocInput, HandoffNode, build_handoff_guide_prompt,
    build_handoff_markdown, compact_label, extract_reply_from_terminal_diff,
    handoff_doc_relative_path, relay_prompt, relay_result,
};
use crate::core::machine::TabId;
use crate::core::task_context::{TaskReceipt, TaskSource};
use crate::core::worktree::setup;
use crate::terminal::view::TerminalView;
use crate::ui::app::{Tab, Tty7App, new_terminal};
use crate::ui::dialog::{self, Tone};
use crate::ui::host_ops::{HostOps, SharedHost};
use crate::ui::i18n::{L10nKey, t, t_fmt};
use crate::ui::pane::{Pane, PaneSlot};
use crate::ui::right_panel::{HEADING, META, TEXT};

const HANDOFF_POLL_INTERVAL: Duration = Duration::from_millis(250);
const HANDOFF_SETTLE_DELAY: Duration = Duration::from_millis(350);
const HANDOFF_QUIET_TICKS: u32 = 10; // ~2.5s of quiet output for unhooked agents
const HANDOFF_GUIDE_WAIT: Duration = Duration::from_secs(12);
const HANDOFF_GUIDE_SETTLE: Duration = Duration::from_millis(1200);

pub(crate) struct HandoffPrompt {
    source_tab_id: TabId,
    source_pane: Entity<TerminalView>,
    source_agent: Option<CLIAgent>,
    origin_label: String,
    agents: Vec<CLIAgent>,
    selected: usize,
    goal: Entity<InputState>,
    _sub: Subscription,
}

pub(crate) struct PendingHandoff {
    pub(crate) id: u64,
    pub(crate) source_tab_id: TabId,
    pub(crate) source_pane: Entity<TerminalView>,
    pub(crate) source_agent: Option<CLIAgent>,
    pub(crate) source_session_id: Option<String>,
    pub(crate) target_agent: CLIAgent,
    pub(crate) origin_label: String,
    pub(crate) goal: Option<String>,
    tag: String,
    pub(crate) baseline_turns: u64,
    pub(crate) before_lines: Vec<String>,
    pub(crate) completing: bool,
}

pub(super) fn relay_busy(status: Option<AgentStatus>) -> bool {
    matches!(status, Some(AgentStatus::Working | AgentStatus::Waiting))
}

pub(super) fn launch_relay(
    slot: &PaneSlot,
    agent: CLIAgent,
    guide: String,
    window: &mut Window,
    cx: &mut Context<Tty7App>,
) {
    let PaneSlot::Ready(view) = slot else {
        if let PaneSlot::Connecting(pending) = slot {
            pending.update(cx, |p, _| p.relay = Some((agent, guide)));
        }
        return;
    };
    let overrides = &cx.global::<Config>().agent_launch;
    if agent.prompt_args(&guide).is_some() {
        crate::ui::agent_launch::run_when_ready(
            slot,
            setup::agent_line(agent, &guide, overrides),
            cx,
        );
        return;
    }
    crate::ui::agent_launch::run_when_ready(slot, agent.launch_command(overrides), cx);
    let view = view.downgrade();
    cx.spawn_in(window, async move |this, cx| {
        let deadline = std::time::Instant::now() + HANDOFF_GUIDE_WAIT;
        loop {
            let Ok(ready) = view.read_with(cx, |v, _| v.agent() == Some(agent)) else {
                return;
            };
            if ready {
                cx.background_executor().timer(HANDOFF_GUIDE_SETTLE).await;
                if view
                    .read_with(cx, |v, _| {
                        if v.agent() != Some(agent)
                            || relay_busy(v.agent_session().map(|s| s.status))
                        {
                            return false;
                        }
                        v.send_agent_prompt(&guide);
                        true
                    })
                    .unwrap_or(false)
                {
                    return;
                }
                break;
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            cx.background_executor().timer(HANDOFF_POLL_INTERVAL).await;
        }
        let _ = this.update_in(cx, |_, window, cx| {
            window.push_notification(t(L10nKey::RelayGuideFailed), cx);
        });
    })
    .detach();
}

fn unix_secs_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(crate) const ALLOWED_RELAY_AGENTS: [CLIAgent; 7] = [
    CLIAgent::Claude,
    CLIAgent::Codex,
    CLIAgent::Pi,
    CLIAgent::Antigravity,
    CLIAgent::OpenCode,
    CLIAgent::Grok,
    CLIAgent::Kimi,
];

fn is_allowed_relay_agent(agent: CLIAgent) -> bool {
    ALLOWED_RELAY_AGENTS.contains(&agent)
}

/// Filter selectable target agents for session handoff and independent review,
/// keeping only the allowed relay agents (`Claude Code`, `Codex`, `Pi`,
/// `Antigravity`, `OpenCode`, `Grok`, `Kimi Code`).
pub(crate) fn filter_relay_candidates(
    mut agents: Vec<CLIAgent>,
    source_agent: Option<CLIAgent>,
    prepend_source: bool,
) -> Vec<CLIAgent> {
    agents.retain(|a| is_allowed_relay_agent(*a));
    if let Some(src) = source_agent
        && is_allowed_relay_agent(src)
        && !agents.contains(&src)
    {
        if prepend_source {
            agents.insert(0, src);
        } else {
            agents.push(src);
        }
    }
    if agents.is_empty() {
        agents = ALLOWED_RELAY_AGENTS.to_vec();
    }
    agents
}

impl Tty7App {
    pub(crate) fn handoff_chain_for_tab(&self, tab_id: TabId) -> Option<&HandoffChain> {
        self.handoff_chains
            .iter()
            .find(|chain| chain.nodes.iter().any(|n| n.tab_id == tab_id))
    }

    pub(crate) fn handoff_node_for_tab(&self, tab_id: TabId) -> Option<&HandoffNode> {
        self.handoff_chain_for_tab(tab_id)
            .and_then(|chain| chain.node(tab_id))
    }

    pub(super) fn confirm_handoff(&mut self, id: TabId, cx: &mut Context<Self>) -> bool {
        let Some(chain) = self
            .handoff_chains
            .iter_mut()
            .find(|c| c.awaiting_receipt(id))
        else {
            return false;
        };
        let Some(node) = chain.node_mut(id) else {
            return false;
        };
        // Older chains have no receipt and retain their manual confirmation flow.
        if let Some(receipt) = &mut node.receipt {
            let target = self
                .tabs
                .iter()
                .find(|t| t.tree_id.get() == id)
                .and_then(|t| {
                    t.pane.terminals().into_iter().find_map(|v| {
                        let view = v.read(cx);
                        let session = view.agent_session().and_then(|s| s.session_id);
                        (node.agent.is_some()
                            && node.agent == view.agent()
                            && receipt.matches(view.host_id().0, view.pane_id, session.as_deref()))
                        .then_some(session)
                    })
                });
            let Some(session) = target else { return false };
            receipt.session = session;
        }
        chain.confirm_receipt(id);
        self.save_session(cx);
        cx.notify();
        true
    }

    pub(super) fn task_source(&self, id: TabId, view: &TerminalView) -> TaskSource {
        let mut source = TaskSource::default();
        let chain = self.handoff_chain_for_tab(id);
        let session = view.agent_session().and_then(|s| s.session_id);
        if let Some(chain) = chain
            && let Some(node) = chain.node(id)
            && node.baton_index > 1
        {
            if !chain.awaiting_receipt(id)
                && node.agent == view.agent()
                && let (Some(path), Some(receipt)) = (&node.doc_path, &node.receipt)
                && receipt.matches(view.host_id().0, view.pane_id, session.as_deref())
            {
                source.previous = Some((path.clone(), receipt.clone()));
            } else {
                source.unavailable = true;
            }
        }
        for link in &self.review_links {
            if link.source_tab_id == id
                && link.source_agent == view.agent()
                && link.binding.as_ref().is_some_and(|b| {
                    b.matches_source(
                        view.host_id().0,
                        view.pane_id,
                        view.host_cwd().as_deref(),
                        session.as_deref(),
                    )
                })
            {
                source.include_review(link, true);
            } else if source.previous.is_some()
                && chain.is_some_and(|c| c.node(link.source_tab_id).is_some())
            {
                source.include_review(link, false);
            }
        }
        source
    }

    pub(crate) fn open_handoff_prompt(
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
        if self.pending_handoff.as_ref().is_some_and(|p| {
            !self
                .tabs
                .iter()
                .any(|tab| tab.tree_id.get() == p.source_tab_id)
        }) {
            self.pending_handoff = None;
        }
        if self.pending_handoff.is_some()
            || self.handoff_chain_for_tab(source_tab_id).is_some_and(|c| {
                c.awaiting_receipt(source_tab_id) || c.next_of(source_tab_id).is_some()
            })
        {
            window.push_notification(t(L10nKey::HandoffInProgress), cx);
            return;
        }
        let source_agent = source.read(cx).agent();
        let origin_label = self
            .full_tab_label(tab, Some(window), cx)
            .unwrap_or_else(|| {
                source_agent
                    .map(|a| a.display_name().to_string())
                    .unwrap_or_else(|| t(L10nKey::WindowUntitled).to_string())
            });

        let agents = filter_relay_candidates(self.offered_agents(cx), source_agent, true);
        let selected = source_agent
            .and_then(|src| agents.iter().position(|&a| a == src))
            .unwrap_or(0);

        let goal = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(L10nKey::HandoffDialogGoalPlaceholder))
        });
        goal.update(cx, |state, cx| state.focus(window, cx));
        let sub = cx.subscribe_in(
            &goal,
            window,
            |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } => this.submit_handoff_prompt(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            },
        );

        self.handoff_prompt = Some(HandoffPrompt {
            source_tab_id,
            source_pane: source,
            source_agent,
            origin_label,
            agents,
            selected,
            goal,
            _sub: sub,
        });
        cx.notify();
    }

    pub(crate) fn cancel_handoff_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.handoff_prompt.take().is_some() {
            self.focus_active(window, cx);
            cx.notify();
        }
    }

    pub(crate) fn submit_handoff_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.handoff_prompt.as_ref() else {
            return;
        };
        let view = prompt.source_pane.read(cx);
        if prompt.source_agent.is_none()
            || view.agent() != prompt.source_agent
            || !self.tabs.iter().any(|tab| {
                tab.tree_id.get() == prompt.source_tab_id
                    && tab.pane.terminals().contains(&prompt.source_pane)
            })
        {
            window.push_notification(t(L10nKey::RelayChanged), cx);
            return;
        }
        if relay_busy(view.agent_session().map(|s| s.status)) {
            window.push_notification(t(L10nKey::RelayBusy), cx);
            return;
        }
        let prompt = self.handoff_prompt.take().unwrap();
        let target_agent = prompt.agents[prompt.selected];
        let goal = prompt.goal.read(cx).value().trim().to_string();
        let goal = (!goal.is_empty()).then_some(goal);

        let (source_session_id, baseline_turns, has_rich_hooks, before_lines) = {
            let view = prompt.source_pane.read(cx);
            let session = view.agent_session();
            (
                session.as_ref().and_then(|s| s.session_id.clone()),
                session.as_ref().map_or(0, |s| s.turns),
                session.as_ref().is_some_and(|s| s.rich),
                view.snapshot_tail_lines(500),
            )
        };

        self.handoff_seq = self.handoff_seq.wrapping_add(1);
        let id = self.handoff_seq;
        let tag = format!("handoff_{}_{}", unix_secs_now(), id);
        let instruction = relay_prompt(HANDOFF_SUMMARY_PROMPT, &tag);
        self.pending_handoff = Some(PendingHandoff {
            tag,
            id,
            source_tab_id: prompt.source_tab_id,
            source_pane: prompt.source_pane.clone(),
            source_agent: prompt.source_agent,
            source_session_id,
            target_agent,
            origin_label: prompt.origin_label,
            goal,
            baseline_turns,
            before_lines: before_lines.clone(),
            completing: false,
        });

        prompt.source_pane.read(cx).send_agent_prompt(&instruction);
        self.focus_active(window, cx);
        cx.notify();

        // Watch for the source agent to finish its summary turn.
        cx.spawn_in(window, async move |this, cx| {
            let mut last_lines = before_lines;
            let mut saw_output = false;
            let mut quiet_ticks = 0u32;

            loop {
                cx.background_executor().timer(HANDOFF_POLL_INTERVAL).await;

                let state = this.update(cx, |app, cx| {
                    let pending = app.pending_handoff.as_ref()?;
                    if pending.id != id || pending.completing {
                        return None;
                    }
                    if !app
                        .tabs
                        .iter()
                        .any(|t| t.tree_id.get() == pending.source_tab_id)
                    {
                        return Some(Err(()));
                    }
                    let view = pending.source_pane.read(cx);
                    let session = view.agent_session();
                    let hook_done = session.as_ref().is_some_and(|s| {
                        s.turns > pending.baseline_turns
                            && s.status == AgentStatus::Done
                            && !s.inferred
                    });
                    if hook_done {
                        return Some(Ok(true));
                    }
                    if !has_rich_hooks && !relay_busy(session.as_ref().map(|s| s.status)) {
                        let now_lines = view.snapshot_tail_lines(500);
                        if now_lines != last_lines {
                            last_lines = now_lines;
                            saw_output = true;
                            quiet_ticks = 0;
                        } else if saw_output {
                            quiet_ticks += 1;
                            if quiet_ticks == HANDOFF_QUIET_TICKS
                                && relay_result(&last_lines.join("\n"), &pending.tag).is_some()
                            {
                                return Some(Ok(true));
                            }
                        }
                    }
                    Some(Ok(false))
                });

                match state {
                    Ok(Some(Ok(true))) => {
                        cx.background_executor().timer(HANDOFF_SETTLE_DELAY).await;
                        let _ = this.update_in(cx, |app, window, cx| {
                            if app.pending_handoff.as_ref().is_some_and(|p| p.id == id) {
                                app.complete_pending_handoff(window, cx);
                            }
                        });
                        break;
                    }
                    Ok(Some(Ok(false))) => continue,
                    Ok(Some(Err(()))) => {
                        let _ = this.update(cx, |app, cx| {
                            if app.pending_handoff.as_ref().is_some_and(|p| p.id == id) {
                                app.pending_handoff = None;
                                cx.notify();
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

    pub(crate) fn cancel_pending_handoff(&mut self, cx: &mut Context<Self>) {
        if self.pending_handoff.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn complete_pending_handoff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_handoff.as_mut() else {
            return;
        };
        if pending.completing {
            return;
        }
        let view = pending.source_pane.read(cx);
        let session = view.agent_session();
        if view.agent() != pending.source_agent
            || pending
                .source_session_id
                .as_ref()
                .is_some_and(|id| session.as_ref().and_then(|s| s.session_id.as_ref()) != Some(id))
            || !self.tabs.iter().any(|tab| {
                tab.tree_id.get() == pending.source_tab_id
                    && tab.pane.terminals().contains(&pending.source_pane)
            })
        {
            window.push_notification(t(L10nKey::RelayChanged), cx);
            return;
        }
        if relay_busy(session.map(|s| s.status)) {
            window.push_notification(t(L10nKey::RelayBusy), cx);
            return;
        }
        let pending_id = pending.id;
        let source_tab_id = pending.source_tab_id;
        let source_pane = pending.source_pane.clone();
        let source_agent = pending.source_agent;
        let source_session_id = pending.source_session_id.clone();
        let target_agent = pending.target_agent;
        let origin_label = pending.origin_label.clone();
        let goal = pending.goal.clone();
        let before_lines = pending.before_lines.clone();

        let (host, spawn_cwd, host_cwd, shell, after_lines, is_local) = {
            let view = source_pane.read(cx);
            (
                view.host(cx),
                view.spawnable_cwd(),
                view.host_cwd(),
                view.shell_spec(),
                view.snapshot_tail_lines(500),
                view.remote_context().is_none(),
            )
        };

        let mut summary = None;
        if is_local
            && let (Some(agent), Some(sid), Some(roots)) =
                (source_agent, source_session_id.as_deref(), Roots::local())
        {
            summary = latest_assistant_reply(
                &roots,
                &SessionKey {
                    agent,
                    id: sid.to_string(),
                },
            );
        }
        let native = summary
            .as_deref()
            .and_then(|s| relay_result(s, &pending.tag));
        let source_key = if native.is_some() {
            L10nKey::RelayTranscript
        } else {
            L10nKey::RelayTerminal
        };
        let Some(summary_markdown) = native.map(str::to_owned).or_else(|| {
            extract_reply_from_terminal_diff(&before_lines, &after_lines)
                .and_then(|s| relay_result(&s, &pending.tag).map(str::to_owned))
        }) else {
            window.push_notification(t(L10nKey::HandoffIncomplete), cx);
            return;
        };
        let Some(host) = host else {
            window.push_notification(t(L10nKey::RelayUnavailable), cx);
            return;
        };
        pending.completing = true;

        let task = self.task_source(source_tab_id, source_pane.read(cx));
        let from_baton = self
            .handoff_node_for_tab(source_tab_id)
            .map_or(1, |n| n.baton_index);
        let to_baton = from_baton + 1;
        let now_secs = unix_secs_now();
        let rel_doc_path =
            handoff_doc_relative_path(source_agent, target_agent, now_secs, to_baton, pending_id);
        let base_dir = host_cwd
            .clone()
            .or_else(|| spawn_cwd.clone())
            .unwrap_or_else(|| PathBuf::from("."));
        let full_doc_path = base_dir.join(&rel_doc_path);
        let rel_display = rel_doc_path.to_string_lossy().into_owned();

        let doc_path_for_task = full_doc_path.clone();
        let origin_for_task = origin_label.clone();
        let goal_for_task = goal.clone();
        let cwd_for_task = host_cwd.clone();
        cx.notify();

        HostOps::run_in(
            host.clone(),
            window,
            cx,
            move |h| {
                let run_git = |cwd: &std::path::Path, args: &[&str]| {
                    h.git(cwd, args)
                        .ok()
                        .filter(|o| o.success())
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                };
                let (git_status, git_diff_stat) = match cwd_for_task.as_deref() {
                    Some(cwd) => (
                        run_git(cwd, &["status", "--short", "--untracked-files=all"]),
                        run_git(
                            cwd,
                            &[
                                "diff",
                                "--no-ext-diff",
                                "--no-textconv",
                                "--stat",
                                "HEAD",
                                "--",
                            ],
                        )
                        .or_else(|| run_git(cwd, &["diff", "--cached", "--stat", "--"])),
                    ),
                    None => (None, None),
                };
                let (shared, unavailable) = task.render(h, Some(&summary_markdown));
                let markdown = build_handoff_markdown(&HandoffDocInput {
                    from_baton,
                    to_baton,
                    from_agent: source_agent,
                    to_agent: target_agent,
                    origin_label: &origin_for_task,
                    cwd: cwd_for_task.as_deref(),
                    goal: goal_for_task.as_deref(),
                    summary_markdown: &shared,
                    git_status: git_status.as_deref(),
                    git_diff_stat: git_diff_stat.as_deref(),
                    unix_secs: now_secs,
                });
                let count = git_status
                    .as_deref()
                    .unwrap_or_default()
                    .lines()
                    .filter(|line| line.starts_with("?? "))
                    .count();
                (
                    markdown,
                    count,
                    git_status.is_some() && git_diff_stat.is_some(),
                    unavailable,
                )
            },
            move |app, (markdown, count, git_available, unavailable), window, cx| {
                if !app
                    .pending_handoff
                    .as_ref()
                    .is_some_and(|p| p.id == pending_id)
                {
                    return;
                }
                let mut summary = format!(
                    "{} · {} · {}",
                    target_agent.display_name(),
                    t(source_key),
                    t(if git_available {
                        L10nKey::RelayStatOnly
                    } else {
                        L10nKey::RelayNoGit
                    })
                );
                if unavailable {
                    summary.push_str(&format!(" · {}", t(L10nKey::RelayTaskUnavailable)));
                }
                if count > 0 {
                    summary.push_str(&format!(" · {count} {}", t(L10nKey::RelayUntracked)));
                }
                let input = crate::ui::relay_preview::preview_input(markdown, window, cx);
                let approved = input.clone();
                let host_id = host.id().0;
                let launch = Box::new(
                    move |app: &mut Tty7App, window: &mut Window, cx: &mut Context<Tty7App>| {
                        let receipt = TaskReceipt::new(host_id, None, &approved.read(cx).value());
                        app.finish_handoff_launch(
                            pending_id,
                            receipt,
                            source_tab_id,
                            source_agent,
                            target_agent,
                            origin_label,
                            goal,
                            spawn_cwd,
                            shell,
                            full_doc_path,
                            rel_display,
                            window,
                            cx,
                        );
                    },
                );
                let draft = crate::ui::relay_preview::RelayPreview {
                    host,
                    path: doc_path_for_task,
                    summary,
                    launch,
                    handoff: Some(pending_id),
                    input,
                };

                app.show_relay_preview(draft, window, cx);
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_handoff_launch(
        &mut self,
        pending_id: u64,
        mut receipt: TaskReceipt,
        source_tab_id: TabId,
        source_agent: Option<CLIAgent>,
        target_agent: CLIAgent,
        origin_label: String,
        goal: Option<String>,
        cwd: Option<PathBuf>,
        shell: Option<crate::daemon::protocol::ShellSpec>,
        full_doc_path: PathBuf,
        rel_doc_display: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .pending_handoff
            .as_ref()
            .is_some_and(|p| p.id == pending_id)
        {
            return;
        }

        let Some(source_index) = self
            .tabs
            .iter()
            .position(|t| t.tree_id.get() == source_tab_id)
        else {
            self.pending_handoff = None;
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
                log::error!("handoff spawn failed: {e}");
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

        receipt.pane = new_slot.terminal().map(|v| v.read(cx).pane_id);
        self.pending_handoff = None;
        let guide = build_handoff_guide_prompt(&rel_doc_display, None);
        launch_relay(&new_slot, target_agent, guide, window, cx);
        self.remember_active_pane(window, cx);
        self.maximized = None;
        let new_tab = Tab::new(Pane::leaf(new_slot));
        let new_tab_id = new_tab.tree_id.get();
        if source_group.is_some() {
            new_tab.group.set(source_group);
        } else {
            spawn_group.seat(&new_tab);
        }

        // Keep the receiving tab immediately above its source.
        let insert_at = source_index;
        self.tabs.insert(insert_at, new_tab);
        self.active = insert_at;
        self.sidebar_reveal.set(Some(new_tab_id));

        let origin_short = compact_label(&origin_label, 32);
        let next_short = goal
            .as_deref()
            .map(|g| compact_label(g, 24))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| compact_label(&origin_label, 24));
        let next_label = t_fmt(L10nKey::HandoffPrefixContinue, &[("label", &next_short)]);

        if let Some(chain) = self
            .handoff_chains
            .iter_mut()
            .find(|c| c.nodes.iter().any(|n| n.tab_id == source_tab_id))
        {
            let next_baton = chain.nodes.iter().map(|n| n.baton_index).max().unwrap_or(1) + 1;
            if let Some(src) = chain.node_mut(source_tab_id) {
                if src.agent.is_none() {
                    src.agent = source_agent;
                }
            }
            chain.nodes.push(HandoffNode {
                tab_id: new_tab_id,
                receipt: Some(receipt),
                baton_index: next_baton,
                agent: Some(target_agent),
                label: next_label,
                doc_path: Some(full_doc_path),
                goal,
                handed_off: false,
            });
        } else {
            self.handoff_chains.push(HandoffChain {
                id: format!("handoff-{}-{}", unix_secs_now(), pending_id),
                nodes: vec![
                    HandoffNode {
                        tab_id: source_tab_id,
                        receipt: None,
                        baton_index: 1,
                        agent: source_agent,
                        label: origin_short,
                        doc_path: Some(full_doc_path.clone()),
                        goal: None,
                        handed_off: false,
                    },
                    HandoffNode {
                        tab_id: new_tab_id,
                        receipt: Some(receipt),
                        baton_index: 2,
                        agent: Some(target_agent),
                        label: next_label,
                        doc_path: Some(full_doc_path),
                        goal,
                        handed_off: false,
                    },
                ],
            });
        }

        self.focus_active(window, cx);
        self.save_session(cx);
        cx.notify();
    }

    pub(crate) fn jump_to_handoff_tab(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(idx) = self.tabs.iter().position(|t| t.tree_id.get() == tab_id) {
            self.activate(idx, window, cx);
        } else {
            window.push_notification(t(L10nKey::HandoffTabClosed), cx);
        }
    }

    pub(crate) fn open_handoff_doc(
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
                    L10nKey::HandoffDocMissing,
                    &[("path", &path.display().to_string())],
                ),
                cx,
            );
            return;
        }
        self.editor_open_on_host(host, &path, window, cx);
    }

    pub(crate) fn render_handoff_prompt_overlay(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let p = self.handoff_prompt.as_ref()?;
        let muted = cx.theme().muted_foreground;
        let success = cx.theme().success;
        let rungs = dialog::popover_rungs(cx);

        let origin_sub = t_fmt(L10nKey::HandoffDialogSource, &[("origin", &p.origin_label)]);
        let info_box = div()
            .rounded(crate::ui::rounding::ROW_RADIUS)
            .border_1()
            .border_color(cx.theme().border)
            .bg(dialog::well_fill(cx))
            .px(px(12.))
            .py(px(10.))
            .text_size(rems(META))
            .line_height(rems(1.2))
            .text_color(muted)
            .child(t(L10nKey::HandoffDialogInfo));

        let agent_pills =
            h_flex()
                .flex_wrap()
                .gap(px(8.))
                .children(p.agents.iter().enumerate().map(|(idx, &agent)| {
                    let selected = idx == p.selected;
                    let icon = if let Some(path) = agent.colour_icon_path() {
                        gpui::img(path)
                            .flex_shrink_0()
                            .size(px(15.))
                            .into_any_element()
                    } else {
                        gpui::svg()
                            .path(agent.icon_path())
                            .flex_shrink_0()
                            .size(px(15.))
                            .text_color(if selected {
                                cx.theme().foreground
                            } else {
                                muted
                            })
                            .into_any_element()
                    };
                    h_flex()
                        .id(("handoff-agent-pill", idx))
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
                        .text_color(if selected {
                            cx.theme().foreground
                        } else {
                            muted
                        })
                        .hover(|s| s.border_color(success.opacity(0.45)))
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(prompt) = this.handoff_prompt.as_mut() {
                                prompt.selected = idx;
                                cx.notify();
                            }
                        }))
                        .child(icon)
                        .child(agent.display_name())
                }));

        let card = dialog::card(
            "handoff-prompt-card",
            t(L10nKey::HandoffDialogTitle),
            480.,
            cx,
        )
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(dialog::header(t(L10nKey::HandoffDialogTitle), cx))
        .child(
            dialog::body()
                .child(
                    div()
                        .truncate()
                        .text_size(rems(META))
                        .text_color(muted)
                        .child(origin_sub),
                )
                .child(info_box)
                .child(
                    v_flex()
                        .gap(px(8.))
                        .child(dialog::label(t(L10nKey::HandoffDialogTargetAgent), cx))
                        .child(agent_pills),
                )
                .child(dialog::labelled(
                    t(L10nKey::HandoffDialogGoalLabel),
                    Input::new(&p.goal),
                    cx,
                )),
        )
        .child(
            dialog::footer(cx)
                .child(dialog::button(
                    "handoff-cancel",
                    t(L10nKey::Cancel),
                    Tone::Secondary,
                    true,
                    rungs,
                    cx,
                    cx.listener(|this, _, window, cx| this.cancel_handoff_prompt(window, cx)),
                ))
                .child(dialog::button(
                    "handoff-confirm",
                    t(L10nKey::RelayPreviewButton),
                    Tone::Primary,
                    true,
                    rungs,
                    cx,
                    cx.listener(|this, _, window, cx| this.submit_handoff_prompt(window, cx)),
                )),
        );

        Some(
            div()
                .absolute()
                .inset_0()
                .bg(crate::ui::presets::scrim_fill(cx))
                .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                    if ev.keystroke.key == "escape" {
                        this.cancel_handoff_prompt(window, cx);
                    }
                }))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _: &gpui::MouseDownEvent, window, cx| {
                        this.cancel_handoff_prompt(window, cx)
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

    pub(crate) fn render_handoff_banner(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let active_tab_id = self.tabs.get(self.active)?.tree_id.get();

        // Pending handoff progress bar takes precedence on the source tab.
        if self
            .pending_handoff
            .as_ref()
            .is_some_and(|p| p.source_tab_id == active_tab_id)
        {
            let accent = cx.theme().accent;
            let bar = h_flex()
                .w_full()
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .px(px(12.))
                .h(px(32.))
                .bg(accent.opacity(0.10))
                .border_b(crate::ui::theme::hairline(window))
                .border_color(accent.opacity(0.30))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.))
                        .child(div().size(px(6.)).rounded_full().bg(accent))
                        .child(
                            div()
                                .truncate()
                                .text_size(rems(META))
                                .text_color(cx.theme().foreground)
                                .child(t(L10nKey::HandoffPendingNotice)),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .id("handoff-finish-now")
                                .px(px(8.))
                                .py(px(3.))
                                .rounded(px(5.))
                                .border_1()
                                .border_color(cx.theme().success.opacity(0.45))
                                .bg(cx.theme().success.opacity(0.14))
                                .text_size(rems(HEADING))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.complete_pending_handoff(window, cx);
                                }))
                                .child(t(L10nKey::HandoffFinishNow)),
                        )
                        .child(
                            div()
                                .id("handoff-pending-cancel")
                                .px(px(8.))
                                .py(px(3.))
                                .rounded(px(5.))
                                .border_1()
                                .border_color(cx.theme().border)
                                .text_size(rems(HEADING))
                                .text_color(cx.theme().muted_foreground)
                                .cursor_pointer()
                                .hover(|s| s.text_color(cx.theme().foreground))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.cancel_pending_handoff(cx);
                                }))
                                .child(t(L10nKey::Cancel)),
                        ),
                );
            return Some(bar.into_any_element());
        }

        let chain = self.handoff_chain_for_tab(active_tab_id)?;
        let current = chain.node(active_tab_id)?;
        let prev = chain.previous_of(active_tab_id);
        let next = chain.next_of(active_tab_id);
        let doc_path = chain.doc_for(active_tab_id).map(PathBuf::from);
        let success = cx.theme().success;
        let muted = cx.theme().muted_foreground;
        let divider = cx.theme().sidebar_border;

        let awaiting = chain.awaiting_receipt(active_tab_id);
        let badge_text = if awaiting || (next.is_some() && !current.handed_off) {
            t(L10nKey::HandoffAwaitingReceipt).to_string()
        } else if current.handed_off {
            t(L10nKey::HandoffBadgePassed).to_string()
        } else if current.baton_index > 1 {
            t_fmt(
                L10nKey::HandoffBadgeReceived,
                &[("n", &current.baton_index.to_string())],
            )
        } else {
            t(L10nKey::HandoffBadgePassed).to_string()
        };

        let route_summary = match (prev, next) {
            (Some(p), _) => {
                let from = p.agent.map_or("Agent", |a| a.display_name());
                let to = current.agent.map_or("Agent", |a| a.display_name());
                let from_text = t_fmt(L10nKey::HandoffBannerFrom, &[("origin", &p.label)]);
                format!("{from} → {to} · {from_text}")
            }
            (None, Some(n)) => {
                let from = current.agent.map_or("Agent", |a| a.display_name());
                let to = n.agent.map_or("Agent", |a| a.display_name());
                format!("{from} → {to} · {}", n.label)
            }
            (None, None) => current.label.clone(),
        };

        let row_top = h_flex()
            .w_full()
            .h(px(30.))
            .px(px(12.))
            .items_center()
            .justify_between()
            .gap(px(8.))
            .border_b(crate::ui::theme::hairline(window))
            .border_color(divider.opacity(0.65))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(7.))
                            .py(px(1.5))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(success.opacity(0.45))
                            .bg(success.opacity(0.14))
                            .text_size(px(11.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(success)
                            .child(badge_text),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(muted)
                            .child(route_summary),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(6.))
                    .when(next.is_some() && !current.handed_off, |bar| {
                        bar.child(
                            div()
                                .id("handoff-cancel-receipt")
                                .cursor_pointer()
                                .text_size(px(11.))
                                .child(t(L10nKey::Cancel))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(index) = this
                                        .handoff_chains
                                        .iter()
                                        .position(|c| c.node(active_tab_id).is_some())
                                    {
                                        let chain = &mut this.handoff_chains[index];
                                        chain.cancel_receipt(active_tab_id);
                                        if chain.nodes.len() == 1 {
                                            this.handoff_chains.remove(index);
                                        }
                                        this.save_session(cx);
                                        cx.notify();
                                    }
                                })),
                        )
                    })
                    .when(awaiting, |bar| {
                        let guide = current
                            .doc_path
                            .as_ref()
                            .map(|path| build_handoff_guide_prompt(&path.to_string_lossy(), None));
                        bar.when_some(guide, |bar, guide| {
                            bar.child(
                                div()
                                    .id("handoff-copy-guide")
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
                            div()
                                .id("handoff-confirm")
                                .debug_selector(|| "handoff-confirm".into())
                                .cursor_pointer()
                                .text_size(px(11.))
                                .text_color(success)
                                .child(t(L10nKey::HandoffConfirmReceipt))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if !this.confirm_handoff(active_tab_id, cx) {
                                        window.push_notification(
                                            t(L10nKey::HandoffTargetUnavailable),
                                            cx,
                                        );
                                    }
                                })),
                        )
                    })
                    .when_some(doc_path, |bar, path| {
                        bar.child(
                            h_flex()
                                .id("handoff-banner-doc")
                                .debug_selector(|| "handoff-banner-doc".into())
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
                                    this.open_handoff_doc(path.clone(), window, cx);
                                }))
                                .child(Icon::empty().path("icons/file.svg").size(px(11.)))
                                .child(t(L10nKey::HandoffBannerDoc)),
                        )
                    })
                    .when_some(prev.map(|n| n.tab_id), |bar, prev_id| {
                        bar.child(
                            h_flex()
                                .id("handoff-banner-prev")
                                .debug_selector(|| "handoff-banner-prev".into())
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
                                    this.jump_to_handoff_tab(prev_id, window, cx);
                                }))
                                .child(Icon::new(IconName::ChevronLeft).size(px(11.)))
                                .child(t(L10nKey::HandoffBannerPrev)),
                        )
                    }),
            );

        let mut timeline = h_flex()
            .w_full()
            .h(px(28.))
            .px(px(12.))
            .items_center()
            .gap(px(6.))
            .overflow_hidden()
            .border_b(crate::ui::theme::hairline(window))
            .border_color(divider.opacity(0.65))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(11.))
                    .text_color(muted)
                    .child(t(L10nKey::HandoffTimelineTitle)),
            );

        for (ix, node) in chain.nodes.iter().enumerate() {
            if ix > 0 {
                timeline = timeline.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(11.))
                        .text_color(muted.opacity(0.7))
                        .child("→"),
                );
            }
            let is_current = node.tab_id == active_tab_id;
            let node_tab = node.tab_id;
            let label_short = compact_label(&node.label, 20);
            let pill_text = t_fmt(
                L10nKey::HandoffTimelineItem,
                &[
                    ("n", &node.baton_index.to_string()),
                    ("label", &label_short),
                ],
            );
            timeline = timeline.child(
                div()
                    .id(("handoff-timeline-pill", ix))
                    .debug_selector(move || format!("handoff-timeline-pill-{ix}"))
                    .flex_shrink_0()
                    .max_w(px(240.))
                    .truncate()
                    .px(px(8.))
                    .py(px(2.))
                    .rounded_full()
                    .border_1()
                    .border_color(if is_current {
                        success.opacity(0.55)
                    } else {
                        divider
                    })
                    .bg(if is_current {
                        success.opacity(0.14)
                    } else {
                        cx.theme().foreground.opacity(0.03)
                    })
                    .text_size(px(11.))
                    .font_weight(if is_current {
                        gpui::FontWeight::MEDIUM
                    } else {
                        gpui::FontWeight::NORMAL
                    })
                    .text_color(if is_current {
                        cx.theme().foreground
                    } else {
                        muted
                    })
                    .cursor_pointer()
                    .hover(|s| s.border_color(success.opacity(0.45)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.jump_to_handoff_tab(node_tab, window, cx);
                    }))
                    .child(pill_text),
            );
        }

        Some(
            v_flex()
                .w_full()
                .flex_shrink_0()
                .bg(cx.theme().foreground.opacity(0.02))
                .child(row_top)
                .child(timeline)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_blocks_work_and_approval_but_accepts_idle_and_done() {
        assert!(relay_busy(Some(AgentStatus::Working)));
        assert!(relay_busy(Some(AgentStatus::Waiting)));
        assert!(!relay_busy(Some(AgentStatus::Idle)));
        assert!(!relay_busy(Some(AgentStatus::Done)));
    }

    #[test]
    fn handoff_candidates_allow_only_configured_relay_agents_and_fallback() {
        let filtered_all = filter_relay_candidates(CLIAgent::ALL.to_vec(), None, true);
        assert_eq!(
            filtered_all,
            vec![
                CLIAgent::Claude,
                CLIAgent::Codex,
                CLIAgent::OpenCode,
                CLIAgent::Pi,
                CLIAgent::Antigravity,
                CLIAgent::Grok,
                CLIAgent::Kimi,
            ]
        );

        let offered = vec![
            CLIAgent::Antigravity,
            CLIAgent::Gemini,
            CLIAgent::Codex,
            CLIAgent::OhMyPi,
            CLIAgent::Qwen,
            CLIAgent::Crush,
            CLIAgent::Cursor,
            CLIAgent::OpenCode,
            CLIAgent::Pi,
            CLIAgent::Grok,
            CLIAgent::Kimi,
            CLIAgent::Claude,
        ];
        assert_eq!(
            filter_relay_candidates(offered.clone(), Some(CLIAgent::Gemini), true),
            vec![
                CLIAgent::Antigravity,
                CLIAgent::Codex,
                CLIAgent::OpenCode,
                CLIAgent::Pi,
                CLIAgent::Grok,
                CLIAgent::Kimi,
                CLIAgent::Claude,
            ]
        );
        assert_eq!(
            filter_relay_candidates(offered.clone(), Some(CLIAgent::OhMyPi), true),
            vec![
                CLIAgent::Antigravity,
                CLIAgent::Codex,
                CLIAgent::OpenCode,
                CLIAgent::Pi,
                CLIAgent::Grok,
                CLIAgent::Kimi,
                CLIAgent::Claude,
            ]
        );
        assert_eq!(
            filter_relay_candidates(offered, Some(CLIAgent::Cursor), true),
            vec![
                CLIAgent::Antigravity,
                CLIAgent::Codex,
                CLIAgent::OpenCode,
                CLIAgent::Pi,
                CLIAgent::Grok,
                CLIAgent::Kimi,
                CLIAgent::Claude,
            ]
        );
        assert_eq!(
            filter_relay_candidates(vec![CLIAgent::Codex], Some(CLIAgent::Grok), true),
            vec![CLIAgent::Grok, CLIAgent::Codex]
        );
        assert_eq!(
            filter_relay_candidates(vec![CLIAgent::Codex], Some(CLIAgent::Kimi), true),
            vec![CLIAgent::Kimi, CLIAgent::Codex]
        );
        assert_eq!(
            filter_relay_candidates(vec![CLIAgent::Codex], Some(CLIAgent::Antigravity), true),
            vec![CLIAgent::Antigravity, CLIAgent::Codex]
        );
        assert_eq!(
            filter_relay_candidates(
                vec![
                    CLIAgent::Gemini,
                    CLIAgent::Qwen,
                    CLIAgent::Crush,
                    CLIAgent::OhMyPi,
                    CLIAgent::Cursor,
                ],
                Some(CLIAgent::Crush),
                true
            ),
            ALLOWED_RELAY_AGENTS.to_vec()
        );
        assert_eq!(
            filter_relay_candidates(vec![], None, true),
            ALLOWED_RELAY_AGENTS.to_vec()
        );
    }
}
