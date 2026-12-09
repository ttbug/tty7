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
    handoff_doc_relative_path,
};
use crate::core::machine::TabId;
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
    pub(crate) baseline_turns: u64,
    pub(crate) before_lines: Vec<String>,
    pub(crate) completing: bool,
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
        let Some(prompt) = self.handoff_prompt.take() else {
            return;
        };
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
                view.snapshot_tail_lines(300),
            )
        };

        self.handoff_seq = self.handoff_seq.wrapping_add(1);
        let id = self.handoff_seq;
        self.pending_handoff = Some(PendingHandoff {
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

        prompt
            .source_pane
            .read(cx)
            .send_agent_prompt(HANDOFF_SUMMARY_PROMPT);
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
                    if !has_rich_hooks {
                        let now_lines = view.snapshot_tail_lines(300);
                        if now_lines != last_lines {
                            last_lines = now_lines;
                            saw_output = true;
                            quiet_ticks = 0;
                        } else if saw_output {
                            quiet_ticks += 1;
                            if quiet_ticks >= HANDOFF_QUIET_TICKS {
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
        pending.completing = true;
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
        if summary.is_none() {
            summary = extract_reply_from_terminal_diff(&before_lines, &after_lines);
        }
        let summary_markdown = summary.unwrap_or_default();

        let from_baton = self
            .handoff_node_for_tab(source_tab_id)
            .map_or(1, |n| n.baton_index);
        let to_baton = from_baton + 1;
        let now_secs = unix_secs_now();
        let rel_doc_path =
            handoff_doc_relative_path(source_agent, target_agent, now_secs, to_baton);
        let base_dir = host_cwd
            .clone()
            .or_else(|| spawn_cwd.clone())
            .unwrap_or_else(|| PathBuf::from("."));
        let full_doc_path = base_dir.join(&rel_doc_path);
        let rel_display = rel_doc_path.to_string_lossy().into_owned();

        let Some(host) = host else {
            self.finish_handoff_launch(
                pending_id,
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
            return;
        };

        let doc_path_for_task = full_doc_path.clone();
        let origin_for_task = origin_label.clone();
        let goal_for_task = goal.clone();
        let cwd_for_task = host_cwd.clone();
        cx.notify();

        HostOps::run_in(
            host,
            window,
            cx,
            move |h| {
                let run_git = |cwd: &std::path::Path, args: &[&str]| {
                    h.git(cwd, args)
                        .ok()
                        .filter(|o| o.success())
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                        .filter(|s| !s.trim().is_empty())
                };
                let (git_status, git_diff_stat) = match cwd_for_task.as_deref() {
                    Some(cwd) => (
                        run_git(cwd, &["status", "--short"]),
                        run_git(cwd, &["diff", "--stat"]),
                    ),
                    None => (None, None),
                };
                let markdown = build_handoff_markdown(&HandoffDocInput {
                    from_baton,
                    to_baton,
                    from_agent: source_agent,
                    to_agent: target_agent,
                    origin_label: &origin_for_task,
                    cwd: cwd_for_task.as_deref(),
                    goal: goal_for_task.as_deref(),
                    summary_markdown: &summary_markdown,
                    git_status: git_status.as_deref(),
                    git_diff_stat: git_diff_stat.as_deref(),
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
                    log::warn!("handoff doc write failed: {err}");
                    window.push_notification(
                        t_fmt(L10nKey::HandoffDocMissing, &[("path", &err)]),
                        cx,
                    );
                }
                app.finish_handoff_launch(
                    pending_id,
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
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_handoff_launch(
        &mut self,
        pending_id: u64,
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
        if self
            .pending_handoff
            .as_ref()
            .is_some_and(|p| p.id == pending_id)
        {
            self.pending_handoff = None;
        }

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

        let guide = build_handoff_guide_prompt(&rel_doc_display, goal.as_deref());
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
                    let deadline = std::time::Instant::now() + HANDOFF_GUIDE_WAIT;
                    loop {
                        let ready = view
                            .read_with(cx, |v, _| v.agent() == Some(target_agent))
                            .unwrap_or(false);
                        if ready {
                            cx.background_executor().timer(HANDOFF_GUIDE_SETTLE).await;
                            let _ = view.read_with(cx, |v, _| v.send_agent_prompt(&guide));
                            break;
                        }
                        if std::time::Instant::now() >= deadline {
                            break;
                        }
                        cx.background_executor().timer(HANDOFF_POLL_INTERVAL).await;
                    }
                })
                .detach();
            }
        }

        self.remember_active_pane(window, cx);
        self.maximized = None;
        let new_tab = Tab::new(Pane::leaf(new_slot));
        let new_tab_id = new_tab.tree_id.get();
        if source_group.is_some() {
            new_tab.group.set(source_group);
        } else {
            spawn_group.seat(&new_tab);
        }

        // Insert right above the source tab so the sidebar shows `[接棒 #N]`
        // directly above `[已交棒]`, matching the relay arrow direction.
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
                src.handed_off = true;
                if src.agent.is_none() {
                    src.agent = source_agent;
                }
            }
            chain.nodes.push(HandoffNode {
                tab_id: new_tab_id,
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
                        baton_index: 1,
                        agent: source_agent,
                        label: origin_short,
                        doc_path: Some(full_doc_path.clone()),
                        goal: None,
                        handed_off: true,
                    },
                    HandoffNode {
                        tab_id: new_tab_id,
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
                    t(L10nKey::HandoffDialogConfirm),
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

        let badge_text = if current.baton_index > 1 {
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
