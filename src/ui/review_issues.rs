use gpui::{AnyElement, App, Context, Entity, Window, div, prelude::*, px};
use gpui_component::{ActiveTheme as _, WindowExt as _, checkbox::Checkbox, h_flex, v_flex};

use super::app::Tty7App;
use super::dialog::{self, Tone};
use super::handoff_prompt::relay_busy;
use super::i18n::{L10nKey as Key, t};
use crate::core::handoff::relay_prompt;
use crate::core::machine::TabId;
use crate::core::review::{IssueStatus, ReviewLink};
use crate::terminal::view::TerminalView;

fn status_key(status: IssueStatus) -> Key {
    match status {
        IssueStatus::Open => Key::ReviewOpen,
        IssueStatus::Sent => Key::ReviewSent,
        IssueStatus::Verified => Key::ReviewVerified,
        IssueStatus::Reopened => Key::ReviewReopened,
        IssueStatus::Unverified => Key::ReviewUnknown,
        IssueStatus::Deferred => Key::ReviewDeferred,
        IssueStatus::Dismissed => Key::ReviewDismissed,
    }
}

impl Tty7App {
    pub(super) fn bound_reviewer(
        &self,
        link: &ReviewLink,
        cx: &App,
    ) -> Option<Entity<TerminalView>> {
        let b = link.binding.as_ref()?;
        self.tabs
            .iter()
            .find(|t| t.tree_id.get() == link.review_tab_id)?
            .pane
            .terminals()
            .into_iter()
            .find(|pane| {
                let v = pane.read(cx);
                v.host_id().0 == b.host_id
                    && Some(v.pane_id) == b.review_pane
                    && v.agent() == Some(link.reviewer_agent)
                    && link.progress.reviewer_session.as_ref().is_none_or(|id| {
                        v.agent_session().and_then(|s| s.session_id).as_ref() == Some(id)
                    })
            })
    }

    pub(super) fn show_review_issues(
        &mut self,
        id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.get(self.active).map(|tab| tab.tree_id.get()) != Some(id) {
            return;
        }
        let handle = cx.focus_handle();
        window.focus(&handle, cx);
        self.review_issues = Some((id, handle));
        cx.notify();
    }

    fn close_review_issues(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.review_issues = None;
        self.focus_active(window, cx);
        cx.notify();
    }

    fn start_recheck(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(link) = self.review_link_for_tab(id) else {
            return;
        };
        if link.progress.checking {
            return;
        }
        let Some(view) = self.bound_reviewer(link, cx) else {
            window.push_notification(t(Key::RelayChanged), cx);
            return;
        };
        if relay_busy(view.read(cx).agent_session().map(|s| s.status)) {
            window.push_notification(t(Key::RelayBusy), cx);
            return;
        }
        if self
            .tabs
            .iter()
            .any(|t| t.tree_id.get() == link.source_tab_id)
            && let Err(key) = self.bound_parent(link, cx)
        {
            window.push_notification(t(key), cx);
            return;
        }
        let Some(path) = link.plan_path.as_ref() else {
            return;
        };
        if view.read(cx).host_id().is_local() && !path.is_file() {
            window.push_notification(t(Key::RelayUnavailable), cx);
            return;
        }
        let path = path.to_string_lossy().to_string();
        let link = self.review_link_for_tab_mut(id).unwrap();
        let Some(prompt) = link.progress.begin_recheck(&path) else {
            return;
        };
        let prompt = relay_prompt(&prompt, &link.result_tag());
        let before = view.read(cx).snapshot_tail_lines(1500);
        self.start_review_plan_watcher(id, view.clone(), before, window, cx);
        self.review_issues = None;
        window.focus(&view.read(cx).focus_handle.clone(), cx);
        view.read(cx).send_agent_prompt(&prompt);
        self.save_session(cx);
        cx.notify();
    }

