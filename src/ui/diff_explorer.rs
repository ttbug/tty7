//! Three-pane Files & Diff workspace opened from a project group's sidebar row.
//!
//! Layout:
//! 1. Left: existing project/session sidebar (`tab_sidebar`).
//! 2. Middle: resizable explorer with `Changes | Files` tabs (`Uncommitted | Branch`
//!    changed-file tree or full project file browser).
//! 3. Right: Diff viewer (`diff_overlay`) or built-in Code Editor (`code_editor`),
//!    sharing the full area to the right of the left sidebar.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, Bounds, Context, FontWeight, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, SharedString, Window, canvas, div, prelude::*, px, rems,
};
use gpui_component::{
    ActiveTheme as _, Icon, IconName, InteractiveElementExt as _, h_flex, v_flex,
};
use std::cell::Cell as StdCell;
use std::rc::Rc;

use crate::core::config::DocumentLayout;
use crate::core::git::status::DecoStatus;
use crate::terminal::git_diff::{DiffSnapshot, DiffSource};
use crate::ui::app::{CONTENT_INSET, OverlayTop, TITLE_BAR_BORDER, TitleStripRow as _, Tty7App};
use crate::ui::diff_overlay::{
    DiffLoad, DiffOverlayState, HAIRLINE_W, deco_status, diff_overlay_background, hairline, tabular,
};
use crate::ui::document_column::DocumentChrome;
use crate::ui::host_ops::HostId;
use crate::ui::i18n::{L10nKey, t, t_fmt, t_plural};
use crate::ui::right_panel::{
    META, META_MONO, RESIZE_HANDLE_WIDTH, ROW_FILL_RADIUS, ROW_INSET, TEXT, git_badge, info_chip,
};
use crate::ui::scm::status::{status_color, status_glyph};
use crate::ui::scm::tree::{TreeRow, tree_rows};

pub(crate) const EXPLORER_DEFAULT_W: f32 = 256.;
pub(crate) const EXPLORER_MIN_W: f32 = 190.;
pub(crate) const EXPLORER_MAX_W: f32 = 420.;
const EXPLORER_RIGHT_MIN_W: f32 = 320.;
const EXPLORER_ROW_H: f32 = 26.;
const EXPLORER_INDENT: f32 = 14.;
const EXPLORER_TAB_ROW_H: f32 = 34.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiffExplorerTab {
    Changes,
    Files,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiffExplorerScope {
    Uncommitted,
    Branch,
}

pub(crate) struct DiffExplorerState {
    pub(crate) tab: DiffExplorerTab,
    pub(crate) scope: DiffExplorerScope,
    pub(crate) base_branch: Option<String>,
    pub(crate) base_branch_probed: bool,
    pub(crate) collapsed_dirs: HashSet<String>,
    pub(crate) scroll: gpui::ScrollHandle,
    /// Automatically focuses the first file once when the snapshot lands and
    /// the user has not chosen a file yet.
    pub(crate) auto_focus_pending: bool,
}

impl DiffExplorerState {
    pub(crate) fn new(initial_tab: DiffExplorerTab) -> Self {
        Self {
            tab: initial_tab,
            scope: DiffExplorerScope::Uncommitted,
            base_branch: None,
            base_branch_probed: false,
            collapsed_dirs: HashSet::new(),
            scroll: gpui::ScrollHandle::new(),
            auto_focus_pending: true,
        }
    }
}

struct ChangedEntry<'a> {
    path: &'a str,
    deco: DecoStatus,
    added: u32,
    removed: u32,
}

fn collect_changed_entries(snap: &DiffSnapshot) -> Vec<ChangedEntry<'_>> {
    let mut entries = Vec::with_capacity(snap.files.len() + snap.untracked.len());
    for file in &snap.files {
        entries.push(ChangedEntry {
            path: file.path.as_str(),
            deco: deco_status(file.status),
            added: file.added,
            removed: file.removed,
        });
    }
    for (ix, path) in snap.untracked.iter().enumerate() {
        entries.push(ChangedEntry {
            path: path.as_str(),
            deco: DecoStatus::Untracked,
            added: snap.untracked_lines.get(ix).copied().unwrap_or(0),
            removed: 0,
        });
    }
    entries
}

