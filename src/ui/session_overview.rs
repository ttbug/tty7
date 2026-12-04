//! Mission Control session card overview triggered from the sidebar session count.

use std::path::Path;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, Context, FontWeight, Hsla, MouseButton, ScrollHandle,
    SharedString, Window, div, ease_out_quint, prelude::*, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::core::cli_agent::{AgentStatus, CLIAgent};
use crate::terminal::element::{PreviewCache, TerminalPreviewElement, new_preview_cache};
use crate::terminal::view::TerminalView;
use crate::ui::app::{Tab, Tty7App};
use crate::ui::i18n::{L10nKey, t, t_fmt};
use crate::ui::tab_sidebar::working_matrix_spinner;

const REFRESH_INTERVAL: Duration = Duration::from_millis(300);
const OPEN_ANIM_MS: u64 = 140;

pub(crate) struct SessionOverviewState {
    pub(crate) selected: usize,
    pub(crate) generation: u64,
    pub(crate) focus_handle: gpui::FocusHandle,
    pub(crate) scroll_handle: ScrollHandle,
    pub(crate) preview_cache: PreviewCache,
}

#[derive(Clone)]
struct OverviewCardItem {
    tab_index: usize,
    is_active: bool,
    asleep: bool,
    agent: Option<CLIAgent>,
    agent_status: Option<AgentStatus>,
    title: String,
    project_branch: Option<String>,
    split_count: usize,
    footer_label: String,
    leaf: Option<gpui::Entity<TerminalView>>,
}

/// Number of card columns for the Mission Control grid, adapting to both card count and terminal area width.
pub(crate) fn overview_columns(area_width: f32, count: usize) -> usize {
    if count <= 1 || area_width < 580. {
        1
    } else if count == 2 || count == 4 {
        2
    } else if count == 3 {
        if area_width >= 960. { 3 } else { 2 }
    } else if count <= 6 {
        if area_width >= 900. { 3 } else { 2 }
    } else if area_width >= 1360. {
        4
    } else if area_width >= 900. {
        3
    } else {
        2
    }
}

/// Card height for the Mission Control grid, adapting to row count and terminal area height.
pub(crate) fn overview_card_height(area_height: f32, count: usize, cols: usize) -> f32 {
    const HEADER_AND_PADDING: f32 = 128.;
    const GRID_GAP: f32 = 16.;
    let rows = count.max(1).div_ceil(cols.max(1));
    let avail_h = (area_height - HEADER_AND_PADDING).max(240.);
    match rows {
        1 => avail_h.clamp(320., 560.),
        2 => ((avail_h - GRID_GAP) / 2.).clamp(230., 380.),
        _ => ((avail_h - GRID_GAP * 2.) / 3.).clamp(210., 300.),
    }
}

/// Grid navigation helper for arrow keys and Tab/Shift+Tab.
pub(crate) fn step_overview_selection(
    current: usize,
    count: usize,
    cols: usize,
    key: &str,
    shift: bool,
) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let cols = cols.max(1);
    let current = current.min(count - 1);
    let next = match key {
        "right" => (current + 1).min(count - 1),
        "left" => current.saturating_sub(1),
        "down" => {
            if current + cols < count {
                current + cols
            } else {
                current
            }
        }
        "up" => current.saturating_sub(cols),
        "tab" => {
            if shift {
                (current + count - 1) % count
            } else {
                (current + 1) % count
            }
        }
        _ => return None,
    };
    Some(next)
}

/// Formats the card header's right-side `project · branch` pill label.
pub(crate) fn format_card_project_branch(
    project: Option<&str>,
    branch: Option<&str>,
) -> Option<String> {
    let project = project.map(str::trim).filter(|s| !s.is_empty());
    let branch = branch.map(str::trim).filter(|s| !s.is_empty());
    match (project, branch) {
        (Some(p), Some(b)) if p == b => Some(p.to_string()),
        (Some(p), Some(b)) => Some(format!("{p} · {b}")),
        (Some(p), None) => Some(p.to_string()),
        (None, Some(b)) => Some(b.to_string()),
        (None, None) => None,
    }
}

/// Extracts a concise footer label from the pane's shell path or agent.
pub(crate) fn format_shell_program_label(program: Option<&str>, agent: Option<CLIAgent>) -> String {
    if let Some(prog) = program.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(name) = Path::new(prog).file_name().and_then(|s| s.to_str())
            && !name.is_empty()
        {
            return name.to_string();
        }
        return prog.to_string();
    }
    agent
        .map(|a| a.display_name().to_string())
        .unwrap_or_else(|| "shell".to_string())
}