    pub(super) fn render_review_issues(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (id, handle) = self.review_issues.as_ref()?;
        let id = *id;
        if self.tabs.get(self.active)?.tree_id.get() != id {
            return None;
        }
        let link = self.review_link_for_tab(id)?;
        let p = &link.progress;
        let count = p
            .items
            .iter()
            .filter(|i| i.selected && i.status.selectable())
            .count();
        let sent = p
            .items
            .iter()
            .filter(|i| i.status == IssueStatus::Sent)
            .count();
        let legacy = p.items.is_empty() && !p.clean;
        let title = t(Key::ReviewIssues);
        let rungs = dialog::popover_rungs(cx);
        let muted = cx.theme().muted_foreground;
        let accent = cx.theme().accent;
        let rows = p.items.iter().enumerate().map(|(index, item)| {
            let status = item.status;
            let can_select = status.selectable() && !p.checking;
            let label = format!("R{} · {}", item.number, item.priority);
            let actions = if status.selectable() {
                vec![
                    (Key::ReviewDefer, IssueStatus::Deferred),
                    (Key::ReviewDismiss, IssueStatus::Dismissed),
                ]
            } else {
                vec![(Key::ReviewReopen, IssueStatus::Open)]
            };
            v_flex()
                .flex_none()
                .gap(px(6.))
                .py(px(10.))
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    h_flex()
                        .gap(px(10.))
                        .when(can_select, |row| {
                            row.child(
                                div()
                                    .id(("issue-select-container", index))
                                    .debug_selector(move || format!("issue-select-{index}"))
                                    .child(
                                        Checkbox::new(("issue-select", index))
                                            .checked(item.selected)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(link) = this.review_link_for_tab_mut(id)
                                                    && !link.progress.checking
                                                    && let Some(i) =
                                                        link.progress.items.get_mut(index)
                                                    && i.status.selectable()
                                                {
                                                    i.selected = !i.selected;
                                                    cx.notify();
                                                }
                                            })),
                                    ),
                            )
                        })
                        .child(div().font_weight(gpui::FontWeight::MEDIUM).child(label))
                        .child(
                            div()
                                .text_color(if status == IssueStatus::Verified {
                                    cx.theme().success
                                } else {
                                    muted
                                })
                                .child(t(status_key(status))),
                        )
                        .child(div().flex_1())
                        .when(!p.checking, |row| {
                            row.children(actions.into_iter().enumerate().map(|(n, (key, next))| {
                                div()
                                    .id(("issue-action", index * 2 + n))
                                    .debug_selector(move || format!("issue-action-{index}-{n}"))
                                    .text_color(muted)
                                    .cursor_pointer()
                                    .hover(|s| s.text_color(accent))
                                    .child(t(key))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(link) = this.review_link_for_tab_mut(id)
                                            && !link.progress.checking
                                            && let Some(i) = link.progress.items.get_mut(index)
                                        {
                                            i.status = next;
                                            i.selected = false;
                                            this.save_session(cx);
                                            cx.notify();
                                        }
                                    }))
                            }))
                        }),
                )
                .child(item.title.clone())
                .when(!item.evidence.is_empty(), |row| {
                    row.child(div().text_color(muted).child(item.evidence.clone()))
                })
        });
        let footer = dialog::footer(cx)
            .child(dialog::button(
                "issues-close",
                t(Key::Close),
                Tone::Secondary,
                true,
                rungs,
                cx,
                cx.listener(|this, _, window, cx| this.close_review_issues(window, cx)),
            ))
            .when(p.checking, |bar| {
                bar.child(dialog::button(
                    "issues-stop",
                    t(Key::ReviewStop),
                    Tone::Secondary,
                    true,
                    rungs,
                    cx,
                    cx.listener(move |this, _, _, cx| {
                        if let Some(link) = this.review_link_for_tab_mut(id) {
                            link.progress.checking = false;
                            this.pending_review_plans.remove(&id);
                            this.save_session(cx);
                            cx.notify();
                        }
                    }),
                ))
                .child(dialog::button(
                    "issues-refresh",
                    t(Key::ReviewCollect),
                    Tone::Primary,
                    true,
                    rungs,
                    cx,
                    cx.listener(move |this, _, window, cx| {
                        this.refresh_review_issues(id, window, cx)
                    }),
                ))
            })
            .when(!p.checking && sent > 0, |bar| {
                bar.child(
                    dialog::button(
                        "issues-recheck",
                        format!("{} ({sent})", t(Key::ReviewRecheck)),
                        Tone::Secondary,
                        true,
                        rungs,
                        cx,
                        cx.listener(move |this, _, window, cx| this.start_recheck(id, window, cx)),
                    )
                    .debug_selector(|| "issues-recheck".into()),
                )
            })
            .when(!p.checking && !p.clean, |bar| {
                bar.child(
                    dialog::button(
                        "issues-send",
                        if legacy {
                            t(Key::ReviewSendAll).into()
                        } else {
                            format!("{} ({count})", t(Key::ReviewSendSelected))
                        },
                        Tone::Primary,
                        legacy || count > 0,
                        rungs,
                        cx,
                        cx.listener(move |this, _, window, cx| {
                            this.deliver_review_plan_to_parent(id, window, cx)
                        }),
                    )
                    .debug_selector(|| "issues-send".into()),
                )
            });
        let card = dialog::card("review-issues", title, 660., cx)
            .max_w(gpui::relative(0.94))
            .max_h(gpui::relative(0.85))
            .child(dialog::header(title, cx))
            .child(
                dialog::body()
                    .id("review-issue-list")
                    .min_h_0()
                    .overflow_y_scroll()
                    .text_size(px(13.))
                    .child(div().text_color(muted).child(t(if p.clean {
                        Key::ReviewClean
                    } else if legacy {
                        Key::ReviewUnstructured
                    } else if p.checking {
                        Key::ReviewChecking
                    } else {
                        Key::ReviewSelectionHint
                    })))
                    .when_some(p.latest_report.clone(), |body, path| {
                        body.child(
                            div()
                                .id("review-latest")
                                .cursor_pointer()
                                .text_color(accent)
                                .child(t(Key::ReviewLatest))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.close_review_issues(window, cx);
                                    this.open_review_doc(path.clone(), window, cx);
                                })),
                        )
                    })
                    .children(rows),
            )
            .child(footer);
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .track_focus(handle)
                .on_key_down(cx.listener(|this, e: &gpui::KeyDownEvent, window, cx| {
                    if e.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.close_review_issues(window, cx);
                    }
                }))
                .bg(crate::ui::presets::scrim_fill(cx))
                .flex()
                .items_center()
                .justify_center()
                .child(card)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::cli_agent::CLIAgent;
    use crate::core::review::{ReviewBinding, ReviewProgress, ReviewScope};
    use crate::daemon::protocol::{ClientMsg, DaemonMsg};
    use std::time::{Duration, Instant};

    fn input(stream: &mut crate::daemon::transport::Stream) -> String {
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        loop {
            if let ClientMsg::Input(bytes) = ClientMsg::read(stream).unwrap() {
                return String::from_utf8(bytes).unwrap();
            }
        }
    }

    #[gpui::test]
    fn selected_fix_returns_to_the_original_reviewer(cx: &mut gpui::TestAppContext) {
        let (app, mut vcx, mut streams) = crate::ui::app::test_window::harness_with_tabs(cx, 2);
        let dir = tempfile::tempdir().unwrap();
        let plan = dir.path().join("test-plan.md");
        let body = "R1 | P0 | race\nR2 | P1 | other";
        std::fs::write(&plan, body).unwrap();
        for (stream, agent) in streams.iter_mut().zip([CLIAgent::Codex, CLIAgent::Claude]) {
            DaemonMsg::Agent(Some(agent)).encode(stream).unwrap();
        }
        let id = app.update(&mut vcx, |app, cx| {
            let parent = app.tabs[0].pane.terminals()[0].read(cx);
            let id = app.tabs[1].tree_id.get();
            app.review_links.push(ReviewLink {
                id: "abc".into(),
                source_tab_id: app.tabs[0].tree_id.get(),
                review_tab_id: id,
                binding: Some(ReviewBinding {
                    host_id: parent.host_id().0,
                    source_pane: 1,
                    source_cwd: parent.host_cwd(),
                    source_session: None,
                    review_pane: Some(2),
                }),
                source_agent: Some(CLIAgent::Codex),
                reviewer_agent: CLIAgent::Claude,
                source_label: "parent".into(),
                scope: ReviewScope::Recent,
                focus: None,
                context_path: dir.path().join("test-context.md"),
                plan_path: Some(plan.clone()),
                progress: ReviewProgress::from_report(body, None),
                created_at: 1,
            });
            app.active = 1;
            cx.notify();
            id
        });
        let click = |vcx: &mut gpui::VisualTestContext, name: &'static str| {
            vcx.run_until_parked();
            let bounds = vcx
                .debug_bounds(name)
                .unwrap_or_else(|| panic!("missing {name}"));
            vcx.simulate_click(bounds.center(), gpui::Modifiers::none());
            vcx.run_until_parked();
        };
        click(&mut vcx, "review-banner-send-back");
        click(&mut vcx, "issue-action-1-0");
        click(&mut vcx, "issue-select-0");
        click(&mut vcx, "issues-send");
        let fix = input(&mut streams[0]);
        assert!(fix.contains("R1") && !fix.contains("R2"));
        app.update_in(&mut vcx, |app, window, cx| {
            assert_eq!(app.active, 0);
            assert_eq!(
                app.review_links[0].progress.items[0].status,
                IssueStatus::Sent
            );
            app.activate(1, window, cx);
        });
        click(&mut vcx, "review-banner-send-back");
        click(&mut vcx, "issues-recheck");
        let prompt = input(&mut streams[1]);
        assert!(prompt.contains("<abc-check-1>"));
        DaemonMsg::Output(b"<abc-check-1>\r\nR1 | PASS | tested\r\n</abc-check-1>\r\n".to_vec())
            .encode(&mut streams[1])
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            vcx.run_until_parked();
            if app.update(&mut vcx, |app, cx| {
                app.tabs[1].pane.terminals()[0]
                    .read(cx)
                    .snapshot_tail_lines(30)
                    .join("")
                    .contains("</abc-check-1>")
            }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        app.update_in(&mut vcx, |app, window, cx| {
            app.refresh_review_issues(id, window, cx)
        });
        while Instant::now() < deadline {
            vcx.run_until_parked();
            if app.update(&mut vcx, |app, _| !app.review_links[0].progress.checking) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        app.update(&mut vcx, |app, _| {
            let p = &app.review_links[0].progress;
            assert_eq!(p.items[0].status, IssueStatus::Verified);
            assert_eq!(p.items[1].status, IssueStatus::Deferred);
            assert!(p.latest_report.as_ref().unwrap().is_file());
        });
        assert_eq!(std::fs::read_to_string(plan).unwrap(), body);
        let task = app.update(&mut vcx, |app, cx| {
            let parent = &app.tabs[0];
            app.task_source(parent.tree_id.get(), parent.pane.terminals()[0].read(cx))
        });
        let host = tty7_core::host::local::LocalHost::new();
        let (next, _) = task.render(&*host, Some("next"));
        assert!(next.contains("[abc/R2] 暂缓"));
        assert!(!next.contains("[abc/R1]"));
    }
}