fn file_leaf_name(path: &str) -> &str {
    let trimmed = path.strip_suffix('/').unwrap_or(path);
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

fn clamped_explorer_width(raw: f32, viewport_w: f32, sidebar_w: f32) -> f32 {
    let max_by_viewport = (viewport_w - sidebar_w - EXPLORER_RIGHT_MIN_W).max(EXPLORER_MIN_W);
    let max_w = EXPLORER_MAX_W.min(max_by_viewport);
    raw.clamp(EXPLORER_MIN_W, max_w)
}

impl Tty7App {
    /// True when the active tab is presenting the three-pane Files & Diff
    /// workspace (left sidebar + middle navigator + right diff/editor).
    pub(crate) fn diff_explorer_active(&self, cx: &gpui::App) -> bool {
        self.document_layout(cx) != DocumentLayout::Dock
            && self
                .tabs
                .get(self.active)
                .and_then(|t| t.diff_overlay.as_ref())
                .is_some_and(|o| o.explorer.is_some())
    }

    /// Whether the active three-pane workspace is opened for the given repo.
    pub(crate) fn diff_explorer_matches(&self, host: HostId, cwd: &Path, cx: &gpui::App) -> bool {
        if !self.diff_explorer_active(cx) {
            return false;
        }
        let Some(overlay) = self
            .tabs
            .get(self.active)
            .and_then(|t| t.diff_overlay.as_ref())
        else {
            return false;
        };
        if overlay.host_id != host {
            return false;
        }
        if overlay.cwd == cwd {
            return true;
        }
        matches!(&overlay.load, DiffLoad::Ready(snap) if snap.root == cwd)
    }

    /// Toggles the three-pane Files & Diff workspace for a sidebar project.
    pub(crate) fn toggle_files_diff_workspace(
        &mut self,
        host: HostId,
        cwd: PathBuf,
        has_diff: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.diff_explorer_matches(host, &cwd, cx) {
            self.close_diff_explorer(window, cx);
            return;
        }
        let initial_tab = if has_diff {
            DiffExplorerTab::Changes
        } else {
            DiffExplorerTab::Files
        };
        // Ensure a fresh explorer state even if a plain diff overlay was open
        // on the same repo/source (otherwise `open_diff_overlay` would toggle
        // it closed).
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.diff_overlay = None;
            tab.document_layout = Some(DocumentLayout::Fill);
        }
        self.open_diff_overlay(host, cwd.clone(), DiffSource::Head, None, window, cx);
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.document_layout = Some(DocumentLayout::Fill);
            if let Some(overlay) = tab.diff_overlay.as_mut() {
                overlay.explorer = Some(DiffExplorerState::new(initial_tab));
            }
            tab.overlay_top = match initial_tab {
                DiffExplorerTab::Changes => OverlayTop::Diff,
                DiffExplorerTab::Files => OverlayTop::Code,
            };
        }
        if initial_tab == DiffExplorerTab::Files {
            if let Some(code) = self.tab_code_mut_or_init() {
                code.visible = true;
            }
        }
        self.spawn_diff_explorer_base_branch_probe(host, cwd, cx);
        cx.notify();
    }

    /// Closes the three-pane Files & Diff workspace and returns to the terminal.
    pub(crate) fn close_diff_explorer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.active;
        let had_explorer = self
            .tabs
            .get(active)
            .and_then(|t| t.diff_overlay.as_ref())
            .is_some_and(|o| o.explorer.is_some());
        if let Some(tab) = self.tabs.get_mut(active) {
            tab.diff_overlay = None;
            if had_explorer && let Some(code) = tab.code.as_mut() {
                code.visible = false;
            }
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Exiting the three-pane workspace when the user clicks a session row in
    /// the left sidebar so the terminal is immediately visible.
    pub(crate) fn exit_diff_explorer_for_tab(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let had_explorer = self
            .tabs
            .get(index)
            .and_then(|t| t.diff_overlay.as_ref())
            .is_some_and(|o| o.explorer.is_some());
        if !had_explorer {
            return;
        }
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.diff_overlay = None;
            if let Some(code) = tab.code.as_mut() {
                code.visible = false;
            }
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    pub(crate) fn set_diff_explorer_tab(
        &mut self,
        next: DiffExplorerTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.active;
        let Some(tab) = self.tabs.get_mut(active) else {
            return;
        };
        let Some(overlay) = tab.diff_overlay.as_mut() else {
            return;
        };
        let Some(explorer) = overlay.explorer.as_mut() else {
            return;
        };
        explorer.tab = next;
        match next {
            DiffExplorerTab::Changes => {
                tab.overlay_top = OverlayTop::Diff;
                let handle = overlay.focus_handle.clone();
                window.focus(&handle, cx);
            }
            DiffExplorerTab::Files => {
                tab.overlay_top = OverlayTop::Code;
                if let Some(code) = self.tab_code_mut_or_init() {
                    code.visible = true;
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn set_diff_explorer_scope(
        &mut self,
        scope: DiffExplorerScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.active;
        let mut need_probe = false;
        let mut need_base_probe: Option<(HostId, PathBuf)> = None;
        {
            let Some(tab) = self.tabs.get_mut(active) else {
                return;
            };
            let Some(overlay) = tab.diff_overlay.as_mut() else {
                return;
            };
            let Some(explorer) = overlay.explorer.as_mut() else {
                return;
            };
            if explorer.scope == scope && explorer.tab == DiffExplorerTab::Changes {
                return;
            }
            explorer.tab = DiffExplorerTab::Changes;
            explorer.scope = scope;
            explorer.auto_focus_pending = true;
            tab.overlay_top = OverlayTop::Diff;

            match scope {
                DiffExplorerScope::Uncommitted => {
                    overlay.source = DiffSource::Head;
                    overlay.reset_for_source_change();
                    need_probe = true;
                }
                DiffExplorerScope::Branch => {
                    if let Some(base) = explorer.base_branch.clone() {
                        overlay.source = DiffSource::Range {
                            base,
                            head: "HEAD".to_string(),
                        };
                        overlay.reset_for_source_change();
                        need_probe = true;
                    } else if !explorer.base_branch_probed {
                        overlay.load = DiffLoad::Loading;
                        overlay.focus = None;
                        need_base_probe = Some((overlay.host_id, overlay.cwd.clone()));
                    } else {
                        overlay.focus = None;
                        overlay.selection = None;
                        overlay.selecting = false;
                    }
                }
            }
            let handle = overlay.focus_handle.clone();
            window.focus(&handle, cx);
        }
        if let Some((host, cwd)) = need_base_probe {
            self.spawn_diff_explorer_base_branch_probe(host, cwd, cx);
        }
        if need_probe {
            self.spawn_diff_probe(cx);
        }
        cx.notify();
    }

    pub(crate) fn select_diff_explorer_file(
        &mut self,
        focus: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.active;
        let Some(tab) = self.tabs.get_mut(active) else {
            return;
        };
        let Some(overlay) = tab.diff_overlay.as_mut() else {
            return;
        };
        if let Some(explorer) = overlay.explorer.as_mut() {
            explorer.tab = DiffExplorerTab::Changes;
            explorer.auto_focus_pending = false;
        }
        if overlay.focus != focus {
            overlay.list.reset(overlay.rows.len());
        }
        overlay.focus = focus;
        overlay.selection = None;
        overlay.selecting = false;
        tab.overlay_top = OverlayTop::Diff;
        let handle = overlay.focus_handle.clone();
        window.focus(&handle, cx);
        cx.notify();
    }

    pub(crate) fn toggle_diff_explorer_dir(&mut self, key: String, cx: &mut Context<Self>) {
        let Some(explorer) = self
            .tabs
            .get_mut(self.active)
            .and_then(|t| t.diff_overlay.as_mut())
            .and_then(|o| o.explorer.as_mut())
        else {
            return;
        };
        if !explorer.collapsed_dirs.remove(&key) {
            explorer.collapsed_dirs.insert(key);
        }
        cx.notify();
    }

    fn spawn_diff_explorer_base_branch_probe(
        &mut self,
        host_id: HostId,
        cwd: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = crate::ui::host_registry::HostRegistry::lookup(cx, host_id) else {
            return;
        };
        let probe_cwd = cwd.clone();
        crate::ui::host_ops::HostOps::run(
            host,
            cx,
            move |h| tty7_core::core::git::default_base_branch(h, &probe_cwd),
            move |app, base, cx| {
                app.install_diff_explorer_base_branch(host_id, &cwd, base, cx);
            },
        );
    }

    fn install_diff_explorer_base_branch(
        &mut self,
        host_id: HostId,
        cwd: &Path,
        base: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let mut probe_active = false;
        let active = self.active;
        for (ix, tab) in self.tabs.iter_mut().enumerate() {
            let Some(overlay) = tab
                .diff_overlay
                .as_mut()
                .filter(|o| o.host_id == host_id && o.cwd == cwd)
            else {
                continue;
            };
            let Some(explorer) = overlay.explorer.as_mut() else {
                continue;
            };
            explorer.base_branch = base.clone();
            explorer.base_branch_probed = true;
            if explorer.scope == DiffExplorerScope::Branch {
                if let Some(ref b) = base {
                    overlay.source = DiffSource::Range {
                        base: b.clone(),
                        head: "HEAD".to_string(),
                    };
                    overlay.reset_for_source_change();
                    if ix == active {
                        probe_active = true;
                    }
                }
            }
        }
        if probe_active {
            self.spawn_diff_probe(cx);
        }
        cx.notify();
    }

    pub(crate) fn diff_explorer_px(&self, window: &Window, cx: &gpui::App) -> f32 {
        let sidebar_w = if self.sidebar_open(cx) {
            self.sidebar_px(window, cx)
        } else {
            0.
        };
        clamped_explorer_width(
            self.diff_explorer_width.get(),
            window.viewport_size().width.as_f32(),
            sidebar_w,
        )
    }

    /// Renders the full middle + right columns of the three-pane workspace.
    pub(crate) fn render_diff_explorer_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.diff_explorer_active(cx) {
            return None;
        }
        let middle = self.render_diff_explorer_sidebar(window, cx)?;
        let right = self.render_diff_explorer_right_pane(window, cx);
        Some(
            h_flex()
                .id("diff-explorer-workspace")
                .when(cfg!(test), |el| {
                    el.debug_selector(|| "diff-explorer-workspace".into())
                })
                .flex_1()
                .min_w_0()
                .h_full()
                .occlude()
                .child(middle)
                .child(right)
                .into_any_element(),
        )
    }

    fn render_diff_explorer_right_pane(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let show_code = self
            .tabs
            .get(self.active)
            .is_some_and(|t| t.overlay_top == OverlayTop::Code)
            && self.code_panel_visible();

        let (bg, content) = if show_code {
            let content = self
                .render_code_overlay(DocumentChrome::Dock, window, cx)
                .unwrap_or_else(|| div().size_full().into_any_element());
            (crate::ui::theme::overlay_background(cx), content)
        } else {
            let content = self
                .render_diff_overlay(DocumentChrome::Dock, window, cx)
                .unwrap_or_else(|| div().size_full().into_any_element());
            (
                diff_overlay_background(
                    cx.try_global::<crate::ui::presets::ActiveBackground>(),
                    cx.theme().background,
                ),
                content,
            )
        };

        div()
            .id("diff-explorer-right")
            .when(cfg!(test), |el| {
                el.debug_selector(|| "diff-explorer-right".into())
            })
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .bg(bg)
            .children(crate::ui::app::overlay_surface_layers(cx))
            .child(content)
            .into_any_element()
    }

    fn render_diff_explorer_sidebar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let active_tab = self
            .tabs
            .get(self.active)?
            .diff_overlay
            .as_ref()?
            .explorer
            .as_ref()?
            .tab;
        let width = self.diff_explorer_px(window, cx);
        let (backing, handle) = self.diff_explorer_resize(window, cx);

        let header = self.render_diff_explorer_tab_bar(active_tab, window, cx);
        let body = match active_tab {
            DiffExplorerTab::Changes => self.render_diff_explorer_changes_body(cx),
            DiffExplorerTab::Files => {
                let files_body = self.render_files_browser_body(window, cx);
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .pt(px(8.))
                    .child(files_body)
                    .into_any_element()
            }
        };

        Some(
            v_flex()
                .id("diff-explorer-middle")
                .when(cfg!(test), |el| {
                    el.debug_selector(|| "diff-explorer-middle".into())
                })
                .relative()
                .flex_none()
                .w(px(width))
                .h_full()
                .bg(crate::ui::theme::workspace_surface_color(cx))
                .border_r(crate::ui::theme::hairline(window))
                .border_color(cx.theme().sidebar_border)
                .child(backing)
                .child(header)
                .child(body)
                .child(handle)
                .into_any_element(),
        )
    }

    fn render_diff_explorer_tab_bar(
        &self,
        active_tab: DiffExplorerTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row = h_flex()
            .id("diff-explorer-tab-bar")
            .flex_none()
            .items_center()
            .gap(px(16.))
            .px(px(CONTENT_INSET));
        let row = if cfg!(target_os = "macos") {
            let row = row.title_strip_row(px(TITLE_BAR_BORDER), hairline(cx));
            crate::ui::app::window_move_gesture(row, "diff-explorer-tab-bar", window, cx)
                .on_double_click(|_, window, _| window.titlebar_double_click())
        } else {
            row.h(px(EXPLORER_TAB_ROW_H))
                .border_b(HAIRLINE_W)
                .border_color(hairline(cx))
        };

        let tab_btn = |id: &'static str,
                       selector: &'static str,
                       label: &'static str,
                       tab: DiffExplorerTab| {
            let selected = active_tab == tab;
            let theme = cx.theme();
            div()
                .id(id)
                .when(cfg!(test), |el| el.debug_selector(move || selector.into()))
                .role(gpui::Role::Tab)
                .aria_selected(selected)
                .relative()
                .h_full()
                .flex()
                .items_center()
                .px(px(2.))
                .cursor_pointer()
                .text_size(rems(TEXT))
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if selected {
                    theme.foreground
                } else {
                    theme.muted_foreground
                })
                .hover(|s| s.text_color(theme.foreground))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_diff_explorer_tab(tab, window, cx);
                }))
                .child(label)
                .when(selected, |d| {
                    d.child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .h(px(2.))
                            .rounded_full()
                            .bg(theme.foreground),
                    )
                })
        };

        row.child(tab_btn(
            "diff-explorer-tab-changes",
            "diff-explorer-tab-changes",
            t(L10nKey::DiffExplorerTabChanges),
            DiffExplorerTab::Changes,
        ))
        .child(tab_btn(
            "diff-explorer-tab-files",
            "diff-explorer-tab-files",
            t(L10nKey::DiffExplorerTabFiles),
            DiffExplorerTab::Files,
        ))
        .into_any_element()
    }

    fn render_diff_explorer_changes_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(tab) = self.tabs.get(self.active) else {
            return div().flex_1().into_any_element();
        };
        let Some(overlay) = tab.diff_overlay.as_ref() else {
            return div().flex_1().into_any_element();
        };
        let Some(explorer) = overlay.explorer.as_ref() else {
            return div().flex_1().into_any_element();
        };

        let scope_bar = self.render_diff_explorer_scope_bar(explorer.scope, cx);
        let summary_and_tree =
            self.render_diff_explorer_tree(overlay, explorer, tab.overlay_top, cx);

        v_flex()
            .flex_1()
            .min_h_0()
            .child(scope_bar)
            .child(summary_and_tree)
            .into_any_element()
    }

    fn render_diff_explorer_scope_bar(
        &self,
        current: DiffExplorerScope,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let sf = cx.global::<crate::ui::presets::Surfaces>().sidebar;
        let dark = theme.mode.is_dark();

        let seg = |id: &'static str,
                   selector: &'static str,
                   label: &'static str,
                   scope: DiffExplorerScope| {
            let live = current == scope;
            h_flex()
                .id(id)
                .when(cfg!(test), |el| el.debug_selector(move || selector.into()))
                .role(gpui::Role::Tab)
                .aria_selected(live)
                .flex_1()
                .min_w_0()
                .h(px(24.))
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .cursor_pointer()
                .text_size(rems(META))
                .font_weight(if live {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if live {
                    theme.foreground
                } else {
                    theme.muted_foreground
                })
                .when(live, |d| {
                    d.bg(match dark {
                        true => gpui::rgb(sf.selected).into(),
                        false => theme.background,
                    })
                })
                .when(!live, |d| d.hover(|s| s.text_color(theme.foreground)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_diff_explorer_scope(scope, window, cx);
                }))
                .child(label)
        };

        div()
            .flex_none()
            .px(px(CONTENT_INSET))
            .pt(px(10.))
            .pb(px(8.))
            .child(
                h_flex()
                    .w_full()
                    .p(px(2.))
                    .gap(px(2.))
                    .rounded(px(7.))
                    .bg(gpui::rgb(sf.hover))
                    .child(seg(
                        "diff-explorer-scope-uncommitted",
                        "diff-explorer-scope-uncommitted",
                        t(L10nKey::DiffExplorerScopeUncommitted),
                        DiffExplorerScope::Uncommitted,
                    ))
                    .child(seg(
                        "diff-explorer-scope-branch",
                        "diff-explorer-scope-branch",
                        t(L10nKey::DiffExplorerScopeBranch),
                        DiffExplorerScope::Branch,
                    )),
            )
            .into_any_element()
    }

    fn render_diff_explorer_tree(
        &self,
        overlay: &DiffOverlayState,
        explorer: &DiffExplorerState,
        overlay_top: OverlayTop,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let mono = SharedString::from(self.font_family.clone());

        if explorer.scope == DiffExplorerScope::Branch
            && explorer.base_branch_probed
            && explorer.base_branch.is_none()
        {
            return self
                .render_diff_explorer_empty(t(L10nKey::DiffExplorerNoBaseBranch).to_string(), cx);
        }

        let snap = match &overlay.load {
            DiffLoad::Loading => {
                return self.render_diff_explorer_empty(t(L10nKey::DiffReading).to_string(), cx);
            }
            DiffLoad::NotARepo => {
                return self.render_diff_explorer_empty(t(L10nKey::DiffNotARepo).to_string(), cx);
            }
            DiffLoad::Ready(snap) if snap.files.is_empty() && snap.untracked.is_empty() => {
                let msg = if snap.read_failed {
                    t(L10nKey::DiffReadFailed).to_string()
                } else if explorer.scope == DiffExplorerScope::Branch {
                    if let Some(base) = explorer.base_branch.as_deref() {
                        t_fmt(L10nKey::DiffExplorerNoBranchChanges, &[("base", base)])
                    } else {
                        t(L10nKey::DiffExplorerNoBaseBranch).to_string()
                    }
                } else {
                    t(L10nKey::DiffWorkingTreeClean).to_string()
                };
                return self.render_diff_explorer_empty(msg, cx);
            }
            DiffLoad::Ready(snap) => snap,
        };

        let entries = collect_changed_entries(snap);
        let total_files = entries.len();
        let (added, removed) = snap.stats().totals;
        let show_all_action = overlay.focus.is_some() && total_files > 1;
        let base_chip = (explorer.scope == DiffExplorerScope::Branch)
            .then(|| explorer.base_branch.clone())
            .flatten();

        let summary_row = h_flex()
            .flex_none()
            .px(px(CONTENT_INSET))
            .pb(px(8.))
            .items_center()
            .justify_between()
            .gap(px(6.))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .text_size(rems(META))
                    .font_features(tabular())
                    .child(div().text_color(theme.muted_foreground).child(t_plural(
                        L10nKey::DiffExplorerFileCount,
                        total_files,
                        &[],
                    )))
                    .when(added > 0, |row| {
                        row.child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.success)
                                .child(format!("+{added}")),
                        )
                    })
                    .when(removed > 0, |row| {
                        row.child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.danger)
                                .child(format!("−{removed}")),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .when_some(base_chip, |row, base| {
                        row.child(info_chip(
                            &base,
                            theme.foreground.opacity(0.06),
                            theme.muted_foreground,
                            &mono,
                        ))
                    })
                    .when(show_all_action, |row| {
                        row.child(
                            div()
                                .id("diff-explorer-all-changes")
                                .cursor_pointer()
                                .text_size(rems(META))
                                .text_color(theme.muted_foreground)
                                .hover(|s| s.text_color(theme.foreground).underline())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.select_diff_explorer_file(None, window, cx);
                                }))
                                .child(t(L10nKey::DiffExplorerAllChanges)),
                        )
                    }),
            );

        let paths: Vec<&str> = entries.iter().map(|e| e.path).collect();
        let rows = tree_rows(paths.iter().copied(), |dir| {
            explorer.collapsed_dirs.contains(dir)
        });
        let sf = cx.global::<crate::ui::presets::Surfaces>().sidebar;
        let hover_bg = gpui::rgb(sf.hover);
        let selected_bg = gpui::rgb(sf.selected);
        let selected_fg = gpui::rgb(sf.text_selected);
        let resting_fg = gpui::rgb(sf.text_resting);

        let list_items: Vec<AnyElement> = rows
            .into_iter()
            .enumerate()
            .map(|(row_ix, row)| match row {
                TreeRow::Dir {
                    key,
                    label,
                    depth,
                    collapsed,
                    ..
                } => {
                    let toggle_key = key.clone();
                    h_flex()
                        .id(("diff-explorer-dir", row_ix))
                        .w_full()
                        .h(px(EXPLORER_ROW_H))
                        .pl(px(ROW_INSET + depth as f32 * EXPLORER_INDENT))
                        .pr(px(ROW_INSET))
                        .gap(px(6.))
                        .items_center()
                        .rounded(ROW_FILL_RADIUS)
                        .cursor_pointer()
                        .hover(|s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, _window, cx| {
                            this.toggle_diff_explorer_dir(toggle_key.clone(), cx);
                        }))
                        .child(
                            Icon::new(if collapsed {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            })
                            .size(px(10.))
                            .flex_shrink_0()
                            .text_color(theme.muted_foreground),
                        )
                        .child(
                            Icon::new(if collapsed {
                                IconName::Folder
                            } else {
                                IconName::FolderOpen
                            })
                            .size(px(13.))
                            .flex_shrink_0()
                            .text_color(theme.muted_foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(rems(TEXT))
                                .text_color(theme.muted_foreground)
                                .child(label),
                        )
                        .into_any_element()
                }
                TreeRow::File { index, depth } => {
                    let entry = &entries[index];
                    let path_owned = entry.path.to_string();
                    let selected = overlay_top == OverlayTop::Diff
                        && overlay.focus.as_deref() == Some(entry.path);
                    let badge_ink = status_color(entry.deco, cx);
                    let badge_glyph = status_glyph(entry.deco);
                    let leaf = file_leaf_name(entry.path).to_string();
                    h_flex()
                        .id(("diff-explorer-file", row_ix))
                        .when(cfg!(test), |el| {
                            let sel = format!("diff-explorer-file-{index}");
                            el.debug_selector(move || sel)
                        })
                        .w_full()
                        .h(px(EXPLORER_ROW_H))
                        .pl(px(ROW_INSET + depth as f32 * EXPLORER_INDENT))
                        .pr(px(ROW_INSET))
                        .gap(px(6.))
                        .items_center()
                        .rounded(ROW_FILL_RADIUS)
                        .cursor_pointer()
                        .when(selected, |d| d.bg(selected_bg))
                        .when(!selected, |d| d.hover(|s| s.bg(hover_bg)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.select_diff_explorer_file(Some(path_owned.clone()), window, cx);
                        }))
                        .child(div().flex_shrink_0().w(px(10.)))
                        .child(
                            Icon::new(IconName::File)
                                .size(px(13.))
                                .flex_shrink_0()
                                .text_color(if selected {
                                    selected_fg.into()
                                } else {
                                    theme.muted_foreground
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(rems(TEXT))
                                .font_weight(if selected {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if selected { selected_fg } else { resting_fg })
                                .child(leaf),
                        )
                        .when(entry.added > 0 && entry.removed == 0 && !selected, |d| {
                            d.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(rems(META_MONO))
                                    .font_family(mono.clone())
                                    .text_color(theme.success.opacity(0.85))
                                    .child(format!("+{}", entry.added)),
                            )
                        })
                        .child(git_badge(badge_glyph, badge_ink, &mono))
                        .into_any_element()
                }
            })
            .collect();

        v_flex()
            .flex_1()
            .min_h_0()
            .child(summary_row)
            .child(
                v_flex()
                    .id("diff-explorer-changes-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&explorer.scroll)
                    .px(px(CONTENT_INSET))
                    .pb(px(16.))
                    .gap(px(1.))
                    .children(list_items),
            )
            .into_any_element()
    }

    fn render_diff_explorer_empty(&self, message: String, cx: &gpui::App) -> AnyElement {
        div()
            .flex_1()
            .px(px(CONTENT_INSET))
            .py(px(16.))
            .text_size(rems(META))
            .text_color(cx.theme().muted_foreground)
            .child(message)
            .into_any_element()
    }

    fn diff_explorer_resize(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> (AnyElement, AnyElement) {
        let container: Rc<StdCell<Option<Bounds<Pixels>>>> = Rc::new(StdCell::new(None));
        let sidebar_w = if self.sidebar_open(cx) {
            self.sidebar_px(window, cx)
        } else {
            0.
        };
        let backing = canvas(
            {
                let container = container.clone();
                move |bounds, _window, _cx| container.set(Some(bounds))
            },
            {
                let container = container.clone();
                let width_cell = self.diff_explorer_width.clone();
                let dragging = self.diff_explorer_dragging.clone();
                move |_bounds, _state, window, _cx| {
                    window.on_mouse_event({
                        let container = container.clone();
                        let width_cell = width_cell.clone();
                        let dragging = dragging.clone();
                        move |ev: &MouseMoveEvent, _phase, window, _cx| {
                            if !dragging.get() {
                                return;
                            }
                            let Some(b) = container.get() else {
                                return;
                            };
                            let raw = (ev.position.x - b.origin.x).as_f32();
                            width_cell.set(clamped_explorer_width(
                                raw,
                                window.viewport_size().width.as_f32(),
                                sidebar_w,
                            ));
                            window.refresh();
                        }
                    });
                    window.on_mouse_event({
                        let dragging = dragging.clone();
                        move |_ev: &MouseUpEvent, _phase, window, _cx| {
                            if !dragging.get() {
                                return;
                            }
                            dragging.set(false);
                            window.refresh();
                        }
                    });
                }
            },
        )
        .absolute()
        .inset_0()
        .into_any_element();

        let dragging = self.diff_explorer_dragging.clone();
        let is_dragging = self.diff_explorer_dragging.get();
        let drag_border = cx.theme().drag_border;
        let handle = div()
            .id("diff-explorer-resize")
            .absolute()
            .top_0()
            .bottom_0()
            .right(px(-RESIZE_HANDLE_WIDTH / 2.))
            .w(px(RESIZE_HANDLE_WIDTH))
            .cursor_col_resize()
            .on_mouse_down(MouseButton::Left, move |_: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                dragging.set(true);
                window.refresh();
            })
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(RESIZE_HANDLE_WIDTH / 2. - 1.))
                    .w(px(2.))
                    .when(is_dragging, |d| d.bg(drag_border)),
            )
            .into_any_element();

        (backing, handle)
    }
}