fn session_card_title(
    app: &Tty7App,
    tab: &Tab,
    tab_index: usize,
    agent: Option<CLIAgent>,
    window: &Window,
    cx: &gpui::App,
) -> String {
    let raw_title = app.full_tab_label(tab, Some(window), cx);
    let raw_title = if agent.is_some() {
        let (view, _) = tab.label_view(Some(window), cx);
        let session_title = tab
            .title_leaf(Some(window), cx)
            .and_then(|leaf| leaf.read(cx).agent_title().map(str::to_string));
        crate::ui::tab_sidebar::agent_task_summary(&view, raw_title, session_title.as_deref())
    } else {
        raw_title
    };
    raw_title.unwrap_or_else(|| {
        if agent.is_some() {
            t(L10nKey::WindowUntitled).to_string()
        } else {
            t_fmt(
                L10nKey::TabUnnamedShell,
                &[("n", &(tab_index + 1).to_string())],
            )
        }
    })
}

fn folder_basename(path: Option<&Path>) -> Option<String> {
    path.and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn digit_key_index(key: &str) -> Option<usize> {
    match key {
        "1" => Some(0),
        "2" => Some(1),
        "3" => Some(2),
        "4" => Some(3),
        "5" => Some(4),
        "6" => Some(5),
        "7" => Some(6),
        "8" => Some(7),
        "9" => Some(8),
        _ => None,
    }
}

impl Tty7App {
    pub(crate) fn toggle_session_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_overview.is_some() {
            self.close_session_overview(window, cx);
        } else {
            self.open_session_overview(window, cx);
        }
    }

    pub(crate) fn open_session_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.agent_wheel = None;
        self.session_overview_gen = self.session_overview_gen.wrapping_add(1);
        let generation = self.session_overview_gen;

        let visual = self.visual_tabs_with_project(cx);
        let selected = visual
            .iter()
            .position(|&(idx, _)| idx == self.active)
            .unwrap_or(0);

        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);

        self.session_overview = Some(SessionOverviewState {
            selected,
            generation,
            focus_handle,
            scroll_handle: ScrollHandle::new(),
            preview_cache: new_preview_cache(),
        });

        if !cfg!(test) {
            cx.spawn_in(window, async move |this, cx| {
                loop {
                    cx.background_executor().timer(REFRESH_INTERVAL).await;
                    let keep_going = this
                        .update_in(cx, |app, window, cx| {
                            let same = app
                                .session_overview
                                .as_ref()
                                .is_some_and(|s| s.generation == generation);
                            if !same {
                                return false;
                            }
                            if window.is_window_active() {
                                cx.notify();
                            }
                            true
                        })
                        .unwrap_or(false);
                    if !keep_going {
                        break;
                    }
                }
            })
            .detach();
        }

        cx.notify();
    }

    pub(crate) fn close_session_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_overview.take().is_some() {
            self.focus_active(window, cx);
            cx.notify();
        }
    }

    pub(crate) fn activate_session_overview_card(
        &mut self,
        tab_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session_overview = None;
        if tab_index < self.tabs.len() {
            self.activate(tab_index, window, cx);
        }
        // Always restore terminal focus even if `tab_index == self.active`
        // (where `activate` exits early).
        self.focus_active(window, cx);
        cx.notify();
    }

    fn overview_cards(&self, window: &Window, cx: &gpui::App) -> Vec<OverviewCardItem> {
        self.visual_tabs_with_project(cx)
            .into_iter()
            .filter_map(|(tab_index, section_name)| {
                let tab = self.tabs.get(tab_index)?;
                Some(self.build_overview_card_item(tab_index, tab, section_name, window, cx))
            })
            .collect()
    }

    fn build_overview_card_item(
        &self,
        tab_index: usize,
        tab: &Tab,
        section_name: Option<String>,
        window: &Window,
        cx: &gpui::App,
    ) -> OverviewCardItem {
        let leaf = tab.title_leaf(Some(window), cx);
        let asleep = tab.is_asleep();
        let agent = tab.agent(cx).or_else(|| tab.asleep_agent());
        let agent_status = (!asleep).then(|| tab.agent_status(cx)).flatten();
        let title = session_card_title(self, tab, tab_index, agent, window, cx);
        let cwd_name = leaf
            .as_ref()
            .and_then(|l| folder_basename(l.read(cx).cwd().as_deref()))
            .or_else(|| {
                tab.asleep
                    .as_ref()
                    .and_then(|a| a.view.cwd.as_deref().map(Path::new))
                    .and_then(|p| folder_basename(Some(p)))
            });
        let project = section_name.or(cwd_name);
        let branch = tab.git_status(Some(window), cx).map(|g| g.branch);
        let project_branch = format_card_project_branch(project.as_deref(), branch.as_deref());
        let shell_program = leaf
            .as_ref()
            .and_then(|l| l.read(cx).shell_spec().map(|s| s.program));
        let footer_label = format_shell_program_label(shell_program.as_deref(), agent);
        let split_count = tab.pane.leaves().len();

        OverviewCardItem {
            tab_index,
            is_active: tab_index == self.active,
            asleep,
            agent,
            agent_status,
            title,
            project_branch,
            split_count,
            footer_label,
            leaf,
        }
    }

    fn render_overview_card(
        &self,
        card_idx: usize,
        card: &OverviewCardItem,
        selected: bool,
        card_height: f32,
        cache: PreviewCache,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let dark = cx.theme().background.l < 0.5;
        let card_bg: Hsla = if dark {
            cx.theme().background.blend(gpui::white().opacity(0.03))
        } else {
            cx.theme().background.blend(gpui::black().opacity(0.02))
        };
        let header_bg: Hsla = if dark {
            cx.theme().background.blend(gpui::white().opacity(0.05))
        } else {
            cx.theme().muted.opacity(0.55)
        };
        let border_color = if selected {
            cx.theme().primary.opacity(0.85)
        } else if card.is_active {
            cx.theme().primary.opacity(0.50)
        } else {
            cx.theme().border.opacity(0.65)
        };
        let pill_bg = cx.theme().primary.opacity(if dark { 0.16 } else { 0.12 });
        let pill_border = cx.theme().primary.opacity(0.32);
        let pill_fg = cx.theme().primary;

        let icon_el: AnyElement = if let Some(path) = card.agent.and_then(|a| a.colour_icon_path())
        {
            gpui::img(path)
                .flex_shrink_0()
                .size(px(15.))
                .into_any_element()
        } else {
            gpui::svg()
                .path(card.agent.map_or("icons/terminal.svg", |a| a.icon_path()))
                .flex_shrink_0()
                .size(px(15.))
                .text_color(fg.opacity(0.85))
                .into_any_element()
        };

        let status_el: Option<AnyElement> = match card.agent_status {
            Some(AgentStatus::Working) => Some(working_matrix_spinner(
                self.sidebar_tree_pulse.clone(),
                cx.theme().accent,
                move || format!("overview-working-spinner-{card_idx}"),
            )),
            Some(AgentStatus::Waiting) => Some(
                div()
                    .flex_shrink_0()
                    .size(px(7.))
                    .rounded_full()
                    .bg(cx.theme().warning)
                    .into_any_element(),
            ),
            Some(AgentStatus::Done) => Some(
                div()
                    .flex_shrink_0()
                    .size(px(7.))
                    .rounded_full()
                    .bg(cx.theme().success)
                    .into_any_element(),
            ),
            Some(AgentStatus::Idle) | None => None,
        };

        let body_el: AnyElement = if card.asleep {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(muted)
                .child(t(L10nKey::OverviewTabAsleep))
                .into_any_element()
        } else if let Some(leaf) = card.leaf.clone() {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .px(px(14.))
                .py(px(12.))
                .overflow_hidden()
                .child(TerminalPreviewElement::new(leaf, cache))
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(muted)
                .child(t(L10nKey::OverviewTabConnecting))
                .into_any_element()
        };

        let tab_index = card.tab_index;
        let hover_border = cx.theme().primary.opacity(0.9);
        v_flex()
            .id(("session-overview-card", card_idx))
            .debug_selector(move || format!("session-overview-card-{card_idx}"))
            .flex_1()
            .min_w_0()
            .h(px(card_height))
            .rounded(px(12.))
            .border_1()
            .border_color(border_color)
            .bg(card_bg)
            .overflow_hidden()
            .cursor_pointer()
            .hover(move |s| s.border_color(hover_border))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.activate_session_overview_card(tab_index, window, cx);
            }))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h(px(40.))
                    .w_full()
                    .px(px(14.))
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .bg(header_bg)
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.45))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.))
                            .child(icon_el)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(fg)
                                    .child(card.title.clone()),
                            )
                            .when_some(status_el, |row, dot| row.child(dot))
                            .when(card.split_count > 1, |row| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(muted.opacity(0.14))
                                        .text_size(px(10.5))
                                        .text_color(muted)
                                        .child(t_fmt(
                                            L10nKey::OverviewSplitCount,
                                            &[("n", &card.split_count.to_string())],
                                        )),
                                )
                            }),
                    )
                    .when_some(card.project_branch.clone(), |hdr, label| {
                        hdr.child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(220.))
                                .truncate()
                                .px(px(8.))
                                .py(px(2.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(pill_border)
                                .bg(pill_bg)
                                .text_size(px(11.5))
                                .text_color(pill_fg)
                                .child(label),
                        )
                    }),
            )
            .child(body_el)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h(px(34.))
                    .w_full()
                    .px(px(14.))
                    .items_center()
                    .justify_between()
                    .border_t_1()
                    .border_color(cx.theme().border.opacity(0.35))
                    .text_size(px(11.5))
                    .text_color(muted)
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                gpui::svg()
                                    .path("icons/terminal.svg")
                                    .flex_shrink_0()
                                    .size(px(12.))
                                    .text_color(muted),
                            )
                            .child(card.footer_label.clone()),
                    )
                    .child(t(L10nKey::OverviewEnterHint)),
            )
            .into_any_element()
    }

    pub(crate) fn render_session_overview_overlay(
        &self,
        area_width: f32,
        area_height: f32,
        top_pad: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = self.session_overview.as_ref()?;
        let cards = self.overview_cards(window, cx);
        let count = cards.len();
        let selected = if count > 0 {
            state.selected.min(count - 1)
        } else {
            0
        };
        let cols = overview_columns(area_width, count);
        let card_height = overview_card_height(area_height, count, cols);

        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let dark = cx.theme().background.l < 0.5;
        let backdrop_bg = crate::ui::theme::overlay_background(cx);
        let cache = state.preview_cache.clone();
        let focus_handle = state.focus_handle.clone();
        let generation = state.generation;
        let tab_indices: Vec<usize> = cards.iter().map(|c| c.tab_index).collect();
        let single_max_w = (area_width * 0.92).clamp(520., 960.);

        let mut grid = v_flex()
            .id("session-overview-grid")
            .track_scroll(&state.scroll_handle)
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .gap(px(16.))
            .pb(px(12.));

        for (row_idx, chunk) in cards.chunks(cols).enumerate() {
            let mut row = h_flex().flex_shrink_0().w_full().gap(px(16.));
            if count == 1 {
                row = row.justify_center();
            }
            for (offset, card) in chunk.iter().enumerate() {
                let card_idx = row_idx * cols + offset;
                let card_el = self.render_overview_card(
                    card_idx,
                    card,
                    card_idx == selected,
                    card_height,
                    cache.clone(),
                    cx,
                );
                if count == 1 {
                    row = row.child(div().w_full().max_w(px(single_max_w)).child(card_el));
                } else {
                    row = row.child(card_el);
                }
            }
            if count > 1 && chunk.len() < cols {
                for _ in chunk.len()..cols {
                    row = row.child(div().flex_1().min_w_0());
                }
            }
            grid = grid.child(row);
        }

        let button_bg = if dark {
            cx.theme().background.blend(gpui::white().opacity(0.06))
        } else {
            cx.theme().secondary
        };
        let button_hover = if dark {
            cx.theme().background.blend(gpui::white().opacity(0.11))
        } else {
            cx.theme().secondary.blend(gpui::black().opacity(0.05))
        };

        let content = v_flex()
            .size_full()
            .px(px(24.))
            .pt(px(top_pad))
            .pb(px(20.))
            .gap(px(16.))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .items_start()
                    .justify_between()
                    .gap(px(16.))
                    .child(
                        v_flex()
                            .gap(px(6.))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .child(
                                        div()
                                            .text_size(px(20.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(fg)
                                            .child(t(L10nKey::OverviewTitle)),
                                    )
                                    .child(
                                        div()
                                            .px(px(9.))
                                            .py(px(2.))
                                            .rounded(px(6.))
                                            .border_1()
                                            .border_color(border.opacity(0.65))
                                            .bg(muted.opacity(0.12))
                                            .text_size(px(12.))
                                            .text_color(muted)
                                            .child(t_fmt(
                                                L10nKey::OverviewActiveSessions,
                                                &[("n", &count.to_string())],
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(muted)
                                    .child(t(L10nKey::OverviewSubtitle)),
                            ),
                    )
                    .child(
                        h_flex()
                            .id("session-overview-close")
                            .debug_selector(|| "session-overview-close".into())
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(8.))
                            .px(px(12.))
                            .py(px(7.))
                            .rounded(px(8.))
                            .border_1()
                            .border_color(border.opacity(0.7))
                            .bg(button_bg)
                            .text_size(px(12.5))
                            .text_color(fg)
                            .cursor_pointer()
                            .hover(move |s| s.bg(button_hover))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_session_overview(window, cx);
                            }))
                            .child(t(L10nKey::OverviewReturnButton))
                            .child(
                                div()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .border_1()
                                    .border_color(border.opacity(0.65))
                                    .bg(muted.opacity(0.14))
                                    .text_size(px(11.))
                                    .text_color(muted)
                                    .child("Esc"),
                            ),
                    ),
            )
            .child(grid)
            .with_animation(
                SharedString::from(format!("session-overview-open-{generation}")),
                Animation::new(Duration::from_millis(OPEN_ANIM_MS)).with_easing(ease_out_quint()),
                |el, delta| el.opacity(0.25 + 0.75 * delta),
            );

        Some(
            div()
                .id("session-overview-overlay")
                .debug_selector(|| "session-overview-overlay".into())
                .track_focus(&focus_handle)
                .absolute()
                .inset_0()
                .occlude()
                .bg(backdrop_bg)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_key_down(
                    cx.listener(move |this, ev: &gpui::KeyDownEvent, window, cx| {
                        let key = ev.keystroke.key.as_str();
                        let mods = ev.keystroke.modifiers;
                        if key == "escape" {
                            cx.stop_propagation();
                            this.close_session_overview(window, cx);
                            return;
                        }
                        if !mods.control && !mods.alt && !mods.platform {
                            if key == "enter" || key == "space" {
                                cx.stop_propagation();
                                if let Some(&tab_index) = tab_indices.get(selected) {
                                    this.activate_session_overview_card(tab_index, window, cx);
                                }
                                return;
                            }
                            if let Some(digit_idx) = digit_key_index(key)
                                && let Some(&tab_index) = tab_indices.get(digit_idx)
                            {
                                cx.stop_propagation();
                                this.activate_session_overview_card(tab_index, window, cx);
                                return;
                            }
                        }
                        if let Some(next) =
                            step_overview_selection(selected, count, cols, key, mods.shift)
                        {
                            cx.stop_propagation();
                            if let Some(state) = this.session_overview.as_mut()
                                && state.selected != next
                            {
                                state.selected = next;
                                cx.notify();
                            }
                        }
                    }),
                )
                .child(content)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::grid::Dimensions as _;
    use gpui::TestAppContext;

    use crate::ui::app::test_window::harness_with_tabs;

    #[test]
    fn overview_columns_scales_with_viewport_and_card_count() {
        assert_eq!(overview_columns(1200., 1), 1);
        assert_eq!(overview_columns(1200., 2), 2);
        assert_eq!(overview_columns(1100., 3), 3);
        assert_eq!(overview_columns(800., 3), 2);
        assert_eq!(overview_columns(1200., 4), 2);
        assert_eq!(overview_columns(1100., 6), 3);
        assert_eq!(overview_columns(1400., 8), 4);
        assert_eq!(overview_columns(1100., 8), 3);
        assert_eq!(overview_columns(520., 4), 1);
    }

    #[test]
    fn overview_card_height_adapts_to_row_count() {
        let single_row = overview_card_height(800., 2, 2);
        let two_rows = overview_card_height(800., 4, 2);
        let three_rows = overview_card_height(800., 7, 3);
        assert!(single_row > two_rows);
        assert!(two_rows >= three_rows);
        assert!((210. ..=560.).contains(&single_row));
        assert!((210. ..=380.).contains(&two_rows));
        assert!((210. ..=300.).contains(&three_rows));
    }

    #[test]
    fn step_overview_selection_navigates_grid_and_wraps_tab() {
        assert_eq!(step_overview_selection(0, 4, 2, "right", false), Some(1));
        assert_eq!(step_overview_selection(0, 4, 2, "down", false), Some(2));
        assert_eq!(step_overview_selection(2, 4, 2, "up", false), Some(0));
        assert_eq!(step_overview_selection(1, 4, 2, "left", false), Some(0));
        assert_eq!(step_overview_selection(3, 4, 2, "tab", false), Some(0));
        assert_eq!(step_overview_selection(0, 4, 2, "tab", true), Some(3));
        assert_eq!(step_overview_selection(2, 3, 2, "down", false), Some(2));
    }

    #[test]
    fn format_card_project_branch_handles_combinations() {
        assert_eq!(
            format_card_project_branch(Some("tty7"), Some("feat/one")),
            Some("tty7 · feat/one".to_string())
        );
        assert_eq!(
            format_card_project_branch(Some("main"), Some("main")),
            Some("main".to_string())
        );
        assert_eq!(
            format_card_project_branch(Some("tty7"), None),
            Some("tty7".to_string())
        );
        assert_eq!(
            format_card_project_branch(None, Some("feat/one")),
            Some("feat/one".to_string())
        );
        assert_eq!(format_card_project_branch(None, None), None);
        assert_eq!(
            format_shell_program_label(Some("/bin/zsh"), None),
            "zsh".to_string()
        );
    }

    #[gpui::test]
    fn clicking_sidebar_sessions_count_opens_overview_and_activates_card_without_resizing_pty(
        cx: &mut TestAppContext,
    ) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);
        app.update(&mut vcx, |app, _| {
            app.tabs[0].name = Some("重构终端总览".into());
        });
        vcx.run_until_parked();

        let sizes_before: Vec<(usize, usize)> = app.update(&mut vcx, |app, cx| {
            app.tabs
                .iter()
                .map(|tab| {
                    let leaf = tab
                        .pane
                        .first_leaf()
                        .and_then(|s| s.terminal().cloned())
                        .expect("tab has terminal leaf");
                    let term = leaf.read(cx).terminal.term.lock();
                    (term.columns(), term.screen_lines())
                })
                .collect()
        });

        let btn = vcx
            .debug_bounds("sidebar-sessions-count")
            .expect("sidebar session count button should render");
        vcx.simulate_click(btn.center(), gpui::Modifiers::none());
        vcx.run_until_parked();

        let overlay_bounds = vcx
            .debug_bounds("session-overview-overlay")
            .expect("overview overlay should render");
        let sidebar_btn = vcx
            .debug_bounds("sidebar-sessions-count")
            .expect("sidebar session count stays visible while overview is open");
        assert!(
            overlay_bounds.left() >= sidebar_btn.right(),
            "overview should sit in the right terminal area without covering the sidebar"
        );
        assert!(vcx.debug_bounds("sidebar-tab-row-0").is_some());
        assert!(vcx.debug_bounds("session-overview-card-0").is_some());
        assert!(vcx.debug_bounds("session-overview-card-1").is_some());
        assert!(vcx.debug_bounds("session-overview-close").is_some());

        let sizes_open: Vec<(usize, usize)> = app.update_in(&mut vcx, |app, window, cx| {
            assert!(app.session_overview.is_some());
            let cards = app.overview_cards(window, cx);
            assert_eq!(cards[0].title, "重构终端总览");
            app.tabs
                .iter()
                .map(|tab| {
                    let leaf = tab
                        .pane
                        .first_leaf()
                        .and_then(|s| s.terminal().cloned())
                        .expect("tab has terminal leaf");
                    let term = leaf.read(cx).terminal.term.lock();
                    (term.columns(), term.screen_lines())
                })
                .collect()
        });
        assert_eq!(sizes_open, sizes_before, "overview must not resize PTYs");

        let card1 = vcx
            .debug_bounds("session-overview-card-1")
            .expect("second card should render");
        vcx.simulate_click(card1.center(), gpui::Modifiers::none());
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            assert!(app.session_overview.is_none());
            assert_eq!(app.active, 1);
        });

        // Re-open and click a row in the visible left sidebar to close overview and switch tabs.
        let btn = vcx
            .debug_bounds("sidebar-sessions-count")
            .expect("sidebar session count button should render");
        vcx.simulate_click(btn.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("session-overview-overlay").is_some());

        let row0 = vcx
            .debug_bounds("sidebar-tab-row-0")
            .expect("sidebar row 0 stays clickable");
        vcx.simulate_click(row0.center(), gpui::Modifiers::none());
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            assert!(app.session_overview.is_none());
            assert_eq!(app.active, 0);
        });

        // Re-open and close via the top-right return button.
        let btn = vcx
            .debug_bounds("sidebar-sessions-count")
            .expect("sidebar session count button should render");
        vcx.simulate_click(btn.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("session-overview-overlay").is_some());

        let close_btn = vcx
            .debug_bounds("session-overview-close")
            .expect("return button should render");
        vcx.simulate_click(close_btn.center(), gpui::Modifiers::none());
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            assert!(app.session_overview.is_none());
        });
    }
}