/// Optional status message override when the explorer is in `Branch` scope and
/// no base branch exists or the branch diff is clean.
pub(crate) fn explorer_empty_message(overlay: &DiffOverlayState) -> Option<String> {
    let explorer = overlay.explorer.as_ref()?;
    if explorer.scope != DiffExplorerScope::Branch {
        return None;
    }
    if explorer.base_branch_probed && explorer.base_branch.is_none() {
        return Some(t(L10nKey::DiffExplorerNoBaseBranch).to_string());
    }
    if let DiffLoad::Ready(snap) = &overlay.load
        && snap.files.is_empty()
        && snap.untracked.is_empty()
        && !snap.read_failed
    {
        return Some(match explorer.base_branch.as_deref() {
            Some(base) => t_fmt(L10nKey::DiffExplorerNoBranchChanges, &[("base", base)]),
            None => t(L10nKey::DiffExplorerNoBaseBranch).to_string(),
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::git_diff::{DiffLine, FileDiff, FileStatus, Hunk, LineKind};
    use crate::ui::app::test_window;
    use gpui::TestAppContext;
    use std::sync::Arc;

    fn sample_snapshot(source: DiffSource) -> DiffSnapshot {
        DiffSnapshot {
            root: PathBuf::from("/no/such/tty7/repo"),
            source,
            branch: "feat/three-pane".into(),
            files: vec![
                FileDiff {
                    path: "ROADMAP.md".into(),
                    old_path: None,
                    status: FileStatus::Modified,
                    added: 2,
                    removed: 0,
                    binary: false,
                    truncated: None,
                    hunks: vec![Hunk {
                        header: "@@ -1,1 +1,3 @@".into(),
                        lines: vec![
                            DiffLine {
                                kind: LineKind::Context,
                                old_no: Some(1),
                                new_no: Some(1),
                                text: "# Roadmap".into(),
                            },
                            DiffLine {
                                kind: LineKind::Added,
                                old_no: None,
                                new_no: Some(2),
                                text: "A very long added line that wraps cleanly and remains readable in split diff view.".into(),
                            },
                        ],
                    }],
                },
                FileDiff {
                    path: "src/ui/tab_sidebar.rs".into(),
                    old_path: None,
                    status: FileStatus::Modified,
                    added: 1,
                    removed: 1,
                    binary: false,
                    truncated: None,
                    hunks: vec![Hunk {
                        header: "@@ -1,1 +1,1 @@".into(),
                        lines: vec![
                            DiffLine {
                                kind: LineKind::Removed,
                                old_no: Some(1),
                                new_no: None,
                                text: "let old = 1;".into(),
                            },
                            DiffLine {
                                kind: LineKind::Added,
                                old_no: None,
                                new_no: Some(1),
                                text: "let new = 2;".into(),
                            },
                        ],
                    }],
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn clamped_explorer_width_respects_bounds_and_right_pane_floor() {
        assert_eq!(clamped_explorer_width(100., 1400., 240.), EXPLORER_MIN_W);
        assert_eq!(clamped_explorer_width(260., 1400., 240.), 260.);
        assert_eq!(clamped_explorer_width(600., 1400., 240.), EXPLORER_MAX_W);
        // Narrow viewport clamps below EXPLORER_MAX_W so right pane keeps >= 320px.
        assert_eq!(clamped_explorer_width(400., 800., 240.), 240.);
    }

    #[gpui::test]
    fn toggle_files_diff_workspace_renders_three_panes_and_toggles_closed(cx: &mut TestAppContext) {
        let (app, mut vcx, _pane) = test_window::harness_with_tabs(cx, 1);
        let cwd = PathBuf::from("/no/such/tty7/repo");

        app.update_in(&mut vcx, |app, window, cx| {
            app.toggle_files_diff_workspace(HostId::LOCAL, cwd.clone(), true, window, cx);
            let active = app.active;
            let overlay = app.tabs[active].diff_overlay.as_mut().unwrap();
            overlay.loading = false;
            overlay.load = DiffLoad::Ready(Arc::new(sample_snapshot(DiffSource::Head)));
            if let Some(ex) = overlay.explorer.as_mut() {
                ex.auto_focus_pending = false;
            }
            overlay.focus = Some("ROADMAP.md".into());
        });
        let _ = vcx.refresh();
        vcx.run_until_parked();

        assert!(app.read_with(&vcx, |app, cx| app.diff_explorer_active(cx)));
        assert!(app.read_with(&vcx, |app, cx| app.diff_explorer_matches(
            HostId::LOCAL,
            &cwd,
            cx
        )));

        let middle = vcx
            .debug_bounds("diff-explorer-middle")
            .expect("middle navigator should be laid out");
        let right = vcx
            .debug_bounds("diff-explorer-right")
            .expect("right diff pane should be laid out");
        assert!(middle.size.width.as_f32() >= EXPLORER_MIN_W - 1.);
        assert!(right.size.width.as_f32() >= 200.);
        assert!(
            middle.origin.x + middle.size.width <= right.origin.x + gpui::px(1.),
            "middle navigator sits immediately to the left of the right diff pane"
        );
        assert!(vcx.debug_bounds("diff-explorer-tab-changes").is_some());
        assert!(vcx.debug_bounds("diff-explorer-tab-files").is_some());
        assert!(
            vcx.debug_bounds("diff-explorer-scope-uncommitted")
                .is_some()
        );
        assert!(vcx.debug_bounds("diff-explorer-scope-branch").is_some());
        assert!(vcx.debug_bounds("diff-explorer-file-0").is_some());
        assert!(vcx.debug_bounds("diff-explorer-file-1").is_some());

        // Clicking the same repo's Files & Diff again toggles the three-pane workspace closed.
        app.update_in(&mut vcx, |app, window, cx| {
            app.toggle_files_diff_workspace(HostId::LOCAL, cwd.clone(), true, window, cx);
        });
        assert!(!app.read_with(&vcx, |app, cx| app.diff_explorer_active(cx)));
    }

    #[gpui::test]
    fn switching_scope_file_and_tab_updates_explorer_state(cx: &mut TestAppContext) {
        let (app, mut vcx, _pane) = test_window::harness_with_tabs(cx, 1);
        let cwd = PathBuf::from("/no/such/tty7/repo");

        app.update_in(&mut vcx, |app, window, cx| {
            app.toggle_files_diff_workspace(HostId::LOCAL, cwd.clone(), true, window, cx);
            let active = app.active;
            let overlay = app.tabs[active].diff_overlay.as_mut().unwrap();
            overlay.loading = false;
            overlay.load = DiffLoad::Ready(Arc::new(sample_snapshot(DiffSource::Head)));
            if let Some(ex) = overlay.explorer.as_mut() {
                ex.base_branch = Some("main".into());
                ex.base_branch_probed = true;
            }
        });

        // Focusing a file selects it and stays on Diff.
        app.update_in(&mut vcx, |app, window, cx| {
            app.select_diff_explorer_file(Some("src/ui/tab_sidebar.rs".into()), window, cx);
        });
        app.read_with(&vcx, |app, _| {
            let tab = &app.tabs[app.active];
            assert_eq!(tab.overlay_top, OverlayTop::Diff);
            assert_eq!(
                tab.diff_overlay.as_ref().unwrap().focus.as_deref(),
                Some("src/ui/tab_sidebar.rs")
            );
        });

        // Switching scope to Branch changes DiffSource to Range { base: "main", head: "HEAD" }.
        app.update_in(&mut vcx, |app, window, cx| {
            app.set_diff_explorer_scope(DiffExplorerScope::Branch, window, cx);
        });
        app.read_with(&vcx, |app, _| {
            let overlay = app.tabs[app.active].diff_overlay.as_ref().unwrap();
            assert_eq!(
                overlay.source,
                DiffSource::Range {
                    base: "main".into(),
                    head: "HEAD".into()
                }
            );
        });

        // Switching tab to Files raises Code panel inside the three-pane workspace.
        app.update_in(&mut vcx, |app, window, cx| {
            app.set_diff_explorer_tab(DiffExplorerTab::Files, window, cx);
        });
        app.read_with(&vcx, |app, cx| {
            assert!(app.diff_explorer_active(cx));
            let tab = &app.tabs[app.active];
            assert_eq!(tab.overlay_top, OverlayTop::Code);
            assert!(tab.code.as_ref().is_some_and(|c| c.visible));
        });

        // Closing the editor while on the Files tab closes the three-pane workspace back to terminal.
        app.update_in(&mut vcx, |app, window, cx| {
            app.toggle_code_panel(window, cx);
        });
        assert!(!app.read_with(&vcx, |app, cx| app.diff_explorer_active(cx)));
    }

    #[gpui::test]
    fn exiting_explorer_on_session_click_returns_to_terminal(cx: &mut TestAppContext) {
        let (app, mut vcx, _pane) = test_window::harness_with_tabs(cx, 1);
        let cwd = PathBuf::from("/no/such/tty7/repo");

        app.update_in(&mut vcx, |app, window, cx| {
            app.toggle_files_diff_workspace(HostId::LOCAL, cwd.clone(), true, window, cx);
        });
        assert!(app.read_with(&vcx, |app, cx| app.diff_explorer_active(cx)));

        app.update_in(&mut vcx, |app, window, cx| {
            app.exit_diff_explorer_for_tab(0, window, cx);
        });
        assert!(!app.read_with(&vcx, |app, cx| app.diff_explorer_active(cx)));
    }

    #[test]
    fn collect_changed_entries_includes_untracked_line_counts() {
        let mut snap = sample_snapshot(DiffSource::Head);
        snap.untracked = vec!["notes.md".into(), "empty.txt".into()];
        snap.untracked_lines = vec![12];
        snap.untracked_total = 2;

        let entries = collect_changed_entries(&snap);
        let untracked: Vec<_> = entries
            .iter()
            .filter(|e| e.deco == DecoStatus::Untracked)
            .map(|e| (e.path, e.added, e.removed))
            .collect();
        assert_eq!(untracked, vec![("notes.md", 12, 0), ("empty.txt", 0, 0)]);
        assert_eq!(snap.stats().totals, (15, 1));
    }
}
