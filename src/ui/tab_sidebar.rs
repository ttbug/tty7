use gpui::{
    Animation, AnimationExt as _, AnyElement, Axis, Bounds, Context, Div, ExternalPaths,
    FontWeight, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, SharedString,
    Stateful, Window, canvas, deferred, div, ease_out_quint, linear_color_stop, linear_gradient,
    prelude::*, px,
};
use gpui_component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent};
use gpui_component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use std::path::{Path, PathBuf};

use crate::core::agent_history::{PastSession, session_key};
use crate::core::config::Config;
use crate::core::group_key::{
    AutoKey, EntryWatch, GroupId, GroupKey, PinnedGroup, WorkspaceGroups, auto_key, auto_names,
    group_names, pinned_names, place,
};
use crate::core::session::SessionPane;
use crate::terminal::git_status::GitStatusCache;
use crate::ui::app::{TITLE_BAR_BORDER, Tab, TitleStripRow as _, Tty7App};
use crate::ui::hints::tab_badge_label;
use crate::ui::i18n::{L10nKey, t, t_fmt};
use crate::ui::reorder::{self, Reorder, Surface};
use crate::ui::right_panel::RESIZE_HANDLE_WIDTH;
use crate::ui::tab_strip::{
    DragTab, REORDER_SLIDE_MS, abbreviate_home, elide_end_clusters, elide_label,
    elide_path_keep_tail, measure_text,
};

pub(crate) const MIN_SIDEBAR_WIDTH: f32 = 180.;

const GRAB_HANDLE_W: f32 = 48.;

const ROW_GAP: f32 = 2.;

/// What marks a kept group, and what the header button that keeps one reads.
///
/// A pin, drawn: it names what was done to the group, where the `◆` it
/// replaced only said "different". With no line between kept and derived
/// groups it is also the only thing that tells the two apart, so every kept
/// group carries it.
const PIN_MARK: &str = "icons/pin.svg";

/// The mark's size: the header's 11px text, like a row's branch icon.
const PIN_MARK_SIZE: f32 = 11.;

/// A single-line tab row: one line of `text_sm` and a little air.
const ROW_HEIGHT: f32 = 30.;

const SESSION_ROW_HEIGHT: f32 = 54.;
const FILES_ROW_HEIGHT: f32 = 26.;

/// The spacing between project cards.
const GROUP_GAP: f32 = 10.;

/// A group card heading's line.
const HEADER_HEIGHT: f32 = 34.;
const ACTIVE_BAR_HEIGHT: f32 = 16.;

/// The group heading's line: 12px at the default size.
const HEADER_REM: f32 = 12. / 16.;

const HEADER_NAME_REM: f32 = 13. / 16.;

/// The row's metadata line: 11px at the default size.
const META_REM: f32 = 11. / 16.;

/// The rail's side inset, for its header tiles, controls and rows alike.
const RAIL_INSET: f32 = 10.;
const TREE_PULSE_LENGTH: f32 = 64.;
const TREE_ARRIVAL_LEAD_IN: f32 = 8.;
const TREE_ARRIVAL_DECAY: f32 = 36.;

/// One clock per window, armed only by a visible working branch during paint.
/// Unlike a repeating animation, this stops when the sidebar is hidden or folded.
pub(crate) struct SidebarTreePulse {
    epoch: std::time::Instant,
    pending: Cell<bool>,
}

impl Default for SidebarTreePulse {
    fn default() -> Self {
        Self {
            epoch: std::time::Instant::now(),
            pending: Cell::new(false),
        }
    }
}

impl SidebarTreePulse {
    fn request_frame(self: &Rc<Self>, window: &Window, cx: &mut gpui::App) {
        if !window.is_window_active() || self.pending.replace(true) {
            return;
        }
        let clock = self.clone();
        let handle = window.window_handle();
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(42))
                .await;
            clock.pending.set(false);
            let _ = handle.update(cx, |_, window, _| {
                if window.is_window_active() {
                    window.refresh();
                }
            });
        })
        .detach();
    }
}

const WORKING_SPINNER_STEP_MS: u128 = 85;
const WORKING_SPINNER_RING: [(u8, u8); 6] = [(0, 0), (1, 0), (1, 1), (1, 2), (0, 2), (0, 1)];

/// Four consecutive clockwise cells on the 2x3 matrix with trailing-to-leading
/// opacities. Frame 1 lights `(1,0), (1,1), (1,2), (0,2)`.
pub(crate) fn working_matrix_cells(elapsed_ms: u128) -> [(u8, u8, f32); 4] {
    const ALPHAS: [f32; 4] = [0.55, 0.72, 0.88, 1.0];
    let frame =
        ((elapsed_ms / WORKING_SPINNER_STEP_MS) % WORKING_SPINNER_RING.len() as u128) as usize;
    std::array::from_fn(|k| {
        let (col, row) = WORKING_SPINNER_RING[(frame + k) % WORKING_SPINNER_RING.len()];
        (col, row, ALPHAS[k])
    })
}

/// Animated 2x3 Braille-style pixel-matrix spinner driven on demand by [`SidebarTreePulse`].
pub(crate) fn working_matrix_spinner(
    pulse: Rc<SidebarTreePulse>,
    color: gpui::Hsla,
    selector: impl Fn() -> String + 'static,
) -> AnyElement {
    div()
        .debug_selector(selector)
        .w(px(7.))
        .h(px(11.))
        .flex_shrink_0()
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    if bounds.size.height <= px(0.) {
                        return;
                    }
                    let cell = 2.5_f32;
                    let step = 4.0_f32;
                    let origin_x =
                        bounds.left().as_f32() + (bounds.size.width.as_f32() - 6.5) * 0.5;
                    let origin_y =
                        bounds.top().as_f32() + (bounds.size.height.as_f32() - 10.5) * 0.5;
                    let elapsed_ms = pulse.epoch.elapsed().as_millis();
                    for (col, row, alpha) in working_matrix_cells(elapsed_ms) {
                        let rect = Bounds::new(
                            gpui::point(
                                px(origin_x + col as f32 * step),
                                px(origin_y + row as f32 * step),
                            ),
                            gpui::size(px(cell), px(cell)),
                        );
                        window.paint_quad(
                            gpui::fill(rect, color.opacity(alpha))
                                .corner_radii(gpui::Corners::all(px(0.5))),
                        );
                    }
                    pulse.request_frame(window, cx);
                },
            )
            .size_full(),
        )
        .into_any_element()
}

#[derive(Clone, Copy)]
struct TreeBranchItem {
    branch: TreeBranch,
    status: Option<crate::core::cli_agent::AgentStatus>,
    agent: Option<crate::core::cli_agent::CLIAgent>,
}

#[derive(Clone, Copy)]
struct TreeBranch {
    x: f32,
    root_y: f32,
    tip: gpui::Point<Pixels>,
    radius: f32,
}

impl TreeBranch {
    fn for_row(row: Bounds<Pixels>, root_y: f32, scale: f32) -> Self {
        let x = row.left().as_f32() + row_metrics::ROW_PAD + row_metrics::TREE_X;
        let x = ((x - 0.5) * scale).round() / scale + 0.5;
        let tip = gpui::point(
            row.left() + px(row_metrics::ROW_PAD + row_metrics::TREE + row_metrics::GAP),
            row.center().y,
        );
        Self::new(x, root_y.min(tip.y.as_f32()), tip)
    }

    fn new(x: f32, root_y: f32, tip: gpui::Point<Pixels>) -> Self {
        Self {
            x,
            root_y,
            tip,
            radius: 8_f32
                .min(tip.y.as_f32() - root_y)
                .min(tip.x.as_f32() - x)
                .max(0.),
        }
    }

    fn vertical(self) -> f32 {
        self.tip.y.as_f32() - self.radius - self.root_y
    }

    fn length(self) -> f32 {
        self.vertical() + self.radius * std::f32::consts::FRAC_PI_2 + self.tip.x.as_f32()
            - self.x
            - self.radius
    }

    /// Arc-length coordinates keep the light moving at the same speed through the elbow.
    fn point(self, distance: f32) -> gpui::Point<Pixels> {
        if distance >= self.length() {
            return self.tip;
        }
        let distance = distance.max(0.);
        let elbow = distance - self.vertical();
        let arc = self.radius * std::f32::consts::FRAC_PI_2;
        if elbow <= 0. {
            gpui::point(px(self.x), px(self.root_y + distance))
        } else if elbow < arc {
            let angle = elbow / self.radius;
            gpui::point(
                px(self.x + self.radius * (1. - angle.cos())),
                self.tip.y - px(self.radius * (1. - angle.sin())),
            )
        } else {
            gpui::point(px(self.x + self.radius + elbow - arc), self.tip.y)
        }
    }

    fn elbow(self, path: &mut gpui::PathBuilder) {
        let k = self.radius * 0.552_284_8;
        let y = self.tip.y - px(self.radius);
        path.move_to(gpui::point(px(self.x), y));
        path.cubic_bezier_to(
            gpui::point(px(self.x + self.radius), self.tip.y),
            gpui::point(px(self.x), y + px(k)),
            gpui::point(px(self.x + self.radius - k), self.tip.y),
        );
        path.line_to(self.tip);
    }

    fn visible(self, mask: Bounds<Pixels>) -> bool {
        mask.contains(&self.tip)
    }
}

fn tree_stroke(window: &mut Window, path: gpui::PathBuilder, ink: gpui::Hsla) {
    if let Ok(path) = path.build() {
        window.paint_path(path, ink);
    }
}

/// Use the unclipped head distance so the tail stays continuous at tree forks.
fn tree_light_strength(distance: f32, head: f32) -> f32 {
    let age = (head - distance) / TREE_PULSE_LENGTH;
    if !(0. ..=1.).contains(&age) {
        return 0.;
    }
    1. - age
}

fn tree_light(
    window: &mut Window,
    branch: TreeBranch,
    range: std::ops::Range<f32>,
    head: f32,
    ink: gpui::Hsla,
) {
    let start = (head - TREE_PULSE_LENGTH).max(range.start);
    let end = head.min(range.end);
    if end <= start {
        return;
    }
    let core = ink.blend(gpui::white().opacity(0.6));
    // Fixed arc-length slices keep brightness and width consistent across forks.
    let first = (start / 4.).floor() as usize;
    let last = (end / 4.).ceil() as usize;
    for slice in first..last {
        let from = start.max(slice as f32 * 4.);
        let to = end.min((slice + 1) as f32 * 4.);
        let strength = tree_light_strength(((slice as f32 + 0.5) * 4.).min(head), head);
        for (width, color) in [
            (3. + 7. * strength, ink.opacity(0.32 * strength)),
            (1. + 2. * strength, ink.opacity(0.95 * strength)),
            (0.7 + 0.8 * strength, core.opacity(0.9 * strength)),
        ] {
            let mut path = gpui::PathBuilder::stroke(px(width));
            path.move_to(branch.point(from));
            let steps = ((to - from) / 1.).ceil() as usize;
            for step in 1..=steps {
                path.line_to(branch.point(from + (to - from) * step as f32 / steps as f32));
            }
            tree_stroke(window, path, color);
        }
    }
    if range.contains(&head) {
        let fade = (head / 6.).min((branch.length() - head) / 6.).clamp(0., 1.);
        let at = branch.point(head);
        for (radius, color) in [(5., ink.opacity(0.38 * fade)), (2., core.opacity(fade))] {
            let bounds = Bounds::new(
                at - gpui::point(px(radius), px(radius)),
                gpui::size(px(radius * 2.), px(radius * 2.)),
            );
            window
                .paint_quad(gpui::fill(bounds, color).corner_radii(gpui::Corners::all(px(radius))));
        }
    }
}

/// Draw green relay arrows between adjacent source (`已交棒`) and target
/// (`接棒 #N`) rows inside the same sidebar group.
fn paint_handoff_links(
    pairs: &[(usize, usize)],
    rows: &[Bounds<Pixels>],
    has_header: bool,
    ink: gpui::Hsla,
    window: &mut Window,
) {
    let avatar_offset = row_metrics::ROW_PAD
        + if has_header {
            row_metrics::TREE + row_metrics::GAP
        } else {
            0.
        }
        + row_metrics::AVATAR_BOX * 0.5;
    let half_avatar = row_metrics::AVATAR_BOX * 0.5;
    for &(from_slot, to_slot) in pairs {
        if from_slot.abs_diff(to_slot) != 1 {
            continue;
        }
        let (Some(from_row), Some(to_row)) = (rows.get(from_slot), rows.get(to_slot)) else {
            continue;
        };
        if from_row.size.height <= px(0.) || to_row.size.height <= px(0.) {
            continue;
        }
        let x = from_row.left().as_f32() + avatar_offset;
        let from_cy = from_row.center().y.as_f32();
        let to_cy = to_row.center().y.as_f32();
        let upward = to_cy < from_cy;
        let (y_start, y_end, arrow_dy) = if upward {
            (from_cy - half_avatar - 2., to_cy + half_avatar + 2., 4.5)
        } else {
            (from_cy + half_avatar + 2., to_cy - half_avatar - 2., -4.5)
        };
        if (y_end - y_start).abs() < 4. {
            continue;
        }
        let mut line = gpui::PathBuilder::stroke(px(1.5));
        line.move_to(gpui::point(px(x), px(y_start)));
        line.line_to(gpui::point(px(x), px(y_end)));
        tree_stroke(window, line, ink.opacity(0.85));

        let mut arrow = gpui::PathBuilder::stroke(px(1.5));
        arrow.move_to(gpui::point(px(x - 3.5), px(y_end + arrow_dy)));
        arrow.line_to(gpui::point(px(x), px(y_end)));
        arrow.line_to(gpui::point(px(x + 3.5), px(y_end + arrow_dy)));
        tree_stroke(window, arrow, ink.opacity(0.95));

        let dot = Bounds::new(
            gpui::point(px(x - 2.5), px(y_start - 2.5)),
            gpui::size(px(5.), px(5.)),
        );
        window.paint_quad(
            gpui::fill(dot, ink.opacity(0.9)).corner_radii(gpui::Corners::all(px(2.5))),
        );
    }
}

/// Group nested review child connectors by parent slot, anchoring each child tip
/// at the left edge of its avatar container so pulse light and glow rings meet it.
fn review_branch_groups(
    pairs: &[(usize, usize)],
    rows: &[Bounds<Pixels>],
    statuses: &[Option<crate::core::cli_agent::AgentStatus>],
    agents: &[Option<crate::core::cli_agent::CLIAgent>],
    has_header: bool,
    scale: f32,
) -> Vec<Vec<TreeBranchItem>> {
    let avatar_offset = row_metrics::ROW_PAD
        + if has_header {
            row_metrics::TREE + row_metrics::GAP
        } else {
            0.
        }
        + row_metrics::AVATAR_BOX * 0.5;
    let half_avatar = row_metrics::AVATAR_BOX * 0.5;
    let mut grouped: std::collections::BTreeMap<usize, Vec<TreeBranchItem>> =
        std::collections::BTreeMap::new();
    for &(parent_slot, child_slot) in pairs {
        let (Some(parent_row), Some(child_row)) = (rows.get(parent_slot), rows.get(child_slot))
        else {
            continue;
        };
        if parent_row.size.height <= px(0.) || child_row.size.height <= px(0.) {
            continue;
        }
        let raw_x = parent_row.left().as_f32() + avatar_offset;
        let x = ((raw_x - 0.5) * scale).round() / scale + 0.5;
        let root_y = parent_row.center().y.as_f32() + half_avatar + 1.;
        let tip = gpui::point(
            child_row.left() + px(row_metrics::ROW_PAD),
            child_row.center().y,
        );
        if tip.x.as_f32() <= x + 1. || tip.y.as_f32() <= root_y {
            continue;
        }
        grouped
            .entry(parent_slot)
            .or_default()
            .push(TreeBranchItem {
                branch: TreeBranch::new(x, root_y.min(tip.y.as_f32()), tip),
                status: statuses.get(child_slot).copied().flatten(),
                agent: agents.get(child_slot).copied().flatten(),
            });
    }
    grouped
        .into_values()
        .map(|mut branches| {
            branches.sort_by(|a, b| a.branch.tip.y.partial_cmp(&b.branch.tip.y).unwrap());
            branches
        })
        .collect()
}

/// Draw secondary L-shaped tree connectors from a parent session's avatar
/// straight down and into each nested review child row's avatar, reusing the
/// primary tree's pulse flow and avatar glow when a child agent is working.
#[allow(clippy::too_many_arguments)]
fn paint_review_links(
    pairs: &[(usize, usize)],
    rows: &[Bounds<Pixels>],
    statuses: &[Option<crate::core::cli_agent::AgentStatus>],
    agents: &[Option<crate::core::cli_agent::CLIAgent>],
    has_header: bool,
    base: gpui::Hsla,
    working: gpui::Hsla,
    waiting: gpui::Hsla,
    pulse: &Rc<SidebarTreePulse>,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    for branches in review_branch_groups(
        pairs,
        rows,
        statuses,
        agents,
        has_header,
        window.scale_factor(),
    ) {
        paint_sidebar_tree(&branches, base, working, waiting, pulse, window, cx);
    }
}

fn active_row_tint(accent: gpui::Hsla, fg: gpui::Hsla) -> gpui::Hsla {
    accent.blend(fg.opacity(0.24))
}

/// Resolve the avatar glow RGB color for a sidebar pulse from the Agent Wheel palette,
/// falling back to Antigravity's color for agents not listed on the wheel.
fn sidebar_pulse_avatar_glow_rgb(agent: Option<crate::core::cli_agent::CLIAgent>) -> u32 {
    let target = match agent {
        Some(agent) => crate::ui::agent_wheel::AgentWheelTarget::Agent(agent),
        None => crate::ui::agent_wheel::AgentWheelTarget::Shell,
    };
    crate::ui::agent_wheel::item_glow_rgb(target)
}

fn tree_arrival_strength(head: f32, branch_length: f32) -> f32 {
    let offset = head - branch_length;
    if offset < 0. {
        (1. + offset / TREE_ARRIVAL_LEAD_IN).clamp(0., 1.)
    } else {
        (1. - offset / TREE_ARRIVAL_DECAY).clamp(0., 1.)
    }
}

/// Paint concentric glow rings and a subtle interior sheen over the circular avatar
/// container when the sidebar pulse arrives at `tip`.
fn paint_avatar_pulse_glow(
    window: &mut Window,
    tip: gpui::Point<Pixels>,
    arrival: f32,
    glow: gpui::Hsla,
) {
    if arrival <= 0. {
        return;
    }
    let r = row_metrics::AVATAR_BOX * 0.5;
    let center = gpui::point(tip.x + px(r), tip.y);
    let circle_bounds = |rad: f32| {
        Bounds::new(
            center - gpui::point(px(rad), px(rad)),
            gpui::size(px(rad * 2.), px(rad * 2.)),
        )
    };
    let clear = gpui::transparent_black();

    let outer_r = r + 3.5 + 1.5 * arrival;
    window.paint_quad(gpui::quad(
        circle_bounds(outer_r),
        gpui::Corners::all(px(outer_r)),
        clear,
        gpui::Edges::all(px(4.5 + 1.5 * arrival)),
        glow.opacity(0.14 * arrival),
        gpui::BorderStyle::Solid,
    ));

    let mid_r = r + 1.5 + 0.5 * arrival;
    window.paint_quad(gpui::quad(
        circle_bounds(mid_r),
        gpui::Corners::all(px(mid_r)),
        clear,
        gpui::Edges::all(px(3.0)),
        glow.opacity(0.32 * arrival),
        gpui::BorderStyle::Solid,
    ));

    window.paint_quad(gpui::quad(
        circle_bounds(r),
        gpui::Corners::all(px(r)),
        glow.opacity(0.20 * arrival),
        gpui::Edges::all(px(1.5 + 0.5 * arrival)),
        glow.blend(gpui::white().opacity(0.45 * arrival))
            .opacity(0.92 * arrival),
        gpui::BorderStyle::Solid,
    ));
}

fn paint_sidebar_tree(
    branches: &[TreeBranchItem],
    base: gpui::Hsla,
    working: gpui::Hsla,
    waiting: gpui::Hsla,
    pulse: &Rc<SidebarTreePulse>,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    use crate::core::cli_agent::AgentStatus;
    let Some(last) = branches.last().map(|item| item.branch) else {
        return;
    };
    let mut path = gpui::PathBuilder::stroke(px(1.));
    path.move_to(gpui::point(px(last.x), px(last.root_y)));
    path.line_to(last.point(last.vertical()));
    for item in branches {
        item.branch.elbow(&mut path);
    }
    tree_stroke(window, path, base);

    let phase = (pulse.epoch.elapsed().as_secs_f64() / 2.2).fract() as f32;
    // Paint the union of each status's trunk once; working wins where they overlap.
    for (status, ink) in [
        (AgentStatus::Waiting, waiting),
        (AgentStatus::Working, working),
    ] {
        let mut active = branches.iter().filter(|item| item.status == Some(status));
        let Some(last) = active.next_back().map(|item| item.branch) else {
            continue;
        };
        let layers = if status == AgentStatus::Working {
            [(6., 0.04), (3., 0.08), (1., 0.35)]
        } else {
            [(5., 0.06), (2.5, 0.12), (1., 0.65)]
        };
        for (width, alpha) in layers {
            let mut path = gpui::PathBuilder::stroke(px(width));
            path.move_to(gpui::point(px(last.x), px(last.root_y)));
            path.line_to(last.point(last.vertical()));
            for item in branches {
                if item.status == Some(status) {
                    item.branch.elbow(&mut path);
                }
            }
            tree_stroke(window, path, ink.opacity(alpha));
        }
    }

    let mask = window.content_mask().bounds;
    let visible_working = branches
        .iter()
        .any(|item| item.status == Some(AgentStatus::Working) && item.branch.visible(mask));
    if !visible_working || !window.is_window_active() {
        return;
    }
    let Some(longest) = branches
        .iter()
        .rev()
        .find(|item| item.status == Some(AgentStatus::Working))
        .map(|item| item.branch)
    else {
        return;
    };
    let head = phase * (longest.length() + TREE_PULSE_LENGTH);
    tree_light(window, longest, 0. ..longest.vertical(), head, working);
    for item in branches {
        let branch = item.branch;
        if item.status == Some(AgentStatus::Working) {
            tree_light(
                window,
                branch,
                branch.vertical()..branch.length(),
                head,
                working,
            );
            if branch.visible(mask) {
                let arrival = tree_arrival_strength(head, branch.length());
                let glow: gpui::Hsla = gpui::rgb(sidebar_pulse_avatar_glow_rgb(item.agent)).into();
                paint_avatar_pulse_glow(window, branch.tip, arrival, glow);
                let tip_ink = working.blend(glow.opacity(arrival));
                for (radius, color) in [
                    (3. + 2. * arrival, tip_ink.opacity(0.18 * arrival)),
                    (2. + arrival, tip_ink.opacity(0.35 * arrival)),
                    (
                        1.2 + 0.6 * arrival,
                        tip_ink
                            .blend(gpui::white().opacity(0.45 * arrival))
                            .opacity(0.35 + 0.65 * arrival),
                    ),
                ] {
                    let bounds = Bounds::new(
                        branch.tip - gpui::point(px(radius), px(radius)),
                        gpui::size(px(radius * 2.), px(radius * 2.)),
                    );
                    window.paint_quad(
                        gpui::fill(bounds, color).corner_radii(gpui::Corners::all(px(radius))),
                    );
                }
            }
        }
    }
    pulse.request_frame(window, cx);
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn format_relative_age(since_ms: u64, now_ms: u64) -> String {
    let secs = now_ms.saturating_sub(since_ms) / 1000;
    if secs < 60 {
        t(L10nKey::SidebarTimeJustNow).to_string()
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

/// Tabular numerals, so a column of diff counts lines up digit for digit.
fn tabular() -> gpui::FontFeatures {
    gpui::FontFeatures(std::sync::Arc::new(vec![("tnum".to_string(), 1)]))
}

/// The row chrome the text budget has to be measured around. These are the
/// numbers the layout below is built from, not a second guess at it — a row
/// that elides against a budget wider than it really has falls back to CSS
/// truncation, which drops the tail this whole module exists to keep.
mod row_metrics {
    /// `border_r_1` on the sidebar itself.
    pub(super) const BORDER: f32 = 1.;
    /// Horizontal padding on the scrolling list that holds the project cards.
    pub(super) const LIST_PAD: f32 = 8.;
    /// Left/right border of each project card.
    pub(super) const CARD_BORDER: f32 = 1.;
    /// Horizontal margin of each session row inside the card.
    pub(super) const ROW_INSET: f32 = 4.;
    /// `px(6.)` inside the session row.
    pub(super) const ROW_PAD: f32 = 6.;
    /// The glyph size inside the circular avatar container.
    pub(super) const AVATAR: f32 = 15.;
    /// The circular avatar container diameter.
    pub(super) const AVATAR_BOX: f32 = 26.;
    /// The tree connector between a group heading and its session rows.
    pub(super) const TREE: f32 = 16.;
    pub(super) const TREE_X: f32 = 7.;
    /// Horizontal gap between row children.
    pub(super) const GAP: f32 = 8.;
    /// The trailing status mark, when the row has one.
    pub(super) const STATUS: f32 = crate::ui::tab_strip::ROW_STATUS_SLOT;
    /// The ⌘N badge, when one is shown.
    pub(super) const BADGE: f32 = 20.;
    /// The zoom mark, when the tab has a pane zoomed over the others.
    pub(super) const ZOOM: f32 = 16.;
    /// `gap_1p5`, between metadata items.
    pub(super) const META_GAP: f32 = 5.;
    /// Horizontal padding on a group header (`pl(8.)` + `pr(4.)`).
    pub(super) const HEADER_PAD: f32 = 8. + 4.;
    /// The chevron a header opens with.
    pub(super) const HEADER_ICON: f32 = 12.;
    /// Width of one header trailing action target.
    pub(super) const HEADER_ACTION: f32 = crate::ui::tab_strip::MIN_TARGET;

    /// What a row can spend on text, before trailing controls are taken out.
    pub(super) const fn text_budget(width: f32) -> f32 {
        width
            - BORDER
            - 2. * LIST_PAD
            - 2. * CARD_BORDER
            - 2. * ROW_INSET
            - 2. * ROW_PAD
            - TREE
            - AVATAR_BOX
            - 2. * GAP
    }

    /// What a group header can spend on its name.
    /// The folder, the chevron and trailing action buttons come off at the call
    /// site.
    pub(super) const fn header_budget(width: f32) -> f32 {
        width - BORDER - 2. * LIST_PAD - 2. * CARD_BORDER - HEADER_PAD
    }
}

/// The narrowest a group's heading is allowed to get: three or four capitals
/// and an ellipsis, which is still a name and not a stub.
const HEADER_NAME_FLOOR: f32 = 40.;

/// The narrowest a row's title is allowed to get before the working directory
/// beside it stops taking room, and the narrowest that path may be drawn at:
/// below this it is an ellipsis and a slash, which names no directory.
const ROW_TITLE_FLOOR: f32 = 48.;
const ROW_CWD_FLOOR: f32 = 24.;

pub(crate) fn agent_task_summary(
    view: &crate::ui::machine_mirror::TabView,
    title: Option<String>,
    session_title: Option<&str>,
) -> Option<String> {
    use crate::ui::machine_mirror::TabLabel;

    if matches!(view.label(), TabLabel::Named(_)) {
        return title;
    }
    if view
        .agent
        .is_some_and(crate::terminal::agent_title::supports_title)
    {
        return session_title
            .filter(|title| !title.trim().is_empty())
            .map(|title| title.trim().to_string())
            .or_else(|| Some(t(L10nKey::SessionNewTitle).to_string()));
    }
    if matches!(view.label(), TabLabel::Agent(_)) {
        Some(t(L10nKey::SessionNewTitle).to_string())
    } else {
        title
    }
}

/// What a diff's counts occupy on a line, measured against real glyphs: the
/// two numbers, the gap between them when both are drawn, and the gap that
/// separates them from the branch. They never wrap and never shrink, so this
/// is the width a branch has to be elided around — on a row and on the group
/// header that lifts the branch off its rows alike.
fn counts_width(
    ts: &gpui::WindowTextSystem,
    font: &gpui::Font,
    size: f32,
    status: &crate::terminal::git_status::GitStatus,
) -> f32 {
    let mut w = 0.;
    if status.added > 0 {
        w += measure_text(ts, font, size, &format!("+{}", status.added));
    }
    if status.removed > 0 {
        w += measure_text(ts, font, size, &format!("−{}", status.removed));
    }
    if status.added > 0 && status.removed > 0 {
        w += row_metrics::META_GAP;
    }
    if w > 0. {
        w += row_metrics::META_GAP;
    }
    w
}

/// Git status shared by every row in a group, used to suppress redundant
/// per-row branch lines and drive the group's `Files` / `Files & Diff` row.
struct SharedGit {
    status: crate::terminal::git_status::GitStatus,
}

/// What a sidebar row rendered, next to what it had to leave out, so the
/// hover card can be built by comparison instead of deriving the same strings
/// a second time — the two derivations have to agree, and the shortest way to
/// guarantee that is to only ever have one.
struct SidebarRowShown {
    /// The elided title, and the full string it came from. `None` when the
    /// row is showing a placeholder (`Shell 3`) rather than a real title,
    /// which nothing can expand.
    title: Option<(SharedString, SharedString)>,
    branch: Option<(SharedString, SharedString, u32, u32)>,
    cwd: Option<(SharedString, SharedString)>,
}

#[derive(Clone)]
pub(crate) struct DragGroup;

impl Render for DragGroup {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Every detail a sidebar row could not fit, collected so the hover card can
/// be rendered from cloneable data (an `AnyElement` cannot be cloned, but the
/// tooltip closure has to rebuild its content on every hover).
#[derive(Clone)]
struct SidebarInfo {
    /// Full path, when the row's title was elided.
    title: Option<SharedString>,
    /// Full branch plus diff counts, when the row's branch was elided.
    branch: Option<(SharedString, u32, u32)>,
    /// Full working directory, when the row's second line was elided.
    cwd: Option<SharedString>,
    /// Remote host, when the avatar only shows a dot for it.
    host: Option<SharedString>,
}

pub(crate) const RECENT_TASKS_DEFAULT_PROJECTS: usize = 8;
pub(crate) const RECENT_TASKS_PER_PROJECT: usize = 10;
const RECENT_TASKS_REFRESH_SECS: u64 = 15;

#[derive(Default)]
pub(crate) struct SidebarRecentState {
    pub(crate) host: Option<crate::ui::host_ops::HostId>,
    pub(crate) sessions: Vec<PastSession>,
    pub(crate) expanded: HashSet<PathBuf>,
    pub(crate) show_all_projects: bool,
    pub(crate) in_flight: bool,
    pub(crate) last_fetched: Option<Instant>,
    pub(crate) generation: u64,
    groups_cache: RefCell<Option<RecentGroupsCache>>,
}

struct RecentGroupsCache {
    sessions: Vec<PastSession>,
    active: HashSet<String>,
    hidden: std::collections::BTreeSet<String>,
    query: String,
    groups: Vec<RecentProjectGroup>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecentProjectGroup {
    pub(crate) dir: PathBuf,
    pub(crate) label: String,
    pub(crate) updated: u64,
    pub(crate) sessions: Vec<PastSession>,
}

pub(crate) fn build_recent_task_groups(
    sessions: &[PastSession],
    active_sessions: &HashSet<String>,
    hidden: &std::collections::BTreeSet<String>,
    query: &str,
) -> Vec<RecentProjectGroup> {
    let q = query.trim().to_lowercase();
    let mut by_dir: HashMap<PathBuf, Vec<PastSession>> = HashMap::new();
    for s in sessions {
        let Some(dir) = s.cwd.as_ref() else {
            continue;
        };
        let key = session_key(s.agent, &s.id);
        if hidden.contains(&key) || active_sessions.contains(&key) {
            continue;
        }
        by_dir.entry(dir.clone()).or_default().push(s.clone());
    }

    let mut dirs: Vec<PathBuf> = by_dir.keys().cloned().collect();
    dirs.sort();
    let dir_refs: Vec<&PathBuf> = dirs.iter().collect();
    let labels = group_names(&dir_refs);

    let mut groups: Vec<RecentProjectGroup> = dirs
        .into_iter()
        .zip(labels)
        .filter_map(|(dir, label)| {
            let mut list = by_dir.remove(&dir)?;
            list.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));
            let mut seen_keys = HashSet::new();
            list.retain(|s| seen_keys.insert(session_key(s.agent, &s.id)));

            if !q.is_empty() {
                let project_matches = label.to_lowercase().contains(&q)
                    || dir.to_string_lossy().to_lowercase().contains(&q);
                if !project_matches {
                    list.retain(|s| {
                        s.title.to_lowercase().contains(&q)
                            || s.agent.display_name().to_lowercase().contains(&q)
                    });
                }
            }
            if list.is_empty() {
                return None;
            }
            let updated = list.iter().map(|s| s.updated).max().unwrap_or(0);
            list.truncate(RECENT_TASKS_PER_PROJECT);
            Some(RecentProjectGroup {
                dir,
                label,
                updated,
                sessions: list,
            })
        })
        .collect();

    groups.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.dir.cmp(&b.dir)));
    groups
}

fn collect_asleep_session_keys(pane: &SessionPane, out: &mut HashSet<String>) {
    match pane {
        SessionPane::Leaf {
            agent: Some(agent),
            agent_session_id: Some(id),
            ..
        } if !id.trim().is_empty() => {
            out.insert(session_key(*agent, id));
        }
        SessionPane::Split { a, b, .. } => {
            collect_asleep_session_keys(a, out);
            collect_asleep_session_keys(b, out);
        }
        SessionPane::Leaf { .. } => {}
    }
}

fn collect_active_session_keys(tabs: &[Tab], cx: &gpui::App) -> HashSet<String> {
    let mut active = HashSet::new();
    for tab in tabs {
        for leaf in tab.pane.terminals() {
            let view = leaf.read(cx);
            if let Some(agent) = view.agent()
                && let Some(id) = view.agent_session().and_then(|s| s.session_id)
                && !id.trim().is_empty()
            {
                active.insert(session_key(agent, &id));
            }
        }
        if let Some(layout) = tab.asleep_layout() {
            collect_asleep_session_keys(layout, &mut active);
        }
    }
    active
}

impl Tty7App {
    /// Whether the tab rail is on screen — the same three conditions `render`
    /// assembles the layout from, in one place the panel opposite can ask.
    pub(crate) fn sidebar_open(&self, cx: &gpui::App) -> bool {
        cx.global::<Config>().tab_bar_position == crate::core::config::TabBarPosition::Left
            && !self.tabs.is_empty()
            && !self.sidebar_collapsed
    }

    /// What the right panel has reserved, from the sidebar's point of view.
    pub(crate) fn right_panel_floor(&self, window: &Window, cx: &gpui::App) -> f32 {
        if self.right_panel_open(cx) {
            self.right_panel_min_px(window, cx)
        } else {
            0.
        }
    }

    pub(crate) fn sidebar_max_px(&self, window: &Window, cx: &gpui::App) -> f32 {
        crate::ui::app::side_panel_max(
            window.viewport_size().width.as_f32(),
            MIN_SIDEBAR_WIDTH,
            self.right_panel_floor(window, cx) + self.document_floor(cx),
        )
    }

    /// How wide the sidebar is drawn, given the live cell and the cap the rest
    /// of the window leaves it. Read here rather than clamped at each caller so
    /// the document column's budget and the sidebar itself can never disagree
    /// about how much width is already spoken for.
    pub(crate) fn sidebar_px(&self, window: &Window, cx: &gpui::App) -> f32 {
        self.sidebar_width
            .get()
            .clamp(MIN_SIDEBAR_WIDTH, self.sidebar_max_px(window, cx))
    }

    pub(crate) fn tab_sidebar(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let active = self.active;
        let sf = cx.global::<crate::ui::presets::Surfaces>().rail;
        let show_badges = self.mod_hint_badges;
        let width = self.sidebar_px(window, cx);
        let query = self.sidebar_search.read(cx).value().trim().to_lowercase();
        // Blanked here, written again from paint: a row filtered out by the
        // search — or hidden with its collapsed group — must leave no rectangle
        // behind for a pane to be dropped between.
        *self.sidebar_slots.borrow_mut() = vec![Bounds::default(); self.tabs.len()];
        // Read before it is blanked: the rectangles a tab held over the
        // sidebar is measured against are the ones drawn last frame, the
        // same way a pane dropped here is. Blanked and written again below
        // so a group that folds or filters away stops accepting drops.
        let over_group = self.sidebar_regroup_target(window);
        // Taken rather than read, for the same reason: last frame's divider is
        // what a drag is measured against, and the one drawn below replaces it.
        let divider_last = self.sidebar_divider.take();
        let lifting_row = crate::ui::reorder::dragged_sidebar_tab(&self.reorder).is_some();
        // Offered every frame the pointer is over a group, and cleared with
        // the rest of the drag's pending state on the frames it is not — so
        // letting go anywhere else drops on nothing.
        if let Some(target) = over_group {
            crate::ui::reorder::set_regroup(&self.reorder, target);
        }
        self.sidebar_group_slots.borrow_mut().clear();
        // Every group drops itself when its rows filter out, so a query that
        // matches nothing left the sidebar showing only its own search box.
        let mut any_rows = false;
        let keys: Rc<Vec<Option<GroupKey>>> = Rc::new(self.sidebar_group_keys(cx));
        let groups = &self.sidebar_groups;
        let sections = sidebar_sections(&keys, groups);

        let project_count = sections.iter().filter(|s| s.name.is_some()).count();
        let display_projects = if project_count > 0 {
            project_count
        } else {
            sections.len()
        };
        let now_ms = now_unix_ms();

        let projects_header = h_flex()
            .debug_selector(|| "sidebar-projects-header".into())
            .flex_shrink_0()
            .w_full()
            .items_center()
            .justify_between()
            .px(px(row_metrics::LIST_PAD + 2.))
            .pt(px(2.))
            .pb(px(GROUP_GAP - 2.))
            .text_size(px(11.5))
            .text_color(cx.theme().muted_foreground)
            .font_features(tabular())
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .child(t(L10nKey::SidebarProjectsLabel)),
                    )
                    .child(
                        div()
                            .px(px(5.))
                            .py(px(1.))
                            .rounded(px(5.))
                            .bg(cx.theme().muted_foreground.opacity(0.14))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground.opacity(0.85))
                            .child(display_projects.to_string()),
                    ),
            )
            .child({
                let active_overview = self.session_overview.is_some();
                let muted = cx.theme().muted_foreground;
                let fg = cx.theme().foreground;
                div()
                    .id("sidebar-sessions-count")
                    .debug_selector(|| "sidebar-sessions-count".into())
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(active_overview, |el| {
                        el.bg(muted.opacity(0.18)).text_color(fg)
                    })
                    .hover(move |s| s.bg(muted.opacity(0.14)).text_color(fg))
                    .tooltip(|window, cx| {
                        gpui_component::tooltip::Tooltip::new(t(
                            L10nKey::SidebarSessionsOverviewTooltip,
                        ))
                        .build(window, cx)
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.toggle_session_overview(window, cx);
                    }))
                    .child(t_fmt(
                        L10nKey::SidebarSessionsCount,
                        &[("n", &self.tabs.len().to_string())],
                    ))
            });

        let mut list = v_flex()
            .id("tab-sidebar-list")
            // A folder dragged in from Finder is pinned as a group of its own.
            .drag_over::<ExternalPaths>(|s, _, _, cx| s.bg(cx.theme().drag_border.opacity(0.06)))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                this.pin_dropped_folders(paths.paths(), cx)
            }))
            .track_scroll(&self.sidebar_scroll)
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .px(px(row_metrics::LIST_PAD))
            .pt(px(2.))
            .pb(px(16.))
            .gap(px(GROUP_GAP));

        // A search outranks a fold. Typing something that matches a row inside
        // a folded group has to show that row — a box that says nothing
        // matches while the match sits behind a chevron is just lying.
        let folds_apply = query.is_empty();

        // ⌘N runs ActivateTabN, which goes through `activate_visual` — the
        // Nth row as the sidebar lays it out, not the Nth tab in `self.tabs`.
        // The badge has to be read off the same order or it names a chord that
        // opens a different tab, so take it from `visual_tab_order` rather than
        // flattening `sections` a second time here.
        let badge_pos: Vec<usize> = {
            let mut pos = vec![0usize; self.tabs.len()];
            for (n, i) in self.visual_tab_order(cx).into_iter().enumerate() {
                pos[i] = n;
            }
            pos
        };

        // The row shows an elided title and a branch; the filter used to read
        // only the elided title, so typing the branch you can see, or the part
        // of the path the row dropped, matched nothing. The label is built
        // here only when there is a query to match it against — the rows
        // themselves elide against measured width and no longer need it.
        let visible_by_section: Vec<Vec<usize>> = sections
            .iter()
            .map(|s| {
                s.tabs
                    .iter()
                    .copied()
                    .filter(|&i| {
                        query.is_empty()
                            || self
                                .tab_label(&self.tabs[i], i, Some(window), cx)
                                .to_lowercase()
                                .contains(&query)
                            || self.tabs[i]
                                .leaf_title(Some(window), cx)
                                .to_lowercase()
                                .contains(&query)
                            || self.tabs[i]
                                .git_status(Some(window), cx)
                                .is_some_and(|g| g.branch.to_lowercase().contains(&query))
                    })
                    .collect()
            })
            .collect();

        let pointer = window.mouse_position();
        // The row text is measured against real glyphs before it is elided:
        // `text_sm` is 0.875rem and `text_xs` 0.75rem, resolved here so the
        // measurement and the render use the same sizes and family.
        let font = gpui::Font {
            family: cx.theme().font_family.clone(),
            features: Default::default(),
            fallbacks: None,
            weight: Default::default(),
            style: Default::default(),
        };
        // The active row renders its title at `FontWeight::MEDIUM`, which is
        // wider than the regular weight in any proportional face. Measuring
        // it as regular would let the one row the user is looking at overflow
        // into the truncation this is here to avoid.
        let title_font_active = gpui::Font {
            weight: FontWeight::MEDIUM,
            ..font.clone()
        };
        let rem = window.rem_size().as_f32();
        // Measure with the same interface scale used to paint the header.
        let header_size = rem * HEADER_REM;
        let header_name_size = rem * HEADER_NAME_REM;
        let tree_ink = cx.theme().muted_foreground.opacity(0.24);
        // The git lines and the group header paint with `tabular()` figures,
        // which set a `1` as wide as an `8`; measuring them proportionally
        // came out a few pixels short on counts like `+1565 −124`, and the
        // front-elided branch then lost its tail to CSS truncation as well.
        let meta_font = gpui::Font {
            features: tabular(),
            ..font.clone()
        };
        let header_font = gpui::Font {
            weight: FontWeight::SEMIBOLD,
            ..font.clone()
        };
        // On the rail the diff counts are metadata like the branch beside
        // them, so they take its caption ink; the hover card, which is where
        // someone goes to read them, keeps the resting green and red.
        let rail_fill: gpui::Hsla = gpui::rgb(sf.base).into();
        // Tint the rail without covering its window material. Keep text opaque.
        let card_bg = cx.theme().foreground.opacity(0.025);
        let card_header_bg = cx.theme().foreground.opacity(0.035);
        let divider = cx.theme().sidebar_border;
        let card_border = divider.opacity(0.65);
        let count_ink = cx.theme().muted_foreground;
        let added_ink = crate::ui::presets::resting_ink(
            cx.theme().success,
            cx.theme().muted_foreground,
            rail_fill,
        );
        let removed_ink = crate::ui::presets::resting_ink(
            cx.theme().danger,
            cx.theme().muted_foreground,
            rail_fill,
        );
        // A pinned group is drawn with no tabs in it — it is kept, and the
        // row it grows says how to fill it — except while a search is
        // narrowing the list, where a group with nothing matching is noise.
        let rendered = |ix: &usize| {
            !visible_by_section[*ix].is_empty()
                || (query.is_empty() && sections[*ix].pinned().is_some())
        };
        // Pinned headers reorder among themselves, by hand; that order is the
        // workspace's and is written back whole when a drag lands.
        let pinned_slots: Vec<usize> = (0..sections.len())
            .filter(|&ix| sections[ix].pinned().is_some())
            .filter(rendered)
            .collect();
        let pinned_rects: Rc<RefCell<Vec<Bounds<Pixels>>>> =
            Rc::new(RefCell::new(vec![Bounds::default(); pinned_slots.len()]));
        let pinned_preview = reorder::preview(
            &self.reorder,
            &Surface::PinnedGroups,
            pinned_slots.len(),
            pointer,
        );
        let pinned_display: Vec<usize> = match &pinned_preview {
            Some(p) => {
                let all: Vec<GroupId> = groups.pinned.iter().map(|g| g.id).collect();
                let shown: Vec<GroupId> = pinned_slots
                    .iter()
                    .filter_map(|&ix| sections[ix].pinned())
                    .collect();
                if let Some(order) = reordered_pinned(&all, &shown, p.from, p.target) {
                    reorder::set_pending(&self.reorder, &Surface::PinnedGroups, order);
                }
                p.order.clone()
            }
            None => (0..pinned_slots.len()).collect(),
        };
        // Every auto group draws a header, and a header is what there is to
        // grab, so these are the slots the auto-group surface runs over.
        // Ungrouped is excluded: it is where the keyless tabs fall, and it
        // always sits last.
        let keyed_slots: Vec<usize> = (0..sections.len())
            .filter(|&ix| {
                sections[ix]
                    .key
                    .as_ref()
                    .is_some_and(|k| k.auto().is_some())
            })
            .filter(rendered)
            .collect();
        let keyed_groups = keyed_slots.len();
        let group_slots: Rc<RefCell<Vec<Bounds<Pixels>>>> =
            Rc::new(RefCell::new(vec![Bounds::default(); keyed_groups]));
        let group_preview = reorder::preview(
            &self.reorder,
            &Surface::SidebarGroups,
            keyed_groups,
            pointer,
        );
        let keyed_keys: Vec<AutoKey> = keyed_slots
            .iter()
            .filter_map(|&ix| sections[ix].key.as_ref()?.auto().cloned())
            .collect();
        let slot_display: Vec<usize> = match &group_preview {
            Some(p) => {
                if let (Some(from), Some(to)) = (keyed_keys.get(p.from), keyed_keys.get(p.target))
                    && let Some(order) = regrouped_order(&keys, from, to)
                {
                    reorder::set_pending(&self.reorder, &Surface::SidebarGroups, order);
                }
                p.order.clone()
            }
            None => (0..keyed_groups).collect(),
        };
        let mut blocks: Vec<(Option<HeaderSlot>, usize)> = pinned_display
            .into_iter()
            .map(|slot| (Some(HeaderSlot::Pinned(slot)), pinned_slots[slot]))
            .collect();
        let first_unpinned = blocks.len();
        blocks.extend(
            slot_display
                .into_iter()
                .map(|slot| (Some(HeaderSlot::Auto(slot)), keyed_slots[slot])),
        );
        blocks.extend(
            (0..sections.len())
                .filter(|&ix| sections[ix].key.is_none())
                .filter(rendered)
                .map(|ix| (None, ix)),
        );
        // The divider: kept groups above it, derived ones below. Drawn
        // whenever something is kept, and while an auto header is in the air
        // even when nothing is yet — carrying it above the divider is how it
        // gets pinned, so there has to be a divider to carry it above.
        let lifted_auto = reorder::dragged_auto_group(&self.reorder);
        let show_divider = !groups.pinned.is_empty() || lifted_auto.is_some();
        let pin_hover = lifted_auto.is_some()
            && divider_last.is_some_and(|d| pointer.y < d.origin.y + d.size.height);
        if pin_hover {
            reorder::set_pin(&self.reorder);
        }
        let divider_lit = pin_hover || over_group == Some(reorder::Regroup::ToAuto);
        let divider_zone = groups.pinned.is_empty();
        let mut divider_drawn = false;
        // Whether the tab in the air is kept in a pinned group — then
        // everything below the divider is somewhere it can go.
        let lifted_is_kept = reorder::dragged_sidebar_tab(&self.reorder).is_some_and(|id| {
            self.tabs
                .iter()
                .find(|t| t.tree_id.get() == id)
                .and_then(|t| t.group.get())
                .is_some_and(|g| groups.contains(g))
        });
        let workspace_is_local = !crate::core::session::WorkspaceStore::all(cx)
            .get(self.workspace)
            .is_some_and(|w| w.is_remote());

        // A reveal whose row is not drawn this frame (folded away, or the tab
        // gone) is dropped, so it cannot fire when the row turns up later.
        let reveal = self.sidebar_reveal.get();
        let mut reveal_drawn = false;
        for (n, (group_slot, group_ix)) in blocks.into_iter().enumerate() {
            if n == first_unpinned && show_divider {
                list = list.child(self.sidebar_divider(divider_lit, divider_zone, cx));
                divider_drawn = true;
            }
            let section = &sections[group_ix];
            let group_key = section.key.clone();
            let active_group = section.tabs.contains(&active);
            // Only a group that draws a header can be folded — there is
            // nothing to click otherwise, and the one headerless section (the
            // list below the pinned groups, when nothing else is there) must
            // never answer to Ungrouped's fold.
            let folded =
                section.name.is_some() && folds_apply && groups.is_folded(group_key.as_ref());
            let mut rows: Vec<Stateful<Div>> = Vec::new();
            // The header keeps counting every row the group has; folding only
            // stops them being drawn. Nothing downstream then registers a
            // rectangle for them, which is what keeps a pane from being
            // dropped into a group that is shut.
            //
            // No exception for the active tab. A fold that leaves one row
            // hanging under a shut chevron, with the header counting rows
            // that are not there, reads as a list that failed to load. The
            // cost is that ⌘T inside a folded group — `spawn_group` seeds
            // the new tab with the group it came from — puts the new tab
            // behind the chevron: the pane area shows the fresh shell and the
            // header count goes up, but the row waits for the group to open.
            let row_count = visible_by_section[group_ix].len();
            let visible: Vec<usize> = match folded {
                true => Vec::new(),
                false => visible_by_section[group_ix].clone(),
            };
            let visible_tabs = visible.clone();
            let handoff_pairs: Vec<(usize, usize)> = visible
                .iter()
                .enumerate()
                .filter_map(|(to_slot, &to_idx)| {
                    let to_id = self.tabs[to_idx].tree_id.get();
                    let chain = self.handoff_chain_for_tab(to_id)?;
                    let prev = chain.previous_of(to_id)?;
                    let from_slot = visible
                        .iter()
                        .position(|&idx| self.tabs[idx].tree_id.get() == prev.tab_id)?;
                    Some((from_slot, to_slot))
                })
                .collect();
            let review_parent_slots: Vec<Option<usize>> = visible
                .iter()
                .map(|&child_idx| {
                    let child_id = self.tabs[child_idx].tree_id.get();
                    let link = self.review_link_for_tab(child_id)?;
                    visible
                        .iter()
                        .position(|&idx| self.tabs[idx].tree_id.get() == link.source_tab_id)
                })
                .collect();
            let review_pairs: Vec<(usize, usize)> = review_parent_slots
                .iter()
                .enumerate()
                .filter_map(|(child_slot, parent_slot)| Some(((*parent_slot)?, child_slot)))
                .collect();
            let tree_statuses: Vec<_> = visible
                .iter()
                .map(|&i| {
                    let tab = &self.tabs[i];
                    (!tab.is_asleep()).then(|| tab.agent_status(cx)).flatten()
                })
                .collect();
            let tree_agents: Vec<_> = visible
                .iter()
                .map(|&i| {
                    let tab = &self.tabs[i];
                    tab.agent(cx).or_else(|| tab.asleep_agent())
                })
                .collect();
            let row_slots: Rc<RefCell<Vec<Bounds<Pixels>>>> =
                Rc::new(RefCell::new(vec![Bounds::default(); visible.len()]));
            let row_preview = reorder::preview(
                &self.reorder,
                &Surface::SidebarRows(group_key.clone()),
                visible.len(),
                pointer,
            );
            // A group whose rows all sit on the same branch with the same
            // diff says so once, on its header, instead of once per row.
            // Four copies of `pr-818 +94 −26` under one heading describe the
            // repo, not the tabs, and being the only coloured text in the
            // column they were also the loudest thing in it. Read off every
            // row the group counts rather than the ones it draws, so a folded
            // group still names its branch.
            //
            // A lone row is no exception. Its branch describes the same repo
            // the heading above it names, and leaving it down there gave a
            // one-tab group a shape no other group in the column has: a
            // bare heading over a two-line row. It lifts like any other.
            let shared_git: Option<SharedGit> = section.name.as_ref().and_then(|_| {
                let rows = &visible_by_section[group_ix];
                if rows.is_empty() {
                    return None;
                }
                // Only rows that *have* a status get a vote. A tab that was
                // just opened has none until its shell reports a directory
                // and the poll comes back; counting it as a disagreement
                // pulled the branch off the header and grew a branch line
                // under every sibling for the half second it took, then
                // folded them all back — the column jumped twice for every
                // ⌘T. Unknown is not different; it is not yet known.
                let mut known = rows
                    .iter()
                    .filter_map(|&i| self.tabs[i].git_status(Some(window), cx));
                let status = known.next()?;
                let same = known.all(|other| other == status);
                same.then_some(SharedGit { status })
            });
            for (slot, i) in visible.into_iter().enumerate() {
                let badge_pos = badge_pos[i];
                let tab = &self.tabs[i];
                reveal_drawn |= reveal == Some(tab.tree_id.get());
                let is_active = i == active;
                let ssh_dot = self.tab_ssh_dot(tab, cx);
                let asleep = tab.is_asleep();
                let agent = tab.agent(cx).or_else(|| tab.asleep_agent());
                let agent_status = tab.agent_status(cx);
                let agent_unread = tab.agent_unread_count(cx);
                let handoff_chain = self.handoff_chain_for_tab(tab.tree_id.get());
                let handoff_node = handoff_chain
                    .and_then(|c| c.node(tab.tree_id.get()))
                    .cloned();
                let awaiting_receipt =
                    handoff_chain.is_some_and(|c| c.awaiting_receipt(tab.tree_id.get()));
                let is_review_tab = self.review_link_for_tab(tab.tree_id.get()).is_some();
                let is_nested_review_child = review_parent_slots[slot].is_some();
                let review_child_count = self.active_review_count_for_parent(tab.tree_id.get());
                let git_cwd = git_click(tab, window, cx);
                let trailing_extra = if show_badges && badge_pos < 9 {
                    row_metrics::BADGE + row_metrics::GAP
                } else {
                    crate::ui::tab_strip::MIN_TARGET + row_metrics::GAP
                };
                let zoomed = self.tab_is_zoomed(i);
                let zoom_extra = if zoomed {
                    row_metrics::ZOOM + row_metrics::GAP
                } else {
                    0.
                };
                // The sleep mark takes the zoom mark's size; a sleeping tab
                // has no panes on screen to zoom, so the two never share a row.
                let zoom_extra = if asleep {
                    zoom_extra + row_metrics::ZOOM + row_metrics::GAP
                } else {
                    zoom_extra
                };
                // Agent rows move this mark beside their name; shell rows keep
                // it at the trailing end. The modifier badge takes precedence.
                let mut status_dot = match show_badges && badge_pos < 9 {
                    true => None,
                    false => self.row_status_dot(agent_status, agent_unread, rail_fill),
                };
                let status_extra = match agent.is_none() && status_dot.is_some() {
                    true => row_metrics::STATUS + row_metrics::GAP,
                    false => 0.,
                };
                // Elision is measured against this budget so the label and
                // branch never wrap or overflow into CSS truncation.
                let nested_extra = if is_nested_review_child { 28. } else { 0. };
                let label_avail = (row_metrics::text_budget(width)
                    - trailing_extra
                    - zoom_extra
                    - status_extra
                    - nested_extra)
                    .max(48.);
                let title_size = 0.875 * rem;
                let meta_size = META_REM * rem;
                let title_font = if is_active && agent.is_none() {
                    &title_font_active
                } else {
                    &font
                };
                // Title: the *full* label, elided further down once the
                // working directory beside it has said how much of the line
                // it wants. A wide sidebar shows the whole thing and a narrow
                // one keeps whichever end identifies it — the tail for a
                // path, both edges for anything else. A fixed segment cap
                // (`short_title`) would elide even when the row has room, so
                // only the width may decide here.
                //
                // `full_title` is the unelided string the card can expand
                // back to; `None` means the row is showing a placeholder that
                // no card can improve on.
                //
                // The ladder the strip and the switcher climb, read here for
                // the name and not for the shortening: this column measures in
                // pixels and lets a card expand the row back to the whole
                // string, so it wants what `label_of` would have cut down
                // rather than the cut. A renamed tab is elided like anything
                // else — and so the card has to be able to spell it back out.
                let raw_title = self.full_tab_label(tab, Some(window), cx);
                let raw_title = if agent.is_some() {
                    let (view, _) = tab.label_view(Some(window), cx);
                    let session_title = tab
                        .title_leaf(Some(window), cx)
                        .and_then(|leaf| leaf.read(cx).agent_title().map(str::to_string));
                    agent_task_summary(&view, raw_title, session_title.as_deref())
                } else {
                    raw_title
                };
                let (title_text, full_title) = match raw_title {
                    Some(raw) => {
                        let full = SharedString::from(raw);
                        (full.clone(), Some(full))
                    }
                    // Nothing to expand: the row needs a translated placeholder.
                    None => {
                        let placeholder = SharedString::from(if agent.is_some() {
                            t(L10nKey::WindowUntitled).to_string()
                        } else {
                            t_fmt(L10nKey::TabUnnamedShell, &[("n", &((i + 1).to_string()))])
                        });
                        (placeholder, None)
                    }
                };
                let mut branch_shown: Option<(SharedString, SharedString, u32, u32)> = None;
                let mut cwd_shown: Option<(SharedString, SharedString)> = None;
                let git_line = match shared_git.is_some() {
                    true => None,
                    false => tab.git_status(Some(window), cx),
                }
                .map(|g| {
                    let mut line = h_flex()
                        .id(("sidebar-git", i))
                        .w_full()
                        .items_center()
                        .gap_1p5()
                        .text_size(px(meta_size))
                        .text_color(cx.theme().muted_foreground)
                        .font_features(tabular());
                    let counts_w = counts_width(&window.text_system(), &meta_font, meta_size, &g);
                    // Branch: cut from the end, the way any other label is.
                    let branch_avail = (label_avail - counts_w).max(0.);
                    let shown = elide_end_clusters(
                        &window.text_system(),
                        &meta_font,
                        meta_size,
                        &g.branch,
                        branch_avail,
                    );
                    branch_shown = Some((
                        shown.clone(),
                        SharedString::from(g.branch.clone()),
                        g.added,
                        g.removed,
                    ));
                    line = line.child(div().flex_1().min_w_0().truncate().child(shown));
                    if g.added > 0 || g.removed > 0 {
                        let mut counts = h_flex()
                            .id(("sidebar-diff", i))
                            .flex_shrink_0()
                            .items_center()
                            .gap_1p5()
                            .when_some(git_cwd, |counts, (host, cwd)| {
                                // A click target inside a click target: the row
                                // highlights as a whole, which says nothing
                                // about the counts being their own button. The
                                // underline the SFTP breadcrumb uses for
                                // clickable text says where this one starts.
                                counts
                                    .cursor_pointer()
                                    .hover(|s| s.underline())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                            cx.stop_propagation();
                                            // Swallowing the press also swallows the
                                            // row's click, the only thing that
                                            // activates a tab — so this row has to
                                            // activate itself, or the overlay lands
                                            // in whichever tab was already on
                                            // screen, carrying this row's repo (#706).
                                            this.activate(i, window, cx);
                                            this.toggle_diff_overlay(host, cwd.clone(), window, cx);
                                        }),
                                    )
                            });
                        if g.added > 0 {
                            counts = counts
                                .child(div().text_color(count_ink).child(format!("+{}", g.added)));
                        }
                        if g.removed > 0 {
                            counts = counts.child(
                                div().text_color(count_ink).child(format!("−{}", g.removed)),
                            );
                        }
                        line = line.child(counts);
                    }
                    line
                });
                // Outside a repo there is no branch line, and the working
                // directory rides on the title's own line rather than growing
                // a second one under it: a group of plain shells was a column
                // of two-line rows describing paths that mostly agree, which
                // is twice the height for a line of small grey text nobody
                // was reading. A row keeps its second line only for a branch.
                let cwd_full: Option<SharedString> = match agent.is_none()
                    && git_line.is_none()
                    && shared_git.is_none()
                {
                    false => None,
                    true => tab
                        .pane
                        .focused_or_first(window, cx)
                        .and_then(|leaf| {
                            let leaf = leaf.read(cx);
                            Some((leaf.effective_cwd()?, leaf.display_home(cx)))
                        })
                        .map(|(cwd, home)| {
                            let text = cwd.display().to_string();
                            SharedString::from(abbreviate_home(&text, home.as_deref()).into_owned())
                        })
                        // The title already carries the whole path; a second
                        // copy adds noise, not information.
                        .filter(|full| full.as_ref() != title_text.as_ref()),
                };
                // The path takes what it needs up to half the line and the
                // title keeps the rest — the same split a group header makes
                // with the branch beside its heading. Flex would hand the
                // overflow to the two of them in proportion to what each
                // asked for, which cuts the longer string hardest.
                let cwd_want = cwd_full.as_ref().map(|full| {
                    row_metrics::META_GAP
                        + measure_text(&window.text_system(), &font, meta_size, full)
                });
                let title_avail = match cwd_want {
                    Some(want) => (label_avail - want.min(label_avail * 0.5)).max(ROW_TITLE_FLOOR),
                    None => label_avail,
                };
                let shown_title = elide_label(
                    &window.text_system(),
                    title_font,
                    title_size,
                    &title_text,
                    title_avail,
                );
                if let Some(full) = cwd_full {
                    // Measured against what the title actually took, not what
                    // it was allowed to: a short title hands the slack back
                    // instead of leaving the path elided around a gap.
                    let avail = (label_avail
                        - measure_text(
                            &window.text_system(),
                            title_font,
                            title_size,
                            &shown_title,
                        )
                        - row_metrics::META_GAP)
                        .max(0.);
                    if avail >= ROW_CWD_FLOOR {
                        let shown = elide_path_keep_tail(
                            &window.text_system(),
                            &font,
                            meta_size,
                            &full,
                            avail,
                        );
                        cwd_shown = Some((shown, full));
                    }
                }
                let rename_input = self
                    .renaming
                    .as_ref()
                    .filter(|r| r.tab == tab.tree_id.get())
                    .map(|r| r.input.clone());

                let shown = SidebarRowShown {
                    title: full_title.map(|full| (shown_title.clone(), full)),
                    branch: branch_shown.clone(),
                    cwd: cwd_shown.clone(),
                };
                let info = self.sidebar_info(tab, window, cx, &shown);
                // Colors are captured by value so the tooltip builder (which
                // borrows no app state) can style the card on its own.
                let muted = cx.theme().muted_foreground;
                let success = added_ink;
                let danger = removed_ink;

                let (agent_model_label, agent_since_ms) = tab.agent_session_meta(cx);
                let relative_age = agent_since_ms.map(|ms| format_relative_age(ms, now_ms));
                let row_h = SESSION_ROW_HEIGHT + if git_line.is_some() { 16. } else { 0. };
                let has_group_header = section.name.is_some();
                let active_tint = active_row_tint(cx.theme().accent, cx.theme().foreground);
                let avatar_el = div()
                    .debug_selector(move || format!("sidebar-avatar-box-{i}"))
                    .flex_shrink_0()
                    .size(px(row_metrics::AVATAR_BOX))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(if is_active {
                        active_tint.opacity(0.28)
                    } else {
                        cx.theme().muted_foreground.opacity(0.10)
                    })
                    .border_1()
                    .border_color(if is_active {
                        active_tint.opacity(0.68)
                    } else {
                        cx.theme().sidebar_border.opacity(0.75)
                    })
                    .child(if ssh_dot.is_some() {
                        self.tab_avatar_plain(
                            ("sidebar-avatar", i),
                            agent,
                            agent_status,
                            ssh_dot,
                            row_metrics::AVATAR,
                            cx,
                        )
                    } else if let Some(path) = agent.and_then(|agent| agent.colour_icon_path()) {
                        gpui::img(path)
                            .flex_shrink_0()
                            .size(px(row_metrics::AVATAR))
                            .into_any_element()
                    } else {
                        let ink = match agent {
                            Some(agent)
                                if !crate::ui::presets::needs_edge(
                                    agent.accent_rgb(),
                                    rail_fill,
                                ) =>
                            {
                                gpui::rgb(agent.accent_rgb()).into()
                            }
                            Some(_) => cx.theme().foreground,
                            None => cx.theme().foreground.opacity(0.75),
                        };
                        gpui::svg()
                            .path(agent.map_or("icons/terminal.svg", |agent| agent.icon_path()))
                            .flex_shrink_0()
                            .size(px(row_metrics::AVATAR))
                            .text_color(ink)
                            .into_any_element()
                    });
                let label_region = match rename_input {
                    Some(input) => div()
                        .id(("sidebar-rename", i))
                        .flex_1()
                        .min_w_0()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        // The row switches tabs on the *release* now, so
                        // holding the press back is no longer enough: a click
                        // landing in the field would reach the row behind it
                        // and switch away from the name being typed, taking
                        // the focus with it.
                        .on_click(|_, _, cx| cx.stop_propagation())
                        // No inset of its own: the label it replaces starts
                        // flush, and the field's 12px padding jumped the name
                        // sideways the moment rename began.
                        .child(Input::new(&input).appearance(false).px_0())
                        .into_any_element(),
                    None => v_flex()
                        .id(("sidebar-label", i))
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .justify_center()
                        .gap(px(3.))
                        .when_some(info, |col, info| {
                            col.tooltip(move |window, cx| {
                                // `Tooltip::element` rebuilds its content on
                                // every hover, so the captured info is cloned
                                // per call instead of being moved out.
                                let info = info.clone();
                                gpui_component::tooltip::Tooltip::element(move |_window, _cx| {
                                    let card = v_flex()
                                        .gap_1()
                                        // The card is the one place that
                                        // promised the whole string, so a long
                                        // path wraps here rather than being
                                        // truncated a second time.
                                        .when_some(info.title.clone(), |c, title| {
                                            c.child(
                                                div()
                                                    .max_w(px(420.))
                                                    .text_sm()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(title),
                                            )
                                        })
                                        .when_some(
                                            info.branch.clone(),
                                            |c, (branch, added, removed)| {
                                                let mut line = h_flex()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child(
                                                        gpui::svg()
                                                            .path("icons/git-branch.svg")
                                                            .flex_shrink_0()
                                                            .size(px(11.))
                                                            .text_color(muted),
                                                    )
                                                    .child(div().child(branch));
                                                if added > 0 {
                                                    line = line.child(
                                                        div()
                                                            .text_color(success)
                                                            .child(format!("+{added}")),
                                                    );
                                                }
                                                if removed > 0 {
                                                    line = line.child(
                                                        div()
                                                            .text_color(danger)
                                                            .child(format!("−{removed}")),
                                                    );
                                                }
                                                c.child(line)
                                            },
                                        )
                                        .when_some(info.cwd.clone(), |c, cwd| {
                                            c.child(
                                                div()
                                                    .max_w(px(420.))
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child(cwd),
                                            )
                                        })
                                        .when_some(info.host.clone(), |c, host| {
                                            c.child(
                                                h_flex()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child(
                                                        gpui::svg()
                                                            .path("icons/machine-remote.svg")
                                                            .flex_shrink_0()
                                                            .size(px(11.))
                                                            .text_color(muted),
                                                    )
                                                    .child(div().truncate().child(host)),
                                            )
                                        });
                                    card
                                })
                                .build(window, cx)
                            })
                        })
                        .child(
                            h_flex()
                                .debug_selector(move || format!("sidebar-session-heading-{i}"))
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap(px(6.))
                                .when_some(
                                    handoff_node.as_ref().and_then(|node| {
                                        if awaiting_receipt {
                                            Some((
                                                false,
                                                t(L10nKey::HandoffAwaitingReceipt).to_string(),
                                            ))
                                        } else if node.handed_off {
                                            Some((
                                                false,
                                                t(L10nKey::HandoffBadgePassed).to_string(),
                                            ))
                                        } else if node.baton_index > 1 {
                                            Some((
                                                true,
                                                t_fmt(
                                                    L10nKey::HandoffBadgeReceived,
                                                    &[("n", &node.baton_index.to_string())],
                                                ),
                                            ))
                                        } else {
                                            None
                                        }
                                    }),
                                    |line, (is_baton, badge)| {
                                        let tone =
                                            if is_baton { cx.theme().success } else { muted };
                                        line.child(
                                            div()
                                                .debug_selector(move || {
                                                    format!("sidebar-handoff-badge-{i}")
                                                })
                                                .flex_shrink_0()
                                                .px(px(5.))
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .border_1()
                                                .border_color(tone.opacity(if is_baton {
                                                    0.45
                                                } else {
                                                    0.35
                                                }))
                                                .bg(tone.opacity(if is_baton {
                                                    0.14
                                                } else {
                                                    0.08
                                                }))
                                                .text_size(px(10.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(if is_baton { tone } else { muted })
                                                .child(badge),
                                        )
                                    },
                                )
                                .when(is_review_tab, |line| {
                                    line.child(
                                        div()
                                            .debug_selector(move || {
                                                format!("sidebar-review-badge-{i}")
                                            })
                                            .flex_shrink_0()
                                            .px(px(5.))
                                            .py(px(1.))
                                            .rounded(px(4.))
                                            .border_1()
                                            .border_color(added_ink.opacity(0.45))
                                            .bg(added_ink.opacity(0.14))
                                            .text_size(px(10.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(added_ink)
                                            .child(t(L10nKey::ReviewBadgeChild)),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .font_weight(if is_active {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(if is_active {
                                            gpui::rgb(sf.text_selected).into()
                                        } else {
                                            cx.theme().foreground
                                        })
                                        .child(shown_title),
                                )
                                .when(review_child_count > 0, |line| {
                                    line.child(
                                        div()
                                            .debug_selector(move || {
                                                format!("sidebar-review-count-{i}")
                                            })
                                            .flex_shrink_0()
                                            .px(px(5.))
                                            .py(px(1.))
                                            .rounded_full()
                                            .border_1()
                                            .border_color(added_ink.opacity(0.45))
                                            .bg(added_ink.opacity(0.14))
                                            .text_size(px(10.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(added_ink)
                                            .child(t_fmt(
                                                L10nKey::ReviewBadgeParentCount,
                                                &[("n", &review_child_count.to_string())],
                                            )),
                                    )
                                })
                                .when_some(relative_age, |line, age| {
                                    line.child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(10.5))
                                            .text_color(if is_active {
                                                cx.theme().foreground.opacity(0.75)
                                            } else {
                                                muted.opacity(0.8)
                                            })
                                            .font_features(tabular())
                                            .child(age),
                                    )
                                }),
                        )
                        .map(|col| {
                            let handed_off = handoff_node.as_ref().is_some_and(|n| n.handed_off)
                                && !asleep
                                && !matches!(
                                    agent_status,
                                    Some(
                                        crate::core::cli_agent::AgentStatus::Working
                                            | crate::core::cli_agent::AgentStatus::Waiting
                                    )
                                );
                            let status_label = if asleep {
                                t(L10nKey::TabContextHibernate)
                            } else if handed_off {
                                t(L10nKey::HandoffBadgePassed)
                            } else {
                                crate::ui::tab_strip::agent_status_label(agent_status)
                                    .unwrap_or_else(|| t(L10nKey::SidebarAgentReady))
                            };
                            let detail_label = agent_model_label
                                .clone()
                                .or_else(|| agent.map(|a| a.display_name().to_string()));
                            let show_dot = agent.is_some() || asleep;
                            let mut sub_row = h_flex()
                                .debug_selector(move || format!("sidebar-session-summary-{i}"))
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .gap(px(row_metrics::META_GAP))
                                .text_size(px(meta_size))
                                .text_color(muted);
                            if show_dot {
                                let is_working = !asleep
                                    && !handed_off
                                    && agent_status
                                        == Some(crate::core::cli_agent::AgentStatus::Working);
                                if is_working {
                                    let _ = status_dot.take();
                                    sub_row = sub_row.child(working_matrix_spinner(
                                        self.sidebar_tree_pulse.clone(),
                                        cx.theme().accent,
                                        move || format!("sidebar-working-spinner-{i}"),
                                    ));
                                } else {
                                    let has_custom_dot = !handed_off && status_dot.is_some();
                                    sub_row = sub_row
                                        .when(!handed_off, |row| row.children(status_dot.take()))
                                        .when(!has_custom_dot, |row| {
                                            row.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .size(px(5.))
                                                    .rounded_full()
                                                    .bg(if asleep || handed_off {
                                                        muted
                                                    } else {
                                                        cx.theme().success
                                                    }),
                                            )
                                        });
                                }
                                sub_row = sub_row.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_color(if is_working {
                                            cx.theme().accent
                                        } else {
                                            muted
                                        })
                                        .child(status_label),
                                );
                            }
                            if let Some(detail) = detail_label {
                                if show_dot {
                                    sub_row = sub_row.child(
                                        div()
                                            .flex_shrink_0()
                                            .text_color(muted.opacity(0.6))
                                            .child("·"),
                                    );
                                }
                                sub_row = sub_row.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(muted.opacity(0.85))
                                        .child(detail),
                                );
                            } else if let Some((cwd, _)) = cwd_shown.clone() {
                                sub_row = sub_row.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(muted.opacity(0.85))
                                        .child(cwd),
                                );
                            } else if !show_dot {
                                sub_row = sub_row.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(muted.opacity(0.75))
                                        .child("Shell"),
                                );
                            }
                            col.child(sub_row)
                        })
                        .when_some(git_line, |col, line| col.child(line))
                        .into_any_element(),
                };

                let row = h_flex()
                    .id(("tab-row", i))
                    .debug_selector(move || format!("sidebar-tab-row-{i}"))
                    .relative()
                    // What a screen reader announces and presses: the full
                    // title, not the elided one drawn.
                    .role(gpui::Role::Tab)
                    .aria_label(SharedString::from(title_text.to_string()))
                    .aria_selected(is_active)
                    .group(SharedString::from(format!("tab-row-{i}")))
                    .cursor_pointer()
                    .on_drag(DragTab, {
                        let state = self.reorder.clone();
                        let slots = row_slots.clone();
                        let group_key = group_key.clone();
                        let id = tab.tree_id.get();
                        move |_drag, grab, _window, cx| {
                            cx.stop_propagation();
                            *state.borrow_mut() = Some(
                                Reorder::new(
                                    Surface::SidebarRows(group_key.clone()),
                                    slot,
                                    slots.borrow().clone(),
                                    Axis::Vertical,
                                    px(ROW_GAP),
                                    grab,
                                )
                                .of_tab(id),
                            );
                            cx.new(|_| DragTab)
                        }
                    })
                    .w_full()
                    .h(px(row_h))
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .gap(px(row_metrics::GAP))
                    .px(px(row_metrics::ROW_PAD))
                    .rounded(crate::ui::rounding::ROW_RADIUS)
                    .border_1()
                    .when(is_active, |s| {
                        s.border_color(active_tint.opacity(0.62))
                            .bg(linear_gradient(
                                90.,
                                linear_color_stop(active_tint.opacity(0.26), 0.),
                                linear_color_stop(active_tint.opacity(0.15), 1.),
                            ))
                            .text_color(gpui::rgb(sf.text_selected))
                    })
                    .when(!is_active, |s| {
                        s.border_color(gpui::transparent_black())
                            .text_color(gpui::rgb(sf.text_resting))
                            .hover(|s| s.bg(cx.theme().foreground.opacity(0.04)))
                    })
                    // Faded as well as marked, the way the strip's chip is: the
                    // tabs holding nothing should be the quiet ones in the column.
                    .when(asleep, |s| s.opacity(0.6))
                    .when(row_preview.as_ref().is_some_and(|p| p.from == slot), |s| {
                        s.opacity(0.75)
                    })
                    .child(
                        canvas(
                            {
                                let slots = row_slots.clone();
                                // The row by tab as well as by slot: reordering
                                // reads the slots of one group, a pane dropped
                                // on the sidebar reads every row there is.
                                let by_tab = self.sidebar_slots.clone();
                                let reveal = self.sidebar_reveal.clone();
                                let scroll = self.sidebar_scroll.clone();
                                let id = tab.tree_id.get();
                                // The header sits directly above a group's
                                // first row, one gap away.
                                let lead = match slot == 0 && section.name.is_some() {
                                    true => px(HEADER_HEIGHT + ROW_GAP),
                                    false => px(0.),
                                };
                                move |bounds, window, _cx| {
                                    if let Some(s) = slots.borrow_mut().get_mut(slot) {
                                        *s = bounds;
                                    }
                                    if let Some(s) = by_tab.borrow_mut().get_mut(i) {
                                        *s = bounds;
                                    }
                                    if reveal.get() == Some(id) {
                                        reveal.set(None);
                                        let view = scroll.bounds();
                                        let shift = reveal_shift(
                                            (bounds.top(), bounds.bottom()),
                                            lead,
                                            (view.top(), view.bottom()),
                                        );
                                        if shift != px(0.) {
                                            let mut offset = scroll.offset();
                                            offset.y += shift;
                                            scroll.set_offset(offset);
                                            window.refresh();
                                        }
                                    }
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
                    // Switched on the release, not the press: a press that turns
                    // into a drag is the tab being picked up, and a tab on its
                    // way into another tab's layout must not put itself on
                    // screen on the way there.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, ev, window, cx| {
                        cx.stop_propagation();
                        this.click_tab(i, ev, window, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_tab(i, window, cx);
                        }),
                    )
                    .when(has_group_header && !is_nested_review_child, |row| {
                        // Drawing lives on the group canvas; keep the same text budget.
                        row.child(div().flex_shrink_0().w(px(row_metrics::TREE)))
                    })
                    .child(avatar_el)
                    // Leading, like the chip's: the trailing end of a row is
                    // the badge's, and the close button fades in over it.
                    .when(zoomed, |row| {
                        row.child(self.zoom_mark(("sidebar-zoom", i), cx))
                    })
                    .when(asleep, |row| {
                        row.child(self.sleep_mark(("sidebar-asleep", i), cx))
                    })
                    .child(label_region)
                    .children(status_dot)
                    .when(show_badges && badge_pos < 9, |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(20.))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if is_active {
                                    gpui::rgb(sf.text_selected).into()
                                } else {
                                    cx.theme().muted_foreground
                                })
                                .child(tab_badge_label(badge_pos)),
                        )
                    })
                    .when(!(show_badges && badge_pos < 9), |row| {
                        row.child(
                            // Reserve a slot instead of masking text with an opaque fill.
                            h_flex()
                                .debug_selector(move || format!("sidebar-close-{i}"))
                                .flex_shrink_0()
                                .w(px(crate::ui::tab_strip::MIN_TARGET))
                                .opacity(0.)
                                .group_hover(SharedString::from(format!("tab-row-{i}")), |s| {
                                    s.opacity(1.)
                                })
                                .child(
                                    crate::ui::tab_strip::hit_target(
                                        Button::new(("sidebar-close", i))
                                            .icon(IconName::Close)
                                            .custom(
                                                ButtonCustomVariant::new(cx)
                                                    .color(
                                                        cx.theme().muted_foreground.opacity(0.05),
                                                    )
                                                    .hover(cx.theme().foreground.opacity(0.08))
                                                    .active(cx.theme().foreground.opacity(0.12)),
                                            )
                                            .xsmall(),
                                    )
                                    .tooltip(t(L10nKey::TabContextCloseTab))
                                    // Held here, because the row behind it
                                    // switches tabs on the release too:
                                    // without this the same click closes
                                    // tab `i` and then activates whichever
                                    // tab slid into its place.
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.close_tab(i, window, cx);
                                        },
                                    )),
                                ),
                        )
                    });

                let menu_app = cx.entity().downgrade();
                let row_with_menu = row.context_menu(move |menu, window, cx| {
                    Tty7App::tab_context_menu(menu, i, true, &menu_app, window, cx)
                });
                let wrapped = div()
                    .id(("tab-row-slot", i))
                    .w_full()
                    .when(is_nested_review_child, |w| {
                        let indent = if has_group_header { 52. } else { 28. };
                        w.pl(px(indent))
                    })
                    .child(row_with_menu);
                rows.push(wrapped);
            }

            // An empty pinned group is still drawn: it is kept until deleted.
            if row_count == 0 && section.pinned().is_none() {
                continue;
            }

            let row_display: Vec<usize> = match &row_preview {
                Some(p) => {
                    if let Some(order) =
                        reordered_rows(&keys, groups, &group_key, &visible_tabs, p.from, p.target)
                    {
                        reorder::set_pending(
                            &self.reorder,
                            &Surface::SidebarRows(group_key.clone()),
                            order,
                        );
                    }
                    p.order.clone()
                }
                None => (0..rows.len()).collect(),
            };
            let mut rows: Vec<Option<Stateful<Div>>> = rows.into_iter().map(Some).collect();
            let rows: Vec<AnyElement> = row_display
                .into_iter()
                .map(|slot| match &row_preview {
                    Some(p) if p.from == slot => deferred(
                        rows[slot]
                            .take()
                            .expect("each slot emitted once")
                            .relative()
                            .top(p.held),
                    )
                    .into_any_element(),
                    Some(p) => {
                        let offset = p.offsets[slot].as_f32();
                        rows[slot]
                            .take()
                            .expect("each slot emitted once")
                            .with_animation(
                                (
                                    SharedString::from(format!("row-slide-{}", p.generation)),
                                    slot,
                                ),
                                Animation::new(std::time::Duration::from_millis(REORDER_SLIDE_MS))
                                    .with_easing(ease_out_quint()),
                                move |el, delta| el.top(px(offset * (1. - delta))),
                            )
                            .into_any_element()
                    }
                    None => rows[slot]
                        .take()
                        .expect("each slot emitted once")
                        .into_any_element(),
                })
                .collect();
            // A pinned group carries a mark. It is the only thing separating
            // it on sight from a derived one — they behave differently (a
            // `cd` moves a tab out of a repo group and never out of this
            // one), and a group pinned on a real repo would otherwise print a
            // header identical to that repo's.
            let pinned_id = section.pinned();
            let pinned = pinned_id.is_some();
            let pinned_folder: Option<SharedString> = pinned_id
                .and_then(|id| groups.get(id))
                .and_then(|g| g.folder.clone())
                .map(SharedString::from);
            let auto_key_here = group_key.as_ref().and_then(GroupKey::auto).cloned();
            let renaming_group = self
                .group_rename
                .as_ref()
                .filter(|r| Some(r.group) == pinned_id)
                .map(|r| r.input.clone());
            let is_card = section.name.is_some();
            let first_tab_in_group = visible_by_section[group_ix].first().copied();
            let group_git_click = first_tab_in_group
                .and_then(|ix| git_click(&self.tabs[ix], window, cx).map(|(h, c)| (ix, h, c)));
            let show_files_row = is_card && !folded && shared_git.is_some();
            let header = section.name.clone().map(|name| {
                let ts = window.text_system();
                let show_add = group_key.is_some();
                let show_pin_btn = pinned || auto_key_here.is_some();
                let action_count = usize::from(show_add) + usize::from(show_pin_btn);
                let actions_w = if action_count > 0 {
                    action_count as f32 * row_metrics::HEADER_ACTION
                        + (action_count.saturating_sub(1)) as f32 * 2.
                        + row_metrics::GAP
                } else {
                    0.
                };
                let avail = (row_metrics::header_budget(width)
                    - row_metrics::AVATAR
                    - row_metrics::HEADER_ICON
                    - 2. * row_metrics::GAP
                    - actions_w)
                    .max(HEADER_NAME_FLOOR);
                let label = elide_label(&ts, &header_font, header_name_size, &name, avail);
                let hover_group = SharedString::from(format!("sidebar-group-{group_ix}"));
                let header_fill = if active_group {
                    cx.theme().accent.opacity(0.06)
                } else {
                    card_header_bg
                };
                let trailing_actions = h_flex()
                    .ml_auto()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(2.))
                    .when(show_add, |bar| {
                        let key = group_key.clone().expect("show_add requires group key");
                        let group_title = name.clone();
                        let target_ink = cx.theme().muted_foreground.opacity(0.85);
                        bar.child(
                            div()
                                .id(("sidebar-group-add", group_ix))
                                .when(cfg!(test), |b| {
                                    b.debug_selector(move || {
                                        format!("sidebar-group-add-{group_ix}")
                                    })
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(row_metrics::HEADER_ACTION))
                                .cursor_pointer()
                                .tooltip(move |window, cx| {
                                    gpui_component::tooltip::Tooltip::new(t(
                                        L10nKey::SidebarGroupNewTab,
                                    ))
                                    .build(window, cx)
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.open_agent_wheel(
                                            key.clone(),
                                            group_title.clone(),
                                            ev.position,
                                            window,
                                            cx,
                                        );
                                    }),
                                )
                                .child(
                                    div()
                                        .size(px(21.))
                                        .rounded(px(6.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .bg(cx.theme().muted_foreground.opacity(0.06))
                                        .border_1()
                                        .border_color(divider.opacity(0.65))
                                        .hover(|s| {
                                            s.bg(cx.theme().muted_foreground.opacity(0.16))
                                                .border_color(cx.theme().foreground.opacity(0.28))
                                        })
                                        .child(
                                            div()
                                                .size(px(12.))
                                                .rounded_full()
                                                .border_1()
                                                .border_color(target_ink)
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(
                                                    div()
                                                        .size(px(4.))
                                                        .rounded_full()
                                                        .bg(target_ink),
                                                ),
                                        ),
                                ),
                        )
                    })
                    .when_some(pinned_id, |bar, id| {
                        let tip = if pinned_folder.is_some() {
                            L10nKey::SidebarPinnedFolderMark
                        } else {
                            L10nKey::SidebarPinnedGroupMark
                        };
                        bar.child(
                            div()
                                .id(("sidebar-group-pin-mark", group_ix))
                                .debug_selector(|| "sidebar-group-pin-mark".into())
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(row_metrics::HEADER_ACTION))
                                .cursor_pointer()
                                .tooltip(move |window, cx| {
                                    gpui_component::tooltip::Tooltip::new(format!(
                                        "{} · {}",
                                        t(tip),
                                        t(L10nKey::SidebarUnpinGroup),
                                    ))
                                    .build(window, cx)
                                })
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, _window, cx| {
                                    cx.stop_propagation();
                                    this.delete_group(id, cx);
                                }))
                                .child(
                                    div()
                                        .size(px(20.))
                                        .rounded_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .bg(cx.theme().accent.opacity(0.08))
                                        .border_1()
                                        .border_color(cx.theme().accent.opacity(0.25))
                                        .text_color(cx.theme().accent)
                                        .hover(|s| s.bg(cx.theme().accent.opacity(0.16)))
                                        .child(
                                            Icon::empty().path(PIN_MARK).size(px(PIN_MARK_SIZE)),
                                        ),
                                ),
                        )
                    })
                    .when(!pinned, |bar| {
                        bar.when_some(auto_key_here.clone(), |bar, auto| {
                            bar.child(
                                div()
                                    .id(("sidebar-group-pin", group_ix))
                                    .when(cfg!(test), |b| {
                                        b.debug_selector(move || {
                                            format!("sidebar-group-pin-{group_ix}")
                                        })
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .size(px(row_metrics::HEADER_ACTION))
                                    .cursor_pointer()
                                    .tooltip(move |window, cx| {
                                        gpui_component::tooltip::Tooltip::new(t(
                                            L10nKey::SidebarPinGroup,
                                        ))
                                        .build(window, cx)
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(
                                            move |this, _: &MouseDownEvent, _window, cx| {
                                                cx.stop_propagation();
                                                this.pin_auto_group(auto.clone(), cx);
                                            },
                                        ),
                                    )
                                    .child(
                                        div()
                                            .size(px(20.))
                                            .rounded_full()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .bg(cx.theme().muted_foreground.opacity(0.05))
                                            .border_1()
                                            .border_color(divider.opacity(0.55))
                                            .text_color(cx.theme().muted_foreground)
                                            .hover(|s| {
                                                s.bg(cx.theme().accent.opacity(0.16))
                                                    .border_color(cx.theme().accent.opacity(0.35))
                                                    .text_color(cx.theme().accent)
                                            })
                                            .child(
                                                Icon::empty()
                                                    .path(PIN_MARK)
                                                    .size(px(PIN_MARK_SIZE)),
                                            ),
                                    ),
                            )
                        })
                    });
                let bar = h_flex()
                    .id(("sidebar-group", group_ix))
                    .group(hover_group.clone())
                    .relative()
                    .w_full()
                    .items_center()
                    .gap(px(6.))
                    .pl(px(8.))
                    .pr(px(4.))
                    .h(px(HEADER_HEIGHT))
                    .flex_shrink_0()
                    .bg(header_fill)
                    .when(
                        !folded && (row_count > 0 || pinned || show_files_row),
                        |bar| bar.border_b_1().border_color(divider.opacity(0.55)),
                    )
                    .text_size(px(header_size))
                    .text_color(cx.theme().muted_foreground)
                    .font_features(tabular())
                    .hover(|s| s.text_color(cx.theme().foreground))
                    .on_click(cx.listener({
                        let key = group_key.clone();
                        move |this, _, _window, cx| this.toggle_sidebar_group(key.as_ref(), cx)
                    }))
                    .when_some(group_slot, |header, slot| {
                        let (surface, slot, slots) = match slot {
                            HeaderSlot::Pinned(s) => {
                                (Surface::PinnedGroups, s, pinned_rects.clone())
                            }
                            HeaderSlot::Auto(s) => (Surface::SidebarGroups, s, group_slots.clone()),
                        };
                        let auto = auto_key_here.clone();
                        crate::ui::reorder::cursor_grab(header).on_drag(DragGroup, {
                            let state = self.reorder.clone();
                            move |_drag, grab, _window, cx| {
                                cx.stop_propagation();
                                let reorder = Reorder::new(
                                    surface.clone(),
                                    slot,
                                    slots.borrow().clone(),
                                    Axis::Vertical,
                                    px(GROUP_GAP),
                                    grab,
                                );
                                // An auto header says which group it is, so
                                // letting it go above the divider can pin it.
                                *state.borrow_mut() = Some(match auto.clone() {
                                    Some(key) => reorder.of_auto(key),
                                    None => reorder,
                                });
                                cx.new(|_| DragGroup)
                            }
                        })
                    })
                    .child(
                        div().flex_shrink_0().child(
                            Icon::new(if folded {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            })
                            .xsmall(),
                        ),
                    )
                    .child(
                        div().flex_shrink_0().child(
                            Icon::empty()
                                .path("icons/folder.svg")
                                .size(px(row_metrics::AVATAR)),
                        ),
                    )
                    .child(match renaming_group {
                        Some(input) => div()
                            .id(("sidebar-group-rename", group_ix))
                            .flex_1()
                            .min_w_0()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(Input::new(&input).appearance(false).px_0())
                            .into_any_element(),
                        None => div()
                            .id(("sidebar-group-name", group_ix))
                            .debug_selector(move || format!("sidebar-group-name-{group_ix}"))
                            .flex_shrink_0()
                            .min_w_0()
                            .truncate()
                            .text_size(px(header_name_size))
                            .text_color(cx.theme().foreground)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(label)
                            .when_some(pinned_folder.clone(), |name, folder| {
                                name.tooltip(move |window, cx| {
                                    gpui_component::tooltip::Tooltip::new(folder.clone())
                                        .build(window, cx)
                                })
                            })
                            .into_any_element(),
                    })
                    .child(trailing_actions);
                let app = cx.entity().downgrade();
                match (pinned_id, auto_key_here.clone()) {
                    (Some(id), _) => {
                        let has_folder = pinned_folder.is_some();
                        bar.context_menu(move |menu, window, cx| {
                            pinned_header_menu(
                                menu,
                                id,
                                has_folder,
                                workspace_is_local,
                                &app,
                                window,
                                cx,
                            )
                        })
                        .into_any_element()
                    }
                    (None, Some(key)) => bar
                        .context_menu(move |menu, _window, _cx| {
                            auto_header_menu(menu, key.clone(), &app)
                        })
                        .into_any_element(),
                    (None, None) => bar.into_any_element(),
                }
            });

            let files_row = show_files_row.then(|| {
                let status = &shared_git.as_ref().expect("checked").status;
                let has_diff = status.added > 0 || status.removed > 0;
                let label = if has_diff { "Files & Diff" } else { "Files" };
                let explorer_selected = group_git_click
                    .as_ref()
                    .is_some_and(|(_, host, cwd)| self.diff_explorer_matches(*host, cwd, cx));
                let tree_left =
                    row_metrics::ROW_INSET + 1. + row_metrics::ROW_PAD + row_metrics::TREE_X + 0.5;
                h_flex()
                    .id(("sidebar-group-files", group_ix))
                    .when(cfg!(test), |row| {
                        row.debug_selector(move || format!("sidebar-group-files-{group_ix}"))
                    })
                    .relative()
                    .flex_shrink_0()
                    .w_full()
                    .h(px(FILES_ROW_HEIGHT))
                    .items_center()
                    .justify_between()
                    .pl(px(tree_left + 12.))
                    .pr(px(10.))
                    .border_b_1()
                    .border_color(divider.opacity(0.35))
                    .text_size(px(11.))
                    .text_color(if explorer_selected {
                        cx.theme().foreground
                    } else {
                        cx.theme().muted_foreground
                    })
                    .when(explorer_selected, |row| {
                        row.bg(cx.theme().sidebar_accent)
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .font_features(tabular())
                    .when_some(group_git_click.clone(), |row, (ix, host, cwd)| {
                        row.cursor_pointer()
                            .when(!explorer_selected, |r| {
                                r.hover(|s| {
                                    s.bg(cx.theme().foreground.opacity(0.035))
                                        .text_color(cx.theme().foreground)
                                })
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    this.activate(ix, window, cx);
                                    this.toggle_files_diff_workspace(
                                        host,
                                        cwd.clone(),
                                        has_diff,
                                        window,
                                        cx,
                                    );
                                }),
                            )
                    })
                    .child(
                        div()
                            .absolute()
                            .left(px(tree_left - 2.5))
                            .top(px((FILES_ROW_HEIGHT - 5.) / 2.))
                            .size(px(5.))
                            .rounded_full()
                            .bg(if has_diff {
                                cx.theme().accent.opacity(0.8)
                            } else {
                                cx.theme().muted_foreground.opacity(0.55)
                            }),
                    )
                    .child(div().truncate().child(label))
                    .when(has_diff, |row| {
                        row.child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(5.))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .when(status.added > 0, |c| {
                                    c.child(
                                        div()
                                            .text_color(added_ink)
                                            .child(format!("+{}", status.added)),
                                    )
                                })
                                .when(status.removed > 0, |c| {
                                    c.child(
                                        div()
                                            .text_color(removed_ink)
                                            .child(format!("−{}", status.removed)),
                                    )
                                }),
                        )
                    })
            });

            // A tab in the air makes the difference between the two kinds of
            // group visible: the ones that can take it stay lit, the ones
            // that cannot fade back. Until a drag is under way they look
            // alike, and this is where a user finds out which is which
            // without being told.
            let takes_drops = pinned || (lifted_is_kept && n >= first_unpinned);
            let (preview, slot) = match group_slot {
                Some(HeaderSlot::Pinned(s)) => (pinned_preview.as_ref(), Some(s)),
                Some(HeaderSlot::Auto(s)) => (group_preview.as_ref(), Some(s)),
                None => (None, None),
            };
            // An empty pinned group says how to fill it, in the place its
            // rows would be: a tab can be dragged onto it, or opened here.
            let empty_row = (row_count == 0 && !folded)
                .then_some(pinned_id)
                .flatten()
                .map(|id| {
                    h_flex()
                        .id(("sidebar-group-empty", group_ix))
                        .w_full()
                        .h(px(ROW_HEIGHT))
                        .items_center()
                        .gap_2()
                        .pl_2()
                        .rounded(crate::ui::rounding::ROW_RADIUS)
                        .cursor_pointer()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .hover(|s| {
                            s.bg(cx.theme().foreground.opacity(0.04))
                                .text_color(cx.theme().sidebar_foreground)
                        })
                        .child(
                            div()
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .justify_center()
                                .size(px(row_metrics::AVATAR))
                                .child(Icon::empty().path("icons/plus.svg").xsmall()),
                        )
                        .child(t(L10nKey::SidebarGroupNewTab))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.new_tab_in_group(GroupKey::Pinned(id), window, cx)
                        }))
                });
            let rows_body = (!rows.is_empty() || empty_row.is_some()).then(|| {
                v_flex()
                    .flex_shrink_0()
                    .w_full()
                    .gap(px(ROW_GAP))
                    .when(is_card, |b| b.px(px(row_metrics::ROW_INSET)).py(px(4.)))
                    .children(rows)
                    .children(empty_row)
            });
            let block = v_flex()
                .debug_selector(move || format!("sidebar-group-card-{group_ix}"))
                .relative()
                .flex_shrink_0()
                .w_full()
                .when(is_card, |b| {
                    b.rounded(crate::ui::rounding::CARD_RADIUS)
                        .border_1()
                        .border_color(if active_group {
                            cx.theme().accent.opacity(0.28)
                        } else {
                            card_border
                        })
                        .bg(card_bg)
                        .overflow_hidden()
                })
                .when(preview.is_some_and(|p| Some(p.from) == slot), |b| {
                    b.opacity(0.75)
                })
                .when(lifting_row && !takes_drops, |b| b.opacity(0.4))
                .when(
                    pinned_id.is_some_and(|id| over_group == Some(reorder::Regroup::Into(id))),
                    |b| {
                        b.rounded(crate::ui::rounding::CARD_RADIUS)
                            .bg(cx.theme().drag_border.opacity(0.15))
                    },
                )
                .children(header)
                .children(files_row)
                .children(rows_body)
                .when(is_card && active_group, |b| {
                    b.child(
                        div()
                            .debug_selector(move || format!("sidebar-active-group-{group_ix}"))
                            .absolute()
                            .left_0()
                            .top(px((HEADER_HEIGHT - ACTIVE_BAR_HEIGHT) / 2.))
                            .w(px(3.))
                            .h(px(ACTIVE_BAR_HEIGHT))
                            .rounded_r(px(2.))
                            .bg(cx.theme().accent.opacity(0.6)),
                    )
                })
                .child(
                    canvas(
                        {
                            let slots = match group_slot {
                                Some(HeaderSlot::Pinned(_)) => pinned_rects.clone(),
                                _ => group_slots.clone(),
                            };
                            let landing = self.sidebar_group_slots.clone();
                            // Only a pinned group is recorded, so a drag
                            // looking for somewhere to land finds nothing over
                            // an auto group or over Ungrouped.
                            move |bounds, _window, _cx| {
                                if let Some(slot) = slot
                                    && let Some(s) = slots.borrow_mut().get_mut(slot)
                                {
                                    *s = bounds;
                                }
                                if let Some(id) = pinned_id {
                                    landing.borrow_mut().push((id, bounds));
                                }
                            }
                        },
                        {
                            let slots = row_slots.clone();
                            let pulse = self.sidebar_tree_pulse.clone();
                            let working = cx.theme().accent;
                            let waiting = cx.theme().warning;
                            let handoff_ink = cx.theme().success;
                            let has_header = section.name.is_some();
                            let handoff_pairs = handoff_pairs.clone();
                            let review_pairs = review_pairs.clone();
                            let review_parent_slots = review_parent_slots.clone();
                            move |bounds, _, window, cx| {
                                if folded {
                                    return;
                                }
                                let rows_ref = slots.borrow();
                                if has_header {
                                    let root_y = bounds.top().as_f32()
                                        + HEADER_HEIGHT
                                        + if show_files_row {
                                            FILES_ROW_HEIGHT / 2. + 2.5
                                        } else {
                                            0.
                                        };
                                    let scale = window.scale_factor();
                                    let mut branches: Vec<_> = rows_ref
                                        .iter()
                                        .enumerate()
                                        .zip(tree_statuses.iter().copied())
                                        .zip(tree_agents.iter().copied())
                                        .filter(|(((slot, row), _), _)| {
                                            row.size.height > px(0.)
                                                && review_parent_slots
                                                    .get(*slot)
                                                    .copied()
                                                    .flatten()
                                                    .is_none()
                                        })
                                        .map(|(((_, row), status), agent)| TreeBranchItem {
                                            branch: TreeBranch::for_row(*row, root_y, scale),
                                            status,
                                            agent,
                                        })
                                        .collect();
                                    branches.sort_by(|a, b| {
                                        a.branch.tip.y.partial_cmp(&b.branch.tip.y).unwrap()
                                    });
                                    paint_sidebar_tree(
                                        &branches, tree_ink, working, waiting, &pulse, window, cx,
                                    );
                                    if !handoff_pairs.is_empty() {
                                        paint_handoff_links(
                                            &handoff_pairs,
                                            &rows_ref,
                                            has_header,
                                            handoff_ink,
                                            window,
                                        );
                                    }
                                }
                                if !review_pairs.is_empty() {
                                    paint_review_links(
                                        &review_pairs,
                                        &rows_ref,
                                        &tree_statuses,
                                        &tree_agents,
                                        has_header,
                                        tree_ink,
                                        working,
                                        waiting,
                                        &pulse,
                                        window,
                                        cx,
                                    );
                                }
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                );

            any_rows = true;
            list = list.child(match (preview, slot) {
                (Some(p), Some(slot)) if p.from == slot => {
                    deferred(block.relative().top(p.held)).into_any_element()
                }
                (Some(p), Some(slot)) => {
                    let offset = p.offsets[slot].as_f32();
                    block
                        .with_animation(
                            (
                                SharedString::from(format!("group-slide-{}", p.generation)),
                                slot,
                            ),
                            Animation::new(std::time::Duration::from_millis(REORDER_SLIDE_MS))
                                .with_easing(ease_out_quint()),
                            move |el, delta| el.top(px(offset * (1. - delta))),
                        )
                        .into_any_element()
                }
                _ => block.into_any_element(),
            });
        }
        if !reveal_drawn {
            self.sidebar_reveal.set(None);
        }
        if show_divider && !divider_drawn {
            list = list.child(self.sidebar_divider(divider_lit, divider_zone, cx));
        }
        if let Some(recent_section) =
            self.render_recent_tasks_section(&query, divider, rail_fill, now_ms, cx)
        {
            list = list.child(recent_section);
        }

        // The room under the last row. Right-clicking a row opens that tab's
        // menu, so the list's own — new tab, new group — lives here rather
        // than on the list, where it would open over every row's as well.
        // It keeps a row's height when the list scrolls, so there is always
        // somewhere to click.
        list = list.child(
            div()
                .id("tab-sidebar-empty")
                .flex_1()
                .min_h(px(ROW_HEIGHT))
                .context_menu({
                    let app = cx.entity().downgrade();
                    move |menu, _window, _cx| {
                        let new_tab = app.clone();
                        let new_group = app.clone();
                        menu.min_w(px(200.))
                            .item(PopupMenuItem::new(t(L10nKey::AppMenuNewTab)).on_click(
                                move |_, window, cx| {
                                    let _ = new_tab.update(cx, |this, cx| this.new_tab(window, cx));
                                },
                            ))
                            .item(PopupMenuItem::new(t(L10nKey::SidebarNewGroup)).on_click(
                                move |_, window, cx| {
                                    let _ = new_group
                                        .update(cx, |this, cx| this.new_empty_group(window, cx));
                                },
                            ))
                    }
                }),
        );

        if !any_rows && !query.is_empty() {
            list = list.child(
                div()
                    .px_2()
                    .py_3()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(crate::ui::i18n::t_fmt(
                        crate::ui::i18n::L10nKey::SettingsNothingMatches,
                        &[("query", &query)],
                    )),
            );
        }

        // On screen at rest unless the Appearance switch says otherwise; then
        // these two tiles wait for the pointer to reach the rail. The mark
        // stays either way — it names the window rather than doing anything.
        let auto_hide_chrome = cx.global::<Config>().auto_hide_titlebar_buttons;
        let chrome_shown = crate::ui::app::titlebar_chrome_shown(
            auto_hide_chrome,
            self.sidebar_chrome_hover.get(),
        );
        let controls = h_flex()
            .flex_shrink_0()
            .title_strip_row(px(TITLE_BAR_BORDER), cx.theme().transparent)
            .justify_end()
            .gap(px(2.))
            .pr(px(RAIL_INSET))
            .when_some(crate::ui::app::window_mark(), |row, mark| {
                row.child(
                    div()
                        .flex_shrink_0()
                        .pl(px(crate::ui::app::CONTENT_INSET))
                        .child(mark),
                )
                .child(div().flex_1().min_w(px(GRAB_HANDLE_W)))
            })
            .child(
                crate::ui::app::resting_chrome(div().occlude().flex_shrink_0(), chrome_shown)
                    // These are the same controls as the collapsed title bar's
                    // pair. Keep their hit targets and glyphs unchanged when
                    // the sidebar opens, rather than switching to row-sized tiles.
                    .child(self.new_tab_button("sidebar-add", cx)),
            )
            .child(
                crate::ui::app::resting_chrome(div().occlude().flex_shrink_0(), chrome_shown)
                    .child(
                        crate::ui::tab_strip::chrome_tile(
                            Button::new("sidebar-collapse")
                                .icon(Icon::empty().path("icons/panel-left.svg")),
                            false,
                            cx,
                        )
                        .rounded_lg()
                        .accessible_label(t(L10nKey::TabTooltipHideSidebar))
                        .tooltip_element(crate::ui::tab_strip::chord_tooltip(
                            t(L10nKey::TabTooltipHideSidebar),
                            "ToggleLeftPanel",
                            cx,
                        ))
                        .on_click(cx.listener(|this, _, _window, cx| this.toggle_left_panel(cx))),
                    ),
            );
        let brand_glow = cx.theme().accent;
        let brand_track = cx.theme().muted_foreground.blend(brand_glow.opacity(0.22));
        let brand_arc = canvas(
            |_, _, _| {},
            move |bounds, _, window, _cx| {
                if bounds.size.width <= px(24.) {
                    return;
                }
                let left = bounds.left() + px(8.);
                let right = bounds.right() - px(8.);
                let span = (right - left).as_f32();
                let base_y = bounds.bottom() - px(6.);
                let rise = px((span / 20.).clamp(8., 11.));
                let orbit = |t: f32, offset: f32| {
                    gpui::point(
                        left + (right - left) * t,
                        base_y - rise * (4. * t * (1. - t)) + px(offset),
                    )
                };
                // Two exact halves let the track fade at both ends using GPUI's
                // two-stop gradients, without a string of visibly joined segments.
                for (offset, width, alpha) in [
                    (5., 0.6, 0.04),
                    (3., 0.7, 0.10),
                    (0., 3., 0.06),
                    (0., 0.85, 0.44),
                ] {
                    for (start, end, from, to) in [(0., 0.5, 0., alpha), (0.5, 1., alpha, 0.)] {
                        let a = orbit(start, offset);
                        let b = orbit(end, offset);
                        let mut path = gpui::PathBuilder::stroke(px(width));
                        path.move_to(a);
                        path.curve_to(b, gpui::point((a.x + b.x) / 2., base_y - rise + px(offset)));
                        if let Ok(path) = path.build() {
                            window.paint_path(
                                path,
                                linear_gradient(
                                    90.,
                                    linear_color_stop(brand_track.opacity(from), 0.),
                                    linear_color_stop(brand_track.opacity(to), 1.),
                                ),
                            );
                        }
                    }
                }
                let mut dot = |at, radius: f32, ink| {
                    window.paint_quad(
                        gpui::fill(
                            Bounds::new(
                                at - gpui::point(px(radius), px(radius)),
                                gpui::size(px(radius * 2.), px(radius * 2.)),
                            ),
                            ink,
                        )
                        .corner_radii(gpui::Corners::all(px(radius))),
                    );
                };
                // Even spacing preserves symmetry; leave the central pair room to glow.
                let intervals = ((span / 40.).round() as usize).clamp(3, 9) * 2;
                for n in 1..intervals {
                    let t = n as f32 / intervals as f32;
                    if ((t - 0.5) * span).abs() < 17.5 {
                        continue;
                    }
                    let fade = 4. * t * (1. - t);
                    dot(orbit(t, 0.), 0.6, brand_track.opacity(0.32 * fade));
                }
                // Keep the pair 15px apart as the sidebar resizes.
                for offset in [-7.5, 7.5] {
                    let t = 0.5 + offset / span;
                    let at = orbit(t, 0.);
                    for (radius, alpha) in [
                        (5., 0.015),
                        (4.4, 0.022),
                        (3.8, 0.035),
                        (3.2, 0.055),
                        (2.6, 0.09),
                        (2., 0.15),
                        (1.5, 0.28),
                        (1.1, 0.72),
                    ] {
                        dot(at, radius, brand_glow.opacity(alpha));
                    }
                    dot(at, 0.5, brand_glow.blend(gpui::white().opacity(0.70)));
                }
            },
        )
        .w_full()
        .h(px(22.));
        let brand = v_flex()
            .flex_shrink_0()
            .pt(px(6.))
            .pb(px(4.))
            .items_center()
            .justify_center()
            .gap(px(2.))
            .px(px(RAIL_INSET))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.))
                    .max_w_full()
                    .child(
                        div()
                            .relative()
                            .size(px(32.))
                            .flex_shrink_0()
                            .child(
                                gpui::svg()
                                    .path("icons/xview-branches.svg")
                                    .size(px(32.))
                                    .text_color(cx.theme().accent.opacity(0.55)),
                            )
                            .child(
                                div().absolute().inset_0().child(
                                    gpui::svg()
                                        .path("icons/xview-mark.svg")
                                        .size(px(32.))
                                        .text_color(cx.theme().accent),
                                ),
                            ),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(22.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(cx.theme().foreground)
                                    .child("xview"),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(10.5))
                                    .text_color(cx.theme().muted_foreground.opacity(0.85))
                                    .child(t(L10nKey::SidebarProductTagline)),
                            ),
                    ),
            )
            .child(brand_arc);
        let running_count = self
            .tabs
            .iter()
            .filter(|tab| {
                tab.agent_status(cx) == Some(crate::core::cli_agent::AgentStatus::Working)
            })
            .count();
        let settings_open = self.has_settings() || self.settings_window.is_some();
        let workspace_footer = h_flex()
            .w(px(width - 1.))
            .flex_shrink_0()
            .h(px(38.))
            .items_center()
            .justify_between()
            .gap(px(6.))
            .px(px(RAIL_INSET))
            .border_t_1()
            .border_color(cx.theme().sidebar_border)
            .child(
                div()
                    .debug_selector(|| "sidebar-workspace-head".into())
                    .flex_1()
                    .min_w_0()
                    .child(self.workspace_head(cx)),
            )
            .when(running_count > 0, |footer| {
                footer.child(
                    h_flex()
                        .debug_selector(|| "sidebar-running-count".into())
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(5.))
                        .text_size(px(11.))
                        .text_color(cx.theme().muted_foreground)
                        .font_features(tabular())
                        .child(div().size(px(5.5)).rounded_full().bg(cx.theme().success))
                        .child(t_fmt(
                            L10nKey::SidebarRunningCount,
                            &[("n", &running_count.to_string())],
                        )),
                )
            })
            .child(
                div()
                    .debug_selector(|| "sidebar-settings".into())
                    .occlude()
                    .flex_shrink_0()
                    .child(
                        crate::ui::tab_strip::chrome_tile_sized(
                            Button::new("sidebar-settings").icon(Icon::new(IconName::Settings)),
                            28.,
                            crate::ui::tab_strip::RAIL_TILE_GLYPH,
                            settings_open,
                            cx,
                        )
                        .rounded(px(7.))
                        .cursor_pointer()
                        .accessible_label(t(L10nKey::SettingsWindowTitle))
                        .tooltip_element(crate::ui::tab_strip::chord_tooltip(
                            t(L10nKey::SettingsWindowTitle),
                            "OpenSettings",
                            cx,
                        ))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_settings(window, cx);
                        })),
                    ),
            );

        let container: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));
        // Read while there is still a `cx` to read it from: the drag handler
        // below only ever sees a `Window`, and the cap it clamps against has to
        // be the same one the layout applies or the sidebar springs back from
        // wherever it was dropped.
        let others_floor = self.right_panel_floor(window, cx) + self.document_floor(cx);
        let backing = canvas(
            {
                let container = container.clone();
                move |bounds, _window, _cx| container.set(Some(bounds))
            },
            {
                let container = container.clone();
                let width_cell = self.sidebar_width.clone();
                let dragging = self.sidebar_dragging.clone();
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
                            let max = crate::ui::app::side_panel_max(
                                window.viewport_size().width.as_f32(),
                                MIN_SIDEBAR_WIDTH,
                                others_floor,
                            );
                            width_cell.set(raw.clamp(MIN_SIDEBAR_WIDTH, max));
                            window.refresh();
                        }
                    });
                    window.on_mouse_event({
                        let width_cell = width_cell.clone();
                        let dragging = dragging.clone();
                        move |_ev: &MouseUpEvent, _phase, window, cx| {
                            if !dragging.get() {
                                return;
                            }
                            dragging.set(false);
                            let w = width_cell.get();
                            let cfg = cx.global_mut::<Config>();
                            if cfg.sidebar_width != w {
                                cfg.sidebar_width = w;
                                cfg.save();
                            }
                            window.refresh();
                        }
                    });
                }
            },
        )
        .absolute()
        .size_full();

        let handle_active = self.sidebar_dragging.get();
        let handle = div()
            .group("sidebar-resize")
            .occlude()
            .absolute()
            .top_0()
            .right(px(-(RESIZE_HANDLE_WIDTH / 2.)))
            .w(px(RESIZE_HANDLE_WIDTH))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_col_resize()
            .child(
                div()
                    .w(px(1.))
                    .h_full()
                    .when(handle_active, |d| d.bg(cx.theme().drag_border))
                    .group_hover("sidebar-resize", |s| s.bg(cx.theme().drag_border)),
            )
            .on_mouse_down(MouseButton::Left, {
                let dragging = self.sidebar_dragging.clone();
                move |_ev, window, _cx| {
                    dragging.set(true);
                    window.refresh();
                }
            });

        div()
            .relative()
            .flex_shrink_0()
            .w(px(width))
            .h_full()
            .bg(crate::ui::theme::rail_surface_color(cx))
            .border_r(crate::ui::theme::hairline(window))
            .border_color(cx.theme().sidebar_border)
            .child(backing)
            .child(
                // Real pixels, not `size_full`: the rail's own width is a
                // definite `px`, but a percentage off it is still a percentage,
                // and on the passes that size this column from its content it
                // resolves against nothing. Everything below asks for `w_full`
                // — the tab rows, their group blocks, the scroll area — so one
                // unresolved link here collapsed the whole chain and every row
                // fell back to hugging the longest tab name. Border-box takes
                // the rail's 1px right border off the content width.
                v_flex()
                    .w(px(width - 1.))
                    .h_full()
                    .child(crate::ui::app::title_bar_drag(
                        controls.id("sidebar-titlebar-drag"),
                        "sidebar-titlebar-drag",
                        window,
                        cx,
                    ))
                    .child(brand)
                    .child(projects_header)
                    .child(list)
                    .child(workspace_footer),
            )
            .child(handle)
            .when(auto_hide_chrome, |rail| {
                rail.child(crate::ui::app::hover_sheet(
                    "sidebar-chrome-hover",
                    &self.sidebar_chrome_hover,
                ))
            })
    }

    /// Triggers an asynchronous host-aware scan for recent historical agent
    /// sessions while respecting `RECENT_TASKS_REFRESH_SECS` cooldowns.
    pub(crate) fn maybe_refresh_sidebar_recent(&mut self, cx: &mut Context<Self>) {
        if !cx.global::<Config>().sidebar_show_recent_tasks {
            return;
        }
        let host_id = self.spawn_host(cx);
        if self.sidebar_recent.host != Some(host_id) {
            self.sidebar_recent.host = Some(host_id);
            self.sidebar_recent.sessions = crate::ui::app::last_sessions(host_id);
            self.sidebar_recent.expanded.clear();
            self.sidebar_recent.show_all_projects = false;
            self.sidebar_recent.in_flight = false;
            self.sidebar_recent.last_fetched = None;
            self.sidebar_recent.generation = self.sidebar_recent.generation.wrapping_add(1);
        }
        if cfg!(test) || self.sidebar_recent.in_flight {
            return;
        }
        let stale = self
            .sidebar_recent
            .last_fetched
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(RECENT_TASKS_REFRESH_SECS));
        if !stale {
            return;
        }
        let Some(host) = self.active_host(cx) else {
            return;
        };
        let mut known_dirs: Vec<PathBuf> = self
            .tabs
            .iter()
            .flat_map(|t| t.pane.terminals())
            .filter_map(|leaf| leaf.read(cx).spawnable_cwd())
            .collect();
        known_dirs.sort();
        known_dirs.dedup();

        self.sidebar_recent.in_flight = true;
        let generation = self.sidebar_recent.generation;
        crate::ui::host_ops::HostOps::run(
            host,
            cx,
            move |h| h.agent_sessions(&known_dirs),
            move |this, found, cx| {
                if this.sidebar_recent.generation != generation
                    || this.sidebar_recent.host != Some(host_id)
                {
                    return;
                }
                this.sidebar_recent.in_flight = false;
                this.sidebar_recent.last_fetched = Some(Instant::now());
                match found {
                    Ok(sessions) => {
                        crate::ui::app::remember_sessions(host_id, sessions.clone());
                        if this.sidebar_recent.sessions != sessions {
                            this.sidebar_recent.sessions = sessions;
                            cx.notify();
                        }
                    }
                    Err(e) => {
                        log::warn!("listing sidebar recent agent sessions: {e}");
                    }
                }
            },
        );
    }

    fn render_recent_tasks_section(
        &self,
        query: &str,
        divider: gpui::Hsla,
        rail_fill: gpui::Hsla,
        now_ms: u64,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let cfg = cx.global::<Config>();
        if !cfg.sidebar_show_recent_tasks {
            return None;
        }
        let active_sessions = collect_active_session_keys(&self.tabs, cx);
        let mut cache = self.sidebar_recent.groups_cache.borrow_mut();
        if cache.as_ref().is_none_or(|c| {
            c.sessions != self.sidebar_recent.sessions
                || c.active != active_sessions
                || c.hidden != cfg.hidden_agent_sessions
                || c.query != query
        }) {
            *cache = Some(RecentGroupsCache {
                groups: build_recent_task_groups(
                    &self.sidebar_recent.sessions,
                    &active_sessions,
                    &cfg.hidden_agent_sessions,
                    query,
                ),
                sessions: self.sidebar_recent.sessions.clone(),
                active: active_sessions,
                hidden: cfg.hidden_agent_sessions.clone(),
                query: query.to_string(),
            });
        }
        let groups = &cache.as_ref().unwrap().groups;
        if groups.is_empty() {
            return None;
        }

        let total_projects = groups.len();
        let filtering = !query.trim().is_empty();
        let visible_limit = if filtering || self.sidebar_recent.show_all_projects {
            total_projects
        } else {
            RECENT_TASKS_DEFAULT_PROJECTS.min(total_projects)
        };
        let home = crate::ui::path_display::home_for_host(cx, self.spawn_host(cx));

        let mut section = v_flex()
            .id("sidebar-recent-tasks")
            .flex_shrink_0()
            .w_full()
            .gap(px(2.))
            .child(
                div()
                    .flex_shrink_0()
                    .w_full()
                    .h(px(1.))
                    .bg(divider.opacity(0.45))
                    .my(px(4.)),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .items_center()
                    .gap(px(6.))
                    .px(px(2.))
                    .py(px(2.))
                    .text_size(px(11.5))
                    .text_color(cx.theme().muted_foreground)
                    .font_features(tabular())
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .child(t(L10nKey::SidebarRecentTasksLabel)),
                    )
                    .child(
                        div()
                            .px(px(5.))
                            .py(px(1.))
                            .rounded(px(5.))
                            .bg(cx.theme().muted_foreground.opacity(0.14))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground.opacity(0.85))
                            .child(total_projects.to_string()),
                    ),
            );

        for (idx, group) in groups.iter().take(visible_limit).enumerate() {
            let expanded = filtering || self.sidebar_recent.expanded.contains(&group.dir);
            let dir_toggle = group.dir.clone();
            let dir_menu = group.dir.clone();
            let app_menu = cx.entity().downgrade();
            let dir_tip = crate::ui::home::display_path(&group.dir, home.as_deref());

            let project_row = h_flex()
                .id(("sidebar-recent-project", idx))
                .debug_selector(move || format!("sidebar-recent-project-{idx}"))
                .flex_shrink_0()
                .w_full()
                .h(px(ROW_HEIGHT))
                .items_center()
                .gap(px(6.))
                .px(px(4.))
                .rounded(crate::ui::rounding::ROW_RADIUS)
                .cursor_pointer()
                .hover(|s| s.bg(cx.theme().foreground.opacity(0.04)))
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(dir_tip.clone()).build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _window, cx| {
                    if !this.sidebar_recent.expanded.remove(&dir_toggle) {
                        this.sidebar_recent.expanded.insert(dir_toggle.clone());
                    }
                    cx.notify();
                }))
                .context_menu(move |menu, _window, _cx| {
                    let app = app_menu.clone();
                    let dir = dir_menu.clone();
                    menu.min_w(px(180.)).item(
                        PopupMenuItem::new(t(L10nKey::SidebarRecentNewTabHere)).on_click(
                            move |_, window, cx| {
                                let _ = app.update(cx, |this, cx| {
                                    this.new_tab_at(dir.clone(), window, cx);
                                });
                            },
                        ),
                    )
                })
                .child(
                    Icon::new(if expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size(px(12.))
                    .flex_shrink_0()
                    .text_color(cx.theme().muted_foreground),
                )
                .child(
                    gpui::svg()
                        .path("icons/folder.svg")
                        .size(px(13.))
                        .flex_shrink_0()
                        .text_color(cx.theme().muted_foreground),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.5))
                        .text_color(cx.theme().foreground.opacity(0.9))
                        .child(group.label.clone()),
                );

            section = section.child(project_row);

            if expanded {
                for (s_idx, session) in group.sessions.iter().enumerate() {
                    let agent = session.agent;
                    let session_id = session.id.clone();
                    let session_id_menu = session.id.clone();
                    let session_id_copy = session.id.clone();
                    let session_id_hide = session.id.clone();
                    let cwd = session.cwd.clone();
                    let cwd_menu = session.cwd.clone();
                    let can_fork =
                        crate::ui::agent_launch::fork_line(agent, &session.id, &cfg.agent_launch)
                            .is_some();
                    let age = format_relative_age(session.updated.saturating_mul(1000), now_ms);
                    let tip_title = session.title.clone();
                    let tip_sub = format!(
                        "{} · {}",
                        agent.display_name(),
                        crate::ui::home::display_path(&group.dir, home.as_deref())
                    );
                    let app_menu = cx.entity().downgrade();

                    let avatar: AnyElement = if let Some(path) = agent.colour_icon_path() {
                        gpui::img(path)
                            .flex_shrink_0()
                            .size(px(14.))
                            .into_any_element()
                    } else {
                        let ink = if !crate::ui::presets::needs_edge(agent.accent_rgb(), rail_fill)
                        {
                            gpui::rgb(agent.accent_rgb()).into()
                        } else {
                            cx.theme().foreground
                        };
                        gpui::svg()
                            .path(agent.icon_path())
                            .flex_shrink_0()
                            .size(px(14.))
                            .text_color(ink)
                            .into_any_element()
                    };

                    let item_row = h_flex()
                        .id(("sidebar-recent-session", (idx << 8) | s_idx))
                        .debug_selector(move || format!("sidebar-recent-session-{idx}-{s_idx}"))
                        .flex_shrink_0()
                        .w_full()
                        .h(px(28.))
                        .items_center()
                        .gap(px(6.))
                        .pl(px(22.))
                        .pr(px(4.))
                        .rounded(crate::ui::rounding::ROW_RADIUS)
                        .cursor_pointer()
                        .hover(|s| s.bg(cx.theme().foreground.opacity(0.04)))
                        .tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(format!("{tip_title}\n{tip_sub}"))
                                .build(window, cx)
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.resume_session(agent, &session_id, cwd.clone(), false, window, cx);
                        }))
                        .context_menu(move |menu, _window, _cx| {
                            let app_resume = app_menu.clone();
                            let app_fork = app_menu.clone();
                            let app_hide = app_menu.clone();
                            let sid_resume = session_id_menu.clone();
                            let sid_fork = session_id_menu.clone();
                            let sid_copy = session_id_copy.clone();
                            let sid_hide = session_id_hide.clone();
                            let cwd_resume = cwd_menu.clone();
                            let cwd_fork = cwd_menu.clone();
                            let mut menu = menu.min_w(px(190.)).item(
                                PopupMenuItem::new(t(L10nKey::SessionActionResume)).on_click(
                                    move |_, window, cx| {
                                        let _ = app_resume.update(cx, |this, cx| {
                                            this.resume_session(
                                                agent,
                                                &sid_resume,
                                                cwd_resume.clone(),
                                                false,
                                                window,
                                                cx,
                                            );
                                        });
                                    },
                                ),
                            );
                            if can_fork {
                                menu = menu.item(
                                    PopupMenuItem::new(t(L10nKey::CmdForkSession)).on_click(
                                        move |_, window, cx| {
                                            let _ = app_fork.update(cx, |this, cx| {
                                                this.resume_session(
                                                    agent,
                                                    &sid_fork,
                                                    cwd_fork.clone(),
                                                    true,
                                                    window,
                                                    cx,
                                                );
                                            });
                                        },
                                    ),
                                );
                            }
                            menu.item(
                                PopupMenuItem::new(t(L10nKey::AppMenuCopySessionId)).on_click(
                                    move |_, _window, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            sid_copy.clone(),
                                        ));
                                    },
                                ),
                            )
                            .separator()
                            .item(
                                PopupMenuItem::new(t(L10nKey::SessionActionHide)).on_click(
                                    move |_, _window, cx| {
                                        let _ = app_hide.update(cx, |this, cx| {
                                            this.update_config(cx, |cfg| {
                                                cfg.hidden_agent_sessions
                                                    .insert(session_key(agent, &sid_hide));
                                            });
                                            cx.notify();
                                        });
                                    },
                                ),
                            )
                        })
                        .child(avatar)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(cx.theme().foreground.opacity(0.85))
                                .child(session.title.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(10.5))
                                .font_features(tabular())
                                .text_color(cx.theme().muted_foreground)
                                .child(age),
                        );

                    section = section.child(item_row);
                }
            }
        }

        if !filtering && total_projects > RECENT_TASKS_DEFAULT_PROJECTS {
            let label = if self.sidebar_recent.show_all_projects {
                t(L10nKey::SidebarRecentShowLess).to_string()
            } else {
                t_fmt(
                    L10nKey::SidebarRecentShowMore,
                    &[(
                        "n",
                        &(total_projects - RECENT_TASKS_DEFAULT_PROJECTS).to_string(),
                    )],
                )
            };
            section = section.child(
                h_flex()
                    .id("sidebar-recent-toggle-more")
                    .debug_selector(|| "sidebar-recent-toggle-more".to_string())
                    .flex_shrink_0()
                    .w_full()
                    .h(px(26.))
                    .items_center()
                    .px(px(6.))
                    .rounded(crate::ui::rounding::ROW_RADIUS)
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .text_color(cx.theme().muted_foreground)
                    .hover(|s| {
                        s.bg(cx.theme().foreground.opacity(0.04))
                            .text_color(cx.theme().foreground)
                    })
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.sidebar_recent.show_all_projects =
                            !this.sidebar_recent.show_all_projects;
                        cx.notify();
                    }))
                    .child(label),
            );
        }

        Some(section.into_any_element())
    }

    /// The boundary between the kept groups and the derived ones, recording
    /// where it lies so a drag next frame can tell which side it is on.
    ///
    /// Not drawn at rest — the mark on each kept header already says which
    /// side a group is on, and a hairline across the list was one more rule
    /// for the eye to cross. It keeps its place in the layout all the same, so
    /// nothing jumps when a drag starts, and shows as a line only while it is
    /// the target: when letting go would pin a header or hand a tab back.
    ///
    /// With nothing pinned yet it only appears while an auto header is being
    /// carried, and then as a drop zone rather than a hairline: a one-pixel
    /// line at the very top of the list is not something anyone could aim
    /// above. `lit` while letting go would pin the header, or hand a kept tab
    /// back to auto grouping.
    fn sidebar_divider(&self, lit: bool, zone: bool, cx: &Context<Self>) -> AnyElement {
        let bounds = self.sidebar_divider.clone();
        let ink = match (lit, zone) {
            (true, _) => cx.theme().drag_border,
            (false, true) => cx.theme().sidebar_border,
            (false, false) => gpui::transparent_black(),
        };
        let body = match zone {
            true => h_flex()
                .h(px(ROW_HEIGHT))
                .w_full()
                .items_center()
                .justify_center()
                .rounded(crate::ui::rounding::CARD_RADIUS)
                .border_1()
                .border_color(ink)
                .when(lit, |d| d.bg(cx.theme().drag_border.opacity(0.15)))
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(t(L10nKey::SidebarDropToPin))
                .into_any_element(),
            false => div()
                .w_full()
                .h(px(if lit { 2. } else { 1. }))
                .bg(ink)
                .into_any_element(),
        };
        v_flex()
            .id("sidebar-divider")
            .flex_shrink_0()
            .relative()
            .w_full()
            .px_2()
            .map(|d| match zone {
                true => d.pt(px(4.)).pb(px(2.)),
                // The rule takes up the gap between two groups instead of
                // adding one of its own: as a child of the list it would
                // otherwise sit between two `GROUP_GAP`s, and kept groups
                // stood more than twice as far from the rest as groups stand
                // from each other.
                false => d.h(px(GROUP_GAP)).my(px(-GROUP_GAP)).justify_center(),
            })
            .child(
                canvas(move |b, _window, _cx| bounds.set(Some(b)), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
            .child(body)
            .into_any_element()
    }

    /// What the sidebar row hid: the full title, the full branch and diff
    /// counts, the working directory, and the remote host the avatar only
    /// dots. `None` when the row showed everything — a card would add noise,
    /// not information. The host is included even for an untruncated row,
    /// because the title strips the `user@host:` prefix the avatar cannot
    /// spell out.
    ///
    /// Every line is decided by comparing what the row rendered against the
    /// string it was elided from. Both come from the row itself: deriving
    /// them here a second time is how a renamed tab ended up with a name the
    /// row shortened and the card refused to expand.
    fn sidebar_info(
        &self,
        tab: &crate::ui::app::Tab,
        window: &mut Window,
        cx: &gpui::App,
        shown: &SidebarRowShown,
    ) -> Option<SidebarInfo> {
        let elided = |pair: &Option<(SharedString, SharedString)>| {
            pair.as_ref()
                .filter(|(shown, full)| shown != full)
                .map(|(_, full)| full.clone())
        };
        let mut info = SidebarInfo {
            title: elided(&shown.title),
            branch: shown
                .branch
                .as_ref()
                .filter(|(shown, full, _, _)| shown != full)
                .map(|(_, full, added, removed)| (full.clone(), *added, *removed)),
            // The cwd only earns a card line when it was rendered *and*
            // elided: a repo row already shows the full path as its title, so
            // repeating the cwd under it would be noise, not information.
            cwd: elided(&shown.cwd),
            host: None,
        };
        // The host is read off the same leaf the title and cwd came from; a
        // split tab whose panes sit on different machines would otherwise
        // name whichever one happens to be first.
        if let Some(target) = tab.pane.focused_or_first(window, cx).and_then(|leaf| {
            leaf.read(cx)
                .remote_context()
                .map(|r| SharedString::from(r.target.clone()))
        }) {
            info.host = Some(target);
        }
        (info.title.is_some() || info.branch.is_some() || info.cwd.is_some() || info.host.is_some())
            .then_some(info)
    }

    /// Where a tab being dragged in the sidebar would land if let go now,
    /// when that is somewhere other than a new place in its own group.
    ///
    /// Over a pinned group it did not come from, into that group; anywhere
    /// below the divider, back to auto grouping — but only for a tab that is
    /// in a pinned group, since one that is not already is auto grouped and
    /// a drag that would change nothing offers nothing, falling back to plain
    /// reordering.
    ///
    /// No auto group is a target. Its membership is decided by its tabs'
    /// cwds, so "put this tab in tty7" is a request the sidebar has no honest
    /// way to honour; the only thing a drop below the divider can mean is
    /// "stop keeping this tab by hand".
    fn sidebar_regroup_target(&self, window: &Window) -> Option<reorder::Regroup> {
        let dragged = crate::ui::reorder::dragged_sidebar_tab(&self.reorder)?;
        let here = self
            .tabs
            .iter()
            .find(|t| t.tree_id.get() == dragged)
            .and_then(|t| t.group.get())
            .filter(|g| self.sidebar_groups.contains(*g));
        let pointer = window.mouse_position();
        if let Some((id, _)) = self
            .sidebar_group_slots
            .borrow()
            .iter()
            .find(|(_, bounds)| bounds.contains(&pointer))
        {
            return (Some(*id) != here).then_some(reorder::Regroup::Into(*id));
        }
        let below = self
            .sidebar_divider
            .get()
            .is_some_and(|d| pointer.y >= d.origin.y);
        (below && here.is_some()).then_some(reorder::Regroup::ToAuto)
    }

    /// The pinned groups there are, in sidebar order, with the name each
    /// header reads — for menus that offer them.
    pub(crate) fn pinned_group_names(&self) -> Vec<(GroupId, String)> {
        let names = pinned_names(&self.sidebar_groups.pinned);
        self.sidebar_groups
            .pinned
            .iter()
            .map(|g| g.id)
            .zip(names)
            .collect()
    }

    /// Change this workspace's groups, and send the change to the machine so
    /// every other window onto the workspace draws it too.
    pub(crate) fn edit_groups(
        &mut self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut WorkspaceGroups),
    ) {
        edit(&mut self.sidebar_groups);
        // Up as one `WorkspaceSetGroups`, queued ahead of any `TabSetGroup`
        // the same edit made — which the save below sends.
        crate::ui::tree_sync::push_groups(cx, self.workspace, self.sidebar_groups.clone());
        self.save_session(cx);
        cx.notify();
    }

    /// Take the workspace's groups as another window, or the machine, has them.
    ///
    /// Every tab's [`EntryWatch`](crate::core::group_key::EntryWatch) starts
    /// over from where it is. A folder that arrives from elsewhere is not one
    /// this window's tabs walked into — and in particular, a window that drew
    /// a frame before its copy of the groups landed saw no folders at all, so
    /// without this every tab sitting in a pinned folder at launch would read
    /// the groups landing as an entry, and a tab dragged out of its folder
    /// group would be pulled back in on every start. The window that pinned
    /// the folder gathers the tabs itself and says so tab by tab.
    pub(crate) fn adopt_sidebar_groups(&mut self, groups: WorkspaceGroups, cx: &mut Context<Self>) {
        if self.sidebar_groups == groups {
            return;
        }
        self.sidebar_groups = groups;
        for tab in &self.tabs {
            tab.folder_watch
                .set(crate::core::group_key::EntryWatch::baseline());
        }
        cx.notify();
    }

    /// Put the dragged tab where it was dropped.
    ///
    /// By id rather than index: a drag is several frames long, and a tab
    /// closing anywhere else in that time would shift every index after it.
    pub(crate) fn regroup_tab(
        &mut self,
        tab: tty7_core::core::machine::TabId,
        target: reorder::Regroup,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.tabs.iter().position(|t| t.tree_id.get() == tab) else {
            return;
        };
        let group = match target {
            reorder::Regroup::Into(id) => Some(id),
            reorder::Regroup::ToAuto => None,
        };
        self.set_tab_group(index, group, cx);
    }

    /// Put tab `index` in pinned group `group`, or hand it back to auto
    /// grouping when `group` is `None`.
    pub(crate) fn set_tab_group(
        &mut self,
        index: usize,
        group: Option<GroupId>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        tab.group.set(group);
        // Carries the move to the daemon as a `TabSetGroup`, so another
        // window on the same workspace sees it too.
        self.save_session(cx);
        cx.notify();
    }

    /// Put tab `index` in group `key`. An auto group's members are decided by
    /// their cwds, so a tab goes into one by pinning the group, as its
    /// header's pin does — the tab joins in the same edit.
    pub(crate) fn move_tab_to(&mut self, index: usize, key: GroupKey, cx: &mut Context<Self>) {
        match key {
            GroupKey::Pinned(id) => self.set_tab_group(index, Some(id), cx),
            GroupKey::Auto(auto) => self.pin_auto_group_with(auto, Some(index), cx),
        }
    }

    /// A name no pinned group is using yet, for a group about to be made.
    ///
    /// The placeholder only has to be unique — the rename box opens on it
    /// selected, so the first keystroke replaces it. Unique still matters:
    /// two headers reading the same name are two groups nobody can tell
    /// apart.
    fn fresh_group_name(&self) -> String {
        let taken: Vec<String> = self
            .pinned_group_names()
            .into_iter()
            .map(|(_, n)| n)
            .collect();
        let base = t(L10nKey::SidebarNewGroupName).to_string();
        (1..)
            .map(|n| match n {
                1 => base.clone(),
                n => format!("{base} {n}"),
            })
            .find(|candidate| !taken.contains(candidate))
            .expect("an unbounded range always reaches an untaken name")
    }

    /// Make a new label group, put tab `index` in it, and open its header for
    /// renaming.
    ///
    /// No dialog: the tab is in the group before a character is typed, so
    /// what the name is being given to is on screen while it is chosen.
    pub(crate) fn new_tab_group(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let group = PinnedGroup::label(self.fresh_group_name());
        let id = group.id;
        if let Some(tab) = self.tabs.get(index) {
            tab.group.set(Some(id));
        }
        self.edit_groups(cx, |groups| groups.pinned.push(group));
        self.start_group_rename(id, window, cx);
    }

    /// Make a new, empty label group and open its header for renaming — the
    /// palette's "New Group". It stays on screen empty until a tab is dragged
    /// into it or opened from its header.
    pub(crate) fn new_empty_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let group = PinnedGroup::label(self.fresh_group_name());
        let id = group.id;
        self.edit_groups(cx, |groups| groups.pinned.push(group));
        self.start_group_rename(id, window, cx);
    }

    /// Keep the auto group `key`: pin it, with the tabs in it now.
    ///
    /// A repo group becomes a folder group on the repo's home, so tabs that
    /// walk into the repo later join it too, and it reads the repo's name
    /// until renamed. A host group has no folder on this workspace's machine
    /// to keep, so it becomes a label group named after the host.
    ///
    /// The fold comes along: a group that was shut stays shut, rather than
    /// springing open in its new place.
    pub(crate) fn pin_auto_group(&mut self, key: AutoKey, cx: &mut Context<Self>) {
        self.pin_auto_group_with(key, None, cx);
    }

    /// [`pin_auto_group`](Self::pin_auto_group), taking tab `also` into the
    /// new group in the same edit.
    fn pin_auto_group_with(&mut self, key: AutoKey, also: Option<usize>, cx: &mut Context<Self>) {
        let mut group = match &key {
            AutoKey::Repo(root) => PinnedGroup::folder(root),
            AutoKey::SshHost(host) => PinnedGroup::label(host.clone()),
        };
        group.collapsed = self.sidebar_groups.auto_collapsed.contains(&key);
        // A repo whose folder is already kept — a tab dragged out of that
        // group while still in the repo is drawn under the repo again — joins
        // the kept group rather than making a second: two groups keeping one
        // folder split its tabs between them by nothing but list order.
        let kept = group.folder.as_deref().and_then(|folder| {
            self.sidebar_groups
                .pinned
                .iter()
                .find(|g| g.folder.as_deref() == Some(folder))
                .map(|g| g.id)
        });
        let id = kept.unwrap_or(group.id);
        let wanted = Some(GroupKey::Auto(key.clone()));
        for (i, (tab, place)) in self
            .tabs
            .iter()
            .zip(self.sidebar_group_keys(cx))
            .enumerate()
        {
            if place == wanted || also == Some(i) {
                tab.group.set(Some(id));
            }
        }
        self.edit_groups(cx, |groups| {
            groups.auto_collapsed.retain(|k| *k != key);
            if kept.is_none() {
                groups.pinned.push(group);
            }
        });
    }

    /// Pin `folder` as a group of its own — a folder dropped from Finder, or
    /// "Pin as Group" in the file tree. Pinning one that is already pinned
    /// does nothing: two groups keeping one folder would split its tabs
    /// between them by nothing but list order.
    ///
    /// Tabs already sitting in the folder are gathered in on the next frame,
    /// the way a tab walking in would be: the folder is new, so each of them
    /// has just "entered" it as far as [`EntryWatch`](crate::core::group_key::EntryWatch) can tell.
    pub(crate) fn pin_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) -> GroupId {
        let spelled = folder.to_string_lossy();
        if let Some(kept) = self
            .sidebar_groups
            .pinned
            .iter()
            .find(|g| g.folder.as_deref() == Some(&*spelled))
        {
            return kept.id;
        }
        let group = PinnedGroup::folder(&folder);
        let id = group.id;
        self.edit_groups(cx, |groups| groups.pinned.push(group));
        id
    }

    /// The palette's "Open Folder as Group…": pick a folder on this computer,
    /// pin it, and open a tab in it — "open" is the promise, and an empty group
    /// with nothing in it would not keep it.
    pub(crate) fn open_folder_as_group(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |this, window, cx| {
                    let id = this.pin_folder(path, cx);
                    this.new_tab_in_group(GroupKey::Pinned(id), window, cx);
                });
            }
        })
        .detach();
    }

    /// Folders dropped on the sidebar from Finder or Explorer, pinned as
    /// groups. Anything that is not a directory is let fall: a file names no
    /// group, and guessing its parent would pin something nobody pointed at.
    ///
    /// Only on a workspace on this computer. A dropped path is this
    /// machine's, and a folder group keeps a directory on the workspace's
    /// host — on a remote one the same spelling names something else, or
    /// nothing at all.
    pub(crate) fn pin_dropped_folders(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if crate::core::session::WorkspaceStore::all(cx)
            .get(self.workspace)
            .is_some_and(|w| w.is_remote())
        {
            return;
        }
        for path in paths.iter().filter(|p| p.is_dir()) {
            self.pin_folder(path.clone(), cx);
        }
    }

    /// Delete pinned group `id`. Its tabs are not closed — they go back to
    /// auto grouping, which is where a tab nobody filed by hand belongs.
    ///
    /// Unpinning a folder group is the same act: the group stops being kept,
    /// and its tabs fall back to the auto groups their cwds resolve to.
    pub(crate) fn delete_group(&mut self, id: GroupId, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            if tab.group.get() == Some(id) {
                tab.group.set(None);
            }
        }
        if self.group_rename.as_ref().is_some_and(|r| r.group == id) {
            self.group_rename = None;
        }
        self.edit_groups(cx, |groups| groups.pinned.retain(|g| g.id != id));
    }

    /// Point pinned group `id` at `folder`, or make it a label group when
    /// `folder` is `None`.
    ///
    /// A folder group nobody renamed reads its folder's name, and would read
    /// nothing once the folder is gone — so clearing the folder keeps the
    /// name it was showing.
    pub(crate) fn set_group_folder(
        &mut self,
        id: GroupId,
        folder: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let shown = self
            .pinned_group_names()
            .into_iter()
            .find(|(g, _)| *g == id)
            .map(|(_, n)| n);
        self.edit_groups(cx, |groups| {
            let Some(group) = groups.get_mut(id) else {
                return;
            };
            if folder.is_none() && group.given_name().is_none() {
                group.name = shown;
            }
            group.folder = folder.map(|f| f.to_string_lossy().into_owned());
        });
        for tab in &self.tabs {
            if tab.group.get() == Some(id) {
                tab.folder_watch.set(EntryWatch::baseline());
            }
        }
    }

    /// Ask for a folder for pinned group `id` with the system picker. Only
    /// for a workspace on this machine: the picker browses this computer, and
    /// a path picked here means nothing to a remote one.
    pub(crate) fn pick_group_folder(&mut self, id: GroupId, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| this.set_group_folder(id, Some(path), cx));
            }
        })
        .detach();
    }

    /// The directory the active tab is working in, on the workspace's host —
    /// what "Use Current Tab's Folder" pins a group to.
    pub(crate) fn active_tab_folder(&self, window: &Window, cx: &gpui::App) -> Option<PathBuf> {
        let leaf = self
            .tabs
            .get(self.active)?
            .pane
            .focused_or_first(window, cx)?;
        leaf.read(cx).effective_host_cwd()
    }

    /// Open a tab in the group drawn under `key` — a header's "+" and its
    /// menu's "New Tab".
    ///
    /// A folder group opens in its folder, a repo group in its repo; a label
    /// group has no directory of its own and opens where ⌘T would. The tab
    /// joins a pinned group outright rather than waiting for its cwd to walk
    /// in: a label group has nothing to walk into, and "new tab here" should
    /// not depend on a probe.
    pub(crate) fn new_tab_in_group(
        &mut self,
        key: GroupKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let GroupKey::Auto(AutoKey::SshHost(host)) = &key {
            self.new_tab_on_sidebar_host(host, window, cx);
            return;
        }
        let before = self.tabs.len();
        let folder = match &key {
            GroupKey::Pinned(id) => self
                .sidebar_groups
                .get(*id)
                .and_then(|g| g.folder_path().map(Path::to_path_buf)),
            GroupKey::Auto(AutoKey::Repo(root)) => Some(root.clone()),
            GroupKey::Auto(AutoKey::SshHost(_)) => None,
        };
        let has_folder = folder.is_some();
        match folder {
            Some(folder) => self.new_tab_at(folder, window, cx),
            None => self.new_tab(window, cx),
        }
        if self.tabs.len() == before {
            return;
        }
        self.seat_tab_in_group(self.active, key, has_folder, cx);
    }

    /// Use a pane from the requested host group, never the active tab, which
    /// may belong to another machine. Stale group hints are not connections.
    fn sidebar_host_source(
        &self,
        host: &str,
        cx: &gpui::App,
    ) -> Option<gpui::Entity<crate::terminal::view::TerminalView>> {
        let key = GroupKey::Auto(AutoKey::SshHost(host.into()));
        self.tabs
            .iter()
            .zip(self.sidebar_group_keys(cx))
            .filter(|(_, group)| group.as_ref() == Some(&key))
            .find_map(|(tab, _)| {
                let leaf = tab.pane.first_leaf()?;
                let view = leaf.terminal()?;
                let source = view.read(cx);
                (ssh_host(source.remote_context().as_ref()).as_deref() == Some(host)
                    && !source.terminal.exited
                    && (source.ssh_spec().is_some()
                        || source.remote_context().is_some_and(|r| !r.argv.is_empty())))
                .then(|| view.clone())
            })
    }

    pub(crate) fn new_tab_on_sidebar_host(
        &mut self,
        host: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<crate::ui::pane::PaneSlot> {
        let source = self.sidebar_host_source(host, cx)?;
        let source = source.read(cx);
        let spec = source.ssh_spec();
        let cwd = source.cwd();
        let remote = source.remote_context()?;
        let before = self.tabs.len();
        let slot = if let Some(spec) = spec {
            let spec = crate::ui::ssh_connect::resolve_persisted_ssh_spec(spec, cx);
            self.open_native_ssh_tab(spec, cwd, window, cx);
            if self.tabs.len() == before {
                return None;
            }
            self.tabs[self.active].pane.first_leaf()?
        } else {
            let slot = self.new_tab_slot(cwd, None, window, cx)?;
            let line = crate::terminal::git_data::shell_quote(&remote.argv);
            crate::ui::agent_launch::run_when_ready(&slot, line, cx);
            slot
        };
        self.seat_tab_in_group(
            self.active,
            GroupKey::Auto(AutoKey::SshHost(host.into())),
            false,
            cx,
        );
        Some(slot)
    }

    pub(crate) fn seat_tab_in_group(
        &mut self,
        index: usize,
        key: GroupKey,
        has_folder: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        match key {
            GroupKey::Pinned(id) => {
                tab.group.set(Some(id));
                if has_folder {
                    tab.folder_watch.set(EntryWatch::at(Some(id)));
                }
            }
            GroupKey::Auto(auto) => {
                tab.group.set(None);
                *tab.auto_group.borrow_mut() = Some(auto);
                tab.folder_watch.set(EntryWatch::baseline());
            }
        }
        self.save_session(cx);
        cx.notify();
    }

    /// Put the pinned groups in `order` — indices into the list as it stands.
    pub(crate) fn apply_pinned_order(&mut self, order: &[usize], cx: &mut Context<Self>) {
        let pinned = &self.sidebar_groups.pinned;
        if order.len() != pinned.len() || order.iter().enumerate().all(|(i, &o)| i == o) {
            return;
        }
        let reordered: Vec<PinnedGroup> = order
            .iter()
            .filter_map(|&i| pinned.get(i).cloned())
            .collect();
        if reordered.len() != pinned.len() {
            return;
        }
        self.edit_groups(cx, |groups| groups.pinned = reordered);
    }

    /// Open the header of pinned group `id` for renaming.
    pub(crate) fn start_group_rename(
        &mut self,
        id: GroupId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(current) = self
            .pinned_group_names()
            .into_iter()
            .find(|(g, _)| *g == id)
            .map(|(_, n)| n)
        else {
            return;
        };
        let input = Self::rename_box(current, window, cx);
        let subs = vec![cx.subscribe_in(
            &input,
            window,
            |this, _input, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } | InputEvent::Blur => {
                    this.commit_group_rename(window, cx)
                }
                _ => {}
            },
        )];
        self.group_rename = Some(crate::ui::app::GroupRename {
            group: id,
            input,
            _subs: subs,
        });
        cx.notify();
    }

    /// Write the typed name onto the group being renamed.
    pub(crate) fn commit_group_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rename) = self.group_rename.take() else {
            return;
        };
        let value = rename.input.read(cx).value().trim().to_string();
        self.edit_groups(cx, |groups| {
            let Some(group) = groups.get_mut(rename.group) else {
                return;
            };
            match (value.is_empty(), group.folder.is_some()) {
                // A folder group handed a blank name goes back to reading
                // its folder's — which is how a rename is undone.
                (true, true) => group.name = None,
                // A label group has nothing to fall back on: a blank name
                // would draw an unlabelled header, so it keeps the one it had.
                (true, false) => {}
                (false, _) => group.name = Some(value),
            }
        });
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Fold the group drawn under `key` (`None`: Ungrouped), or unfold it if
    /// it is already shut. Stored with the workspace: a group folded away is a
    /// statement about work you are done with for now, and every window onto
    /// the workspace — and the next launch — should still show it shut.
    pub(crate) fn toggle_sidebar_group(&mut self, key: Option<&GroupKey>, cx: &mut Context<Self>) {
        self.edit_groups(cx, |groups| groups.toggle_folded(key));
    }

    /// Rule 2: a tab whose cwd walks into a pinned folder joins that group, and
    /// a tab in a folder-backed pinned group whose cwd walks out of that folder
    /// follows the new directory (another pinned folder, or back to auto
    /// grouping).
    ///
    /// Run once per frame, before anything asks where a tab is drawn. Every
    /// tab's [`EntryWatch`](crate::core::group_key::EntryWatch) is fed whether
    /// or not the tab is in a pinned group — that is what lets a tab dragged
    /// out of a folder group while it is still inside the folder stay out, and
    /// lets a tab placed in a folder group from outside stay put until it
    /// enters and later leaves. Pure label groups (no folder) never leave on
    /// their own.
    ///
    /// A tab is only looked at once its repo probe has answered. Before that
    /// the question "is it inside" has half an answer — the cwd without the
    /// repo home a worktree is matched by — and recording that half as where
    /// the tab *was* would read the other half landing a frame later as an
    /// entry, pulling every restored worktree tab into its group at launch.
    ///
    /// SSH panes are never looked at: their cwd is on another machine, and a
    /// folder pinned in this workspace names a directory on this one.
    ///
    /// Also where a tab's auto-group hint is refreshed from the live answer
    /// and, when that answer moved, sent up with the tab — so the next launch
    /// draws the tab where it last was instead of in Ungrouped.
    pub(crate) fn settle_sidebar_groups(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        for tab in &self.tabs {
            let before = tab.auto_group.borrow().clone();
            changed |= self.tab_auto_group(tab, cx) != before;
        }
        let Some(cache) = cx.try_global::<GitStatusCache>() else {
            if changed {
                self.save_session(cx);
            }
            return;
        };
        let mut joined = changed;
        for tab in &self.tabs {
            let Some(leaf) = tab.pane.first_leaf() else {
                continue;
            };
            let Some(view) = leaf.terminal() else {
                continue;
            };
            let view = view.read(cx);
            if view.remote_context().is_some() {
                continue;
            }
            let Some(cwd) = view.git_status_cwd() else {
                continue;
            };
            let Some(home) = cache.known_repo_for(view.host_id(), cwd) else {
                continue;
            };
            let inside = self.sidebar_groups.folder_for(Some(cwd), home.as_deref());
            let mut watch = tab.folder_watch.get();
            let transition = watch.observe_change(inside);
            tab.folder_watch.set(watch);
            let current = tab.group.get().filter(|g| self.sidebar_groups.contains(*g));
            if let Some(left) = transition.left
                && current == Some(left)
                && self
                    .sidebar_groups
                    .get(left)
                    .is_some_and(|g| g.folder.is_some())
            {
                tab.group.set(transition.entered);
                joined = true;
            } else if let Some(id) = transition.entered
                && current.is_none()
            {
                tab.group.set(Some(id));
                joined = true;
            }
        }
        if joined {
            self.save_session(cx);
        }
    }

    /// The auto group tab `tab` resolves to (rule 3): the host for an SSH
    /// pane, otherwise the repo its cwd is in, otherwise the cwd itself.
    ///
    /// Remembered on the tab, and the memory is what answers while there is
    /// nothing to go on — a probe in flight, or a pane (a WSL one, say) whose
    /// paths no probe reaches — so a tab does not bounce through Ungrouped
    /// between one answer and the next.
    fn tab_auto_group(&self, tab: &Tab, cx: &gpui::App) -> Option<AutoKey> {
        let resolved = tab.pane.first_leaf().and_then(|leaf| {
            let view = leaf.terminal()?.read(cx);
            let host = ssh_host(view.remote_context().as_ref());
            let cwd = view.git_status_cwd();
            let known = cwd.and_then(|cwd| {
                cx.try_global::<GitStatusCache>()?
                    .known_repo_for(view.host_id(), cwd)
            });
            auto_key(host.as_deref(), cwd, known)
        });
        if let Some(key) = resolved {
            *tab.auto_group.borrow_mut() = key;
        }
        tab.auto_group.borrow().clone()
    }

    /// Where each tab is drawn, in `self.tabs` order: its pinned group, its
    /// auto group, or `None` for Ungrouped (or for the flat list below the
    /// pinned groups, with auto grouping off).
    pub(crate) fn sidebar_group_keys(&self, cx: &gpui::App) -> Vec<Option<GroupKey>> {
        let auto_grouping = cx.global::<Config>().sidebar_auto_grouping;
        self.tabs
            .iter()
            .map(|tab| {
                // Resolved even with auto grouping off, so the remembered
                // answer is warm the moment it is turned back on.
                let auto = self.tab_auto_group(tab, cx);
                place(tab.group.get(), &self.sidebar_groups, auto_grouping, auto)
            })
            .collect()
    }

    pub(crate) fn visual_tab_order(&self, cx: &gpui::App) -> Vec<usize> {
        if cx.global::<Config>().tab_bar_position != crate::core::config::TabBarPosition::Left {
            return (0..self.tabs.len()).collect();
        }
        let keys = self.sidebar_group_keys(cx);
        sidebar_sections(&keys, &self.sidebar_groups)
            .into_iter()
            .flat_map(|s| s.tabs)
            .collect()
    }

    pub(crate) fn visual_tabs_with_project(&self, cx: &gpui::App) -> Vec<(usize, Option<String>)> {
        if cx.global::<Config>().tab_bar_position != crate::core::config::TabBarPosition::Left {
            return (0..self.tabs.len()).map(|i| (i, None)).collect();
        }
        let keys = self.sidebar_group_keys(cx);
        sidebar_sections(&keys, &self.sidebar_groups)
            .into_iter()
            .flat_map(|s| {
                let name = s.name;
                s.tabs.into_iter().map(move |idx| (idx, name.clone()))
            })
            .collect()
    }

    /// The tabs drawn in the same run as `index`, in `self.tabs` order: its
    /// sidebar section on a left tab bar, every tab on a top one. Empty when
    /// no run holds `index`.
    pub(crate) fn tab_run(&self, index: usize, cx: &gpui::App) -> Vec<usize> {
        if cx.global::<Config>().tab_bar_position != crate::core::config::TabBarPosition::Left {
            return (0..self.tabs.len()).collect();
        }
        let keys = self.sidebar_group_keys(cx);
        sidebar_sections(&keys, &self.sidebar_groups)
            .into_iter()
            .map(|s| s.tabs)
            .find(|tabs| tabs.contains(&index))
            .unwrap_or_default()
    }

    pub(crate) fn activate_visual(
        &mut self,
        n: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(&i) = self.visual_tab_order(cx).get(n) {
            self.activate(i, window, cx);
        }
    }

    /// Where a tab about to be spawned in `cwd` goes.
    ///
    /// A tab spawned from one kept in a pinned group joins it, before the cwd
    /// is consulted at all — the cwd says nothing about a group the user
    /// stated by hand. Every caller here spawns from the active tab (the ones
    /// that start from a named tab activate it first), so that is the one to
    /// inherit from. Without this, ⌘T inside a folded group would draw
    /// nothing but the header's count going up by one.
    ///
    /// Otherwise a cwd inside a pinned folder joins that folder's group, and
    /// the auto group is seeded from the repo cache when its probe for that
    /// directory has already landed. A tab's auto group otherwise starts
    /// empty and only fills in once its shell has reported a cwd, which parks
    /// every new tab in Ungrouped at the bottom of the sidebar until then; a
    /// tab spawned from one already in a repo inherits a warm cache, so this
    /// lands it in its group on the first frame.
    pub(crate) fn spawn_group(&self, cwd: Option<&Path>, cx: &gpui::App) -> SpawnPlace {
        let kept = self
            .tabs
            .get(self.active)
            .and_then(|t| t.group.get())
            .filter(|g| self.sidebar_groups.contains(*g));
        let known = cwd.and_then(|cwd| {
            let host = self
                .window_workspace(cx)
                .as_ref()
                .map_or(crate::ui::host_ops::HostId::LOCAL, |ws| ws.target.host_id());
            cx.try_global::<GitStatusCache>()?.known_repo_for(host, cwd)
        });
        let entered = cwd.and_then(|cwd| {
            let home = known.clone().flatten();
            self.sidebar_groups.folder_for(Some(cwd), home.as_deref())
        });
        SpawnPlace {
            group: kept.or(entered),
            entered,
            auto: auto_key(None, cwd, known),
        }
    }
}

/// A header that can be picked up, and which of the two orders it belongs to.
#[derive(Clone, Copy)]
enum HeaderSlot {
    /// Slot `n` among the pinned headers, above the divider.
    Pinned(usize),
    /// Slot `n` among the auto headers, below it.
    Auto(usize),
}

/// One item of a group header's menu, acting on the app when it is chosen.
fn menu_item(
    label: L10nKey,
    app: &gpui::WeakEntity<Tty7App>,
    act: impl Fn(&mut Tty7App, &mut Window, &mut Context<Tty7App>) + 'static,
) -> PopupMenuItem {
    let app = app.clone();
    PopupMenuItem::new(t(label)).on_click(move |_, window, cx| {
        let _ = app.update(cx, |this, cx| act(this, window, cx));
    })
}

/// A pinned group's header menu. Everything about a kept group is the
/// user's to change: its name, the folder it keeps, and whether it is kept at
/// all. Deleting closes nothing — its tabs go back to auto grouping.
///
/// "Set Folder…" asks the system picker, which browses this computer, so it
/// is only offered for a workspace on it; "Use Current Tab's Folder" works
/// anywhere, since the tab's cwd is on the workspace's own host.
fn pinned_header_menu(
    menu: gpui_component::menu::PopupMenu,
    id: GroupId,
    has_folder: bool,
    local: bool,
    app: &gpui::WeakEntity<Tty7App>,
    window: &Window,
    cx: &gpui::App,
) -> gpui_component::menu::PopupMenu {
    let current = app
        .upgrade()
        .and_then(|a| a.read(cx).active_tab_folder(window, cx));
    let mut menu = menu.min_w(px(200.)).item(menu_item(
        L10nKey::SidebarRenameGroup,
        app,
        move |this, w, cx| this.start_group_rename(id, w, cx),
    ));
    if local {
        menu = menu.item(menu_item(
            L10nKey::SidebarSetGroupFolder,
            app,
            move |this, _, cx| this.pick_group_folder(id, cx),
        ));
    }
    menu = menu.item(
        menu_item(
            L10nKey::SidebarUseCurrentTabFolder,
            app,
            move |this, w, cx| {
                if let Some(folder) = this.active_tab_folder(w, cx) {
                    this.set_group_folder(id, Some(folder), cx);
                }
            },
        )
        .disabled(current.is_none()),
    );
    if has_folder {
        menu = menu.item(menu_item(
            L10nKey::SidebarClearGroupFolder,
            app,
            move |this, _, cx| this.set_group_folder(id, None, cx),
        ));
    }
    menu = menu
        .separator()
        .item(menu_item(
            L10nKey::SidebarGroupNewTab,
            app,
            move |this, w, cx| this.new_tab_in_group(GroupKey::Pinned(id), w, cx),
        ))
        .separator();
    if has_folder {
        menu = menu.item(menu_item(
            L10nKey::SidebarUnpinGroup,
            app,
            move |this, _, cx| this.delete_group(id, cx),
        ));
    }
    menu.item(menu_item(
        L10nKey::SidebarDeleteGroup,
        app,
        move |this, _, cx| this.delete_group(id, cx),
    ))
}

/// An auto group's header menu: pin it, or open a tab in it. Nothing else —
/// an auto group is derived, so there is nothing about it to edit until it
/// is pinned, and pinning is always an explicit act.
fn auto_header_menu(
    menu: gpui_component::menu::PopupMenu,
    key: AutoKey,
    app: &gpui::WeakEntity<Tty7App>,
) -> gpui_component::menu::PopupMenu {
    let pin = key.clone();
    let menu = menu.min_w(px(200.)).item(menu_item(
        L10nKey::SidebarPinGroup,
        app,
        move |this, _, cx| this.pin_auto_group(pin.clone(), cx),
    ));
    menu.item(menu_item(
        L10nKey::SidebarGroupNewTab,
        app,
        move |this, w, cx| this.new_tab_in_group(GroupKey::Auto(key.clone()), w, cx),
    ))
}

/// Where a tab about to be spawned goes, worked out before it exists — see
/// [`Tty7App::spawn_group`].
pub(crate) struct SpawnPlace {
    group: Option<GroupId>,
    entered: Option<GroupId>,
    auto: Option<Option<AutoKey>>,
}

impl SpawnPlace {
    /// Seed the auto group with SSH host `host`, for a tab dialling a machine
    /// whose pane has not reported its remote context yet.
    pub(crate) fn on_host(mut self, host: Option<String>) -> Self {
        if let Some(auto) = auto_key(host.as_deref(), None, None) {
            self.auto = Some(auto);
        }
        self
    }

    /// Put `tab` where this says.
    pub(crate) fn seat(&self, tab: &Tab) {
        if let Some(id) = self.group {
            tab.group.set(Some(id));
            if self.entered == Some(id) {
                tab.folder_watch.set(EntryWatch::at(Some(id)));
            }
        }
        if let Some(auto) = &self.auto {
            *tab.auto_group.borrow_mut() = auto.clone();
        }
    }
}

/// The host an SSH pane is on, when it is one.
///
/// A native SSH pane and a shell that has ssh'd onward from a local prompt
/// are grouped alike, by the target they name: in neither case does a `Host`
/// of ours reach the far side, so neither has a repo to probe — the first
/// reports a remote cwd that names nothing here, the second only the local
/// directory the `ssh` was typed in, which says nothing about where its shell
/// now is. The host is the one thing about either that is certain. A WSL pane
/// is not an SSH one: its distro is on this machine, and it keeps the group it
/// had.
fn ssh_host(remote: Option<&crate::daemon::protocol::RemoteContext>) -> Option<String> {
    use crate::daemon::protocol::RemoteKind;
    remote
        .filter(|r| matches!(r.kind, RemoteKind::Ssh | RemoteKind::NativeSsh))
        .map(|r| r.target.clone())
}

#[derive(Debug, PartialEq)]
struct Section {
    key: Option<GroupKey>,
    name: Option<String>,
    tabs: Vec<usize>,
}

impl Section {
    fn pinned(&self) -> Option<GroupId> {
        self.key.as_ref().and_then(GroupKey::pinned)
    }
}

/// How far to move the sidebar's scroll offset so a newly active row shows.
/// A row with any part in view stays put — clicking a row must not move the
/// list under the pointer; one out of view comes in at the nearest edge.
/// `lead` is what sits on top of the row and belongs with it — its group's
/// header, for the first row — so a row coming in from above brings the
/// name of the group it is in, not just itself.
fn reveal_shift(row: (Pixels, Pixels), lead: Pixels, view: (Pixels, Pixels)) -> Pixels {
    let ((top, bottom), (view_top, view_bottom)) = (row, view);
    if bottom <= view_top {
        view_top - (top - lead)
    } else if top >= view_bottom {
        view_bottom - bottom
    } else {
        px(0.)
    }
}

/// The sidebar's sections, top to bottom: every pinned group in the user's
/// order — an empty one too, since a kept group stays until it is deleted —
/// then the auto groups in the order their first tab appears, then
/// Ungrouped.
///
/// Ungrouped only draws a header beside other groups below the divider. With
/// no auto group to set it apart from — grouping off, or nothing resolved
/// yet — it is just the list, and a header over the whole of it would be a
/// label on nothing. The same goes for a sidebar with no groups at all, which
/// comes out as one headerless section holding every tab.
fn sidebar_sections(keys: &[Option<GroupKey>], groups: &WorkspaceGroups) -> Vec<Section> {
    let members = |key: &GroupKey| -> Vec<usize> {
        (0..keys.len())
            .filter(|&i| keys[i].as_ref() == Some(key))
            .collect()
    };
    let mut auto_order: Vec<&AutoKey> = Vec::new();
    for k in keys.iter().flatten().filter_map(GroupKey::auto) {
        if !auto_order.contains(&k) {
            auto_order.push(k);
        }
    }
    let rest: Vec<usize> = (0..keys.len()).filter(|&i| keys[i].is_none()).collect();
    if groups.pinned.is_empty() && auto_order.is_empty() {
        return vec![Section {
            key: None,
            name: None,
            tabs: rest,
        }];
    }
    let pinned = pinned_names(&groups.pinned);
    let auto = auto_names(&auto_order);
    let mut sections: Vec<Section> = groups
        .pinned
        .iter()
        .zip(pinned)
        .map(|(g, name)| {
            let key = GroupKey::Pinned(g.id);
            Section {
                tabs: members(&key),
                key: Some(key),
                name: Some(name),
            }
        })
        .collect();
    sections.extend(auto_order.iter().zip(auto).map(|(k, name)| {
        let key = GroupKey::Auto((*k).clone());
        Section {
            tabs: members(&key),
            key: Some(key),
            name: Some(name),
        }
    }));
    if !rest.is_empty() {
        sections.push(Section {
            key: None,
            name: (!auto_order.is_empty()).then(|| t(L10nKey::SidebarUngroupedGroup).to_string()),
            tabs: rest,
        });
    }
    sections
}

/// A row of the tab menu's "Move to Group".
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MoveTarget {
    pub key: GroupKey,
    pub name: String,
    pub checked: bool,
}

/// Every group the sidebar draws, in its order — pinned and auto alike —
/// with the one tab `index` is in checked.
pub(crate) fn move_targets(
    keys: &[Option<GroupKey>],
    groups: &WorkspaceGroups,
    index: usize,
) -> Vec<MoveTarget> {
    let here = keys.get(index).cloned().flatten();
    sidebar_sections(keys, groups)
        .into_iter()
        .filter_map(|s| {
            let key = s.key?;
            Some(MoveTarget {
                checked: here.as_ref() == Some(&key),
                name: s.name.expect("a section with a key has a header"),
                key,
            })
        })
        .collect()
}

fn reordered_rows(
    keys: &[Option<GroupKey>],
    groups: &WorkspaceGroups,
    group: &Option<GroupKey>,
    visible: &[usize],
    from: usize,
    to: usize,
) -> Option<Vec<usize>> {
    let (&moved, &anchor) = (visible.get(from)?, visible.get(to)?);
    if moved == anchor {
        return None;
    }
    let mut members: Vec<usize> = (0..keys.len()).filter(|&i| keys[i] == *group).collect();
    members.retain(|&i| i != moved);
    let at = members.iter().position(|&i| i == anchor)? + usize::from(to > from);
    members.insert(at, moved);

    let mut out: Vec<usize> = Vec::with_capacity(keys.len());
    for g in sidebar_sections(keys, groups).iter().map(|s| &s.key) {
        if g == group {
            out.extend_from_slice(&members);
        } else {
            out.extend((0..keys.len()).filter(|&i| keys[i] == *g));
        }
    }
    Some(out)
}

/// The tab order that moves auto group `from` to where auto group `to` is.
///
/// Auto groups are ordered by where their first tab sits, so moving one is
/// moving its tabs. Pinned groups keep an order of their own and take no part:
/// their tabs follow the auto groups' here, where they draw no differently.
fn regrouped_order(keys: &[Option<GroupKey>], from: &AutoKey, to: &AutoKey) -> Option<Vec<usize>> {
    if from == to {
        return None;
    }
    let mut order: Vec<&AutoKey> = Vec::new();
    for k in keys.iter().flatten().filter_map(GroupKey::auto) {
        if !order.contains(&k) {
            order.push(k);
        }
    }
    let fi = order.iter().position(|g| *g == from)?;
    let ti = order.iter().position(|g| *g == to)?;
    let moved = order.remove(fi);
    order.insert(ti, moved);

    let auto_of = |i: usize| keys[i].as_ref().and_then(GroupKey::auto);
    let mut out: Vec<usize> = Vec::with_capacity(keys.len());
    for g in &order {
        out.extend((0..keys.len()).filter(|&i| auto_of(i) == Some(*g)));
    }
    out.extend((0..keys.len()).filter(|&i| auto_of(i).is_none()));
    Some(out)
}

/// The order of all pinned groups after the header in visible slot `from` is
/// dropped on slot `to`, as indices into `all`. `shown` is the pinned groups
/// on screen, in order — a search can hide some, and those keep their places.
fn reordered_pinned(
    all: &[GroupId],
    shown: &[GroupId],
    from: usize,
    to: usize,
) -> Option<Vec<usize>> {
    let (&moved, &anchor) = (shown.get(from)?, shown.get(to)?);
    if moved == anchor {
        return None;
    }
    let mut order: Vec<GroupId> = all.to_vec();
    order.retain(|g| *g != moved);
    let at = order.iter().position(|g| *g == anchor)? + usize::from(to > from);
    order.insert(at, moved);
    order
        .iter()
        .map(|g| all.iter().position(|a| a == g))
        .collect()
}

/// Where a click on a tab's diff counts opens the overlay: the focused pane's
/// repo.
fn git_click(
    tab: &Tab,
    window: &Window,
    cx: &gpui::App,
) -> Option<(crate::ui::host_ops::HostId, PathBuf)> {
    tab.pane.focused_or_first(window, cx).and_then(|leaf| {
        let view = leaf.read(cx);
        let cwd = view.git_status_cwd()?.to_path_buf();
        Some((view.host_id(), cwd))
    })
}

#[cfg(test)]
mod fold_tests {
    use super::*;
    use crate::ui::app::test_window::harness_with_tabs;
    use gpui::TestAppContext;

    #[test]
    fn comet_tail_fades_behind_the_head_without_wrapping() {
        let head = 80.;
        assert_eq!(tree_light_strength(head + 1., head), 0.);
        assert_eq!(tree_light_strength(head, head), 1.);
        assert_eq!(tree_light_strength(head - TREE_PULSE_LENGTH, head), 0.);
        assert_eq!(tree_light_strength(head - TREE_PULSE_LENGTH - 1., head), 0.);
        let mut previous = 0.;
        for step in 0..=64 {
            let strength = tree_light_strength(head - TREE_PULSE_LENGTH + step as f32, head);
            assert!(strength >= previous && strength <= 1.);
            previous = strength;
        }
        // A clipped branch must retain the original tail's brightness.
        assert_eq!(
            tree_light_strength(head - TREE_PULSE_LENGTH / 2., head),
            0.5
        );
        assert_eq!(tree_light_strength(0., TREE_PULSE_LENGTH), 0.);
    }

    /// Bounds a row registered for itself while it was on screen. A folded
    /// row leaves the default rectangle behind, and that is what stops a pane
    /// being dropped into a group that is shut.
    fn drawn(app: &Tty7App, i: usize) -> bool {
        app.sidebar_slots.borrow()[i].size.height > px(0.)
    }

    #[gpui::test]
    fn active_project_mark_survives_folding_and_filtering(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 3);
        let alpha = GroupKey::Auto(AutoKey::Repo(PathBuf::from("/w/alpha")));
        app.update(&mut vcx, |app, cx| {
            for i in 0..2 {
                *app.tabs[i].auto_group.borrow_mut() = alpha.auto().cloned();
            }
            app.tabs[0].name = Some("active-only".into());
            app.tabs[1].name = Some("sibling-only".into());
            app.active = 0;
            cx.notify();
        });
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("sidebar-active-group-0").is_some());

        app.update(&mut vcx, |app, cx| {
            app.toggle_sidebar_group(Some(&alpha), cx)
        });
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("sidebar-active-group-0").is_some());
        app.update(&mut vcx, |app, _| assert!(!drawn(app, 0)));

        app.update_in(&mut vcx, |app, window, cx| {
            app.sidebar_search.update(cx, |state, cx| {
                state.set_value("sibling-only", window, cx);
            });
        });
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("sidebar-active-group-0").is_some());
        app.update(&mut vcx, |app, cx| {
            assert!(!drawn(app, 0));
            assert!(drawn(app, 1));
            app.active = 2;
            cx.notify();
        });
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("sidebar-active-group-0").is_none());
    }

    #[gpui::test]
    fn hover_close_has_its_own_slot_and_closes_only_its_row(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);
        app.update(&mut vcx, |app, cx| {
            for tab in &mut app.tabs {
                tab.name =
                    Some("A long session title that must stay clear of the close button".into());
            }
            cx.notify();
        });
        vcx.run_until_parked();
        for (heading_selector, close_selector) in [
            ("sidebar-session-heading-0", "sidebar-close-0"),
            ("sidebar-session-heading-1", "sidebar-close-1"),
        ] {
            let heading = vcx.debug_bounds(heading_selector).unwrap();
            let close = vcx.debug_bounds(close_selector).unwrap();
            assert!(
                heading.right() <= close.left(),
                "the button must never cover text"
            );
            assert!(close.size.width >= px(crate::ui::tab_strip::MIN_TARGET));
            vcx.simulate_mouse_move(close.center(), None, gpui::Modifiers::none());
            vcx.run_until_parked();
            let hovered = vcx.debug_bounds(close_selector).unwrap();
            assert_eq!(close, hovered, "hover must not shift the row layout");
        }
        let close = vcx.debug_bounds("sidebar-close-1").unwrap();
        let kept = app.update(&mut vcx, |app, _| app.tabs[0].tree_id.get());
        vcx.simulate_click(close.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        app.update(&mut vcx, |app, _| {
            assert_eq!(app.tabs.len(), 1);
            assert_eq!(app.tabs[0].tree_id.get(), kept);
            assert_eq!(app.active, 0);
        });
    }

    #[gpui::test]
    fn handoff_chain_renders_sidebar_badges_links_and_top_banner(cx: &mut TestAppContext) {
        use crate::core::cli_agent::CLIAgent;
        use crate::core::handoff::{HandoffChain, HandoffNode};

        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);
        let alpha = GroupKey::Auto(AutoKey::Repo(PathBuf::from("/w/alpha")));
        let (tab_next, tab_prev) = app.update(&mut vcx, |app, cx| {
            for i in 0..2 {
                *app.tabs[i].auto_group.borrow_mut() = alpha.auto().cloned();
            }
            let next_id = app.tabs[0].tree_id.get();
            let prev_id = app.tabs[1].tree_id.get();
            app.handoff_chains.push(HandoffChain {
                id: "chain-ui".into(),
                nodes: vec![
                    HandoffNode {
                        receipt: None,
                        tab_id: prev_id,
                        baton_index: 1,
                        agent: Some(CLIAgent::Antigravity),
                        label: "origin task".into(),
                        doc_path: Some(PathBuf::from(".tmp/handoffs/demo.md")),
                        goal: None,
                        handed_off: false,
                    },
                    HandoffNode {
                        receipt: None,
                        tab_id: next_id,
                        baton_index: 2,
                        agent: Some(CLIAgent::Claude),
                        label: "续接 · origin task".into(),
                        doc_path: Some(PathBuf::from(".tmp/handoffs/demo.md")),
                        goal: Some("进入编码".into()),
                        handed_off: false,
                    },
                ],
            });
            app.active = 0;
            cx.notify();
            (next_id, prev_id)
        });
        vcx.run_until_parked();

        let confirm = vcx.debug_bounds("handoff-confirm").unwrap();
        app.update(&mut vcx, |app, _| {
            assert!(!app.handoff_node_for_tab(tab_prev).unwrap().handed_off);
        });
        vcx.simulate_click(confirm.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("handoff-confirm").is_none());
        app.update(&mut vcx, |app, _| {
            assert!(app.handoff_node_for_tab(tab_prev).unwrap().handed_off);
        });

        assert!(vcx.debug_bounds("sidebar-session-heading-0").is_some());
        assert!(vcx.debug_bounds("sidebar-session-heading-1").is_some());
        assert!(vcx.debug_bounds("sidebar-handoff-badge-0").is_some());
        assert!(vcx.debug_bounds("sidebar-handoff-badge-1").is_some());
        assert!(vcx.debug_bounds("handoff-banner-doc").is_some());
        assert!(vcx.debug_bounds("handoff-banner-prev").is_some());
        assert!(vcx.debug_bounds("handoff-timeline-pill-0").is_some());
        assert!(vcx.debug_bounds("handoff-timeline-pill-1").is_some());

        let prev_btn = vcx.debug_bounds("handoff-banner-prev").unwrap();
        vcx.simulate_click(prev_btn.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        app.update(&mut vcx, |app, _| {
            assert_eq!(app.tabs[app.active].tree_id.get(), tab_prev);
        });

        let pill_next = vcx.debug_bounds("handoff-timeline-pill-1").unwrap();
        vcx.simulate_click(pill_next.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        app.update(&mut vcx, |app, _| {
            assert_eq!(app.tabs[app.active].tree_id.get(), tab_next);
        });
    }

    #[gpui::test]
    fn review_subsession_renders_nested_sidebar_badges_and_top_banner(cx: &mut TestAppContext) {
        use crate::core::cli_agent::CLIAgent;
        use crate::core::review::{ReviewLink, ReviewScope};

        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);
        let alpha = GroupKey::Auto(AutoKey::Repo(PathBuf::from("/w/alpha")));
        let parent_id = app.update(&mut vcx, |app, cx| {
            for i in 0..2 {
                *app.tabs[i].auto_group.borrow_mut() = alpha.auto().cloned();
            }
            let parent_id = app.tabs[0].tree_id.get();
            let child_id = app.tabs[1].tree_id.get();
            app.review_links.push(ReviewLink {
                id: "review-ui".into(),
                progress: crate::core::review::ReviewProgress::from_report("R1 | P1 | issue", None),
                source_tab_id: parent_id,
                review_tab_id: child_id,
                binding: None,
                source_agent: Some(CLIAgent::Antigravity),
                reviewer_agent: CLIAgent::Claude,
                source_label: "交接文档".into(),
                scope: ReviewScope::Recent,
                focus: None,
                context_path: PathBuf::from(".tmp/reviews/demo-context.md"),
                plan_path: Some(PathBuf::from(".tmp/reviews/demo-plan.md")),
                created_at: 1_764_640_000,
            });
            app.active = 1;
            cx.notify();
            parent_id
        });
        vcx.run_until_parked();

        assert!(vcx.debug_bounds("sidebar-review-count-0").is_some());
        assert!(vcx.debug_bounds("sidebar-review-badge-1").is_some());

        let parent_row = vcx.debug_bounds("sidebar-tab-row-0").unwrap();
        let child_row = vcx.debug_bounds("sidebar-tab-row-1").unwrap();
        assert!(
            child_row.left() > parent_row.left(),
            "review child row must be indented under parent row"
        );

        assert!(vcx.debug_bounds("review-banner-parent").is_some());
        assert!(vcx.debug_bounds("review-banner-context").is_some());
        assert!(vcx.debug_bounds("review-banner-plan").is_some());
        assert!(vcx.debug_bounds("review-banner-send-back").is_some());

        let parent_btn = vcx.debug_bounds("review-banner-parent").unwrap();
        vcx.simulate_click(parent_btn.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        app.update(&mut vcx, |app, _| {
            assert_eq!(app.tabs[app.active].tree_id.get(), parent_id);
        });
    }

    #[gpui::test]
    fn sidebar_ssh_group_add_opens_wheel_from_another_tab(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);
        let key = GroupKey::Auto(AutoKey::SshHost("target-box".into()));
        app.update(&mut vcx, |app, cx| {
            *app.tabs[1].auto_group.borrow_mut() = key.auto().cloned();
            cx.notify();
        });
        vcx.run_until_parked();
        let add = vcx
            .debug_bounds("sidebar-group-add-0")
            .expect("SSH group add button");
        vcx.simulate_mouse_down(add.center(), MouseButton::Left, gpui::Modifiers::none());
        vcx.simulate_mouse_up(add.center(), MouseButton::Left, gpui::Modifiers::none());
        vcx.run_until_parked();
        app.update_in(&mut vcx, |app, window, cx| {
            assert_eq!(app.active, 0);
            assert_eq!(app.agent_wheel.as_ref().unwrap().group_key, key);
            assert!(app.sidebar_host_source("target-box", cx).is_none());
            app.new_tab_in_group(key.clone(), window, cx);
            assert_eq!(
                app.tabs.len(),
                2,
                "a stale hint must not spawn a local shell"
            );
            assert_eq!(app.active, 0);
        });
    }

    #[gpui::test]
    fn sidebar_ssh_group_source_matches_target_not_active_tab(cx: &mut TestAppContext) {
        use crate::daemon::protocol::{DaemonMsg, RemoteContext, RemoteKind};
        use crate::ui::pane::{Pane, PaneSlot};
        let (app, mut vcx, mut streams) = harness_with_tabs(cx, 3);
        streams[1] = app.update_in(&mut vcx, |app, window, cx| {
            let (view, stream) = crate::terminal::view::quiet_test_ssh_pane(10, window, cx);
            app.tabs[1].pane = Pane::leaf(PaneSlot::Ready(view));
            stream
        });
        for (i, kind, host) in [
            (1, RemoteKind::NativeSsh, "build-box"),
            (2, RemoteKind::Ssh, "other-box"),
        ] {
            DaemonMsg::RemoteContext(Some(RemoteContext {
                kind,
                argv: vec!["ssh".into(), host.into()],
                target: host.into(),
            }))
            .encode(&mut streams[i])
            .unwrap();
        }
        for _ in 0..100 {
            if app.update(&mut vcx, |app, cx| {
                app.sidebar_host_source("build-box", cx).is_some()
                    && app.sidebar_host_source("other-box", cx).is_some()
            }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        app.update(&mut vcx, |app, cx| {
            for active in [0, 2] {
                app.active = active;
                let source = app.sidebar_host_source("build-box", cx).unwrap();
                assert_eq!(
                    source.entity_id(),
                    app.tabs[1].pane.first_leaf().unwrap().entity_id()
                );
                assert_eq!(source.read(cx).ssh_spec().unwrap().host, "build-box");
                let other = app.sidebar_host_source("other-box", cx).unwrap();
                assert!(other.read(cx).ssh_spec().is_none());
                assert_eq!(
                    other.read(cx).remote_context().unwrap().argv,
                    ["ssh", "other-box"]
                );
            }
            assert!(app.sidebar_host_source("missing", cx).is_none());
            let view = app.tabs[1]
                .pane
                .first_leaf()
                .unwrap()
                .terminal()
                .unwrap()
                .clone();
            view.update(cx, |view, _| view.terminal.exited = true);
            assert!(app.sidebar_host_source("build-box", cx).is_none());
        });
    }

    #[gpui::test]
    fn sidebar_ssh_agent_waits_for_target_and_authentication(cx: &mut TestAppContext) {
        use crate::daemon::protocol::{ClientMsg, DaemonMsg, RemoteContext, RemoteKind, SshPhase};
        let (app, mut vcx, mut streams) = harness_with_tabs(cx, 2);
        let mut reader = streams[1].try_clone().unwrap();
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(msg) = ClientMsg::read(&mut reader) {
                if let ClientMsg::Input(bytes) = msg {
                    let _ = sent.send(bytes);
                }
            }
        });
        let context = |host: &str| {
            DaemonMsg::RemoteContext(Some(RemoteContext {
                kind: RemoteKind::NativeSsh,
                argv: vec![],
                target: host.into(),
            }))
        };
        context("target-box").encode(&mut streams[1]).unwrap();
        DaemonMsg::SshStatus {
            phase: SshPhase::Authenticating,
        }
        .encode(&mut streams[1])
        .unwrap();
        DaemonMsg::Prompt {
            active: true,
            at_prompt: true,
            last_exit: None,
        }
        .encode(&mut streams[1])
        .unwrap();
        app.update(&mut vcx, |app, cx| {
            app.active = 1;
            app.run_sidebar_ssh_agent("target-box".into(), "codex".into(), cx);
            app.active = 0;
        });
        vcx.run_until_parked();
        vcx.background_executor
            .advance_clock(Duration::from_secs(4));
        vcx.run_until_parked();
        assert!(
            received.try_recv().is_err(),
            "authentication must never receive the command"
        );
        context("other-box").encode(&mut streams[1]).unwrap();
        DaemonMsg::SshStatus {
            phase: SshPhase::Connected,
        }
        .encode(&mut streams[1])
        .unwrap();
        for _ in 0..20 {
            vcx.background_executor
                .advance_clock(Duration::from_millis(50));
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            received.try_recv().is_err(),
            "a different host must never receive the command"
        );
        context("target-box").encode(&mut streams[1]).unwrap();
        let mut input = None;
        for _ in 0..100 {
            vcx.background_executor
                .advance_clock(Duration::from_millis(50));
            vcx.run_until_parked();
            if let Ok(bytes) = received.try_recv() {
                input = Some(bytes);
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(input, Some(b"codex\r".to_vec()));
        assert!(received.try_recv().is_err(), "send once only");
        app.update(&mut vcx, |app, _| assert_eq!(app.active, 0));

        // A regular ssh process reports its target before authentication;
        // unlike native SSH it has no Connected phase to wait for.
        DaemonMsg::Prompt {
            active: true,
            at_prompt: false,
            last_exit: None,
        }
        .encode(&mut streams[1])
        .unwrap();
        DaemonMsg::RemoteContext(Some(RemoteContext {
            kind: RemoteKind::Ssh,
            argv: vec!["ssh".into(), "nested-box".into()],
            target: "nested-box".into(),
        }))
        .encode(&mut streams[1])
        .unwrap();
        for _ in 0..100 {
            if app.update(&mut vcx, |app, cx| {
                let slot = app.tabs[1].pane.first_leaf().unwrap();
                let view = slot.terminal().unwrap().read(cx);
                !view.terminal.at_prompt()
                    && view
                        .remote_context()
                        .is_some_and(|r| r.kind == RemoteKind::Ssh)
            }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        app.update(&mut vcx, |app, cx| {
            app.active = 1;
            app.run_sidebar_ssh_agent("nested-box".into(), "claude".into(), cx);
            app.active = 0;
        });
        vcx.run_until_parked();
        vcx.background_executor
            .advance_clock(Duration::from_secs(4));
        vcx.run_until_parked();
        assert!(
            received.try_recv().is_err(),
            "an ssh password prompt must not receive the agent"
        );
        DaemonMsg::Prompt {
            active: true,
            at_prompt: true,
            last_exit: None,
        }
        .encode(&mut streams[1])
        .unwrap();
        let mut input = None;
        for _ in 0..100 {
            vcx.background_executor
                .advance_clock(Duration::from_millis(50));
            vcx.run_until_parked();
            if let Ok(bytes) = received.try_recv() {
                input = Some(bytes);
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(input, Some(b"claude\r".to_vec()));
    }

    #[gpui::test]
    fn sidebar_group_add_opens_agent_wheel_and_rotates_selection(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);
        let alpha = GroupKey::Auto(AutoKey::Repo(PathBuf::from("/w/alpha")));
        app.update(&mut vcx, |app, cx| {
            *app.tabs[0].auto_group.borrow_mut() = alpha.auto().cloned();
            cx.notify();
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        let add_btn = vcx.debug_bounds("sidebar-group-add-0").unwrap();
        vcx.simulate_mouse_down(add_btn.center(), MouseButton::Left, gpui::Modifiers::none());
        vcx.simulate_mouse_up(add_btn.center(), MouseButton::Left, gpui::Modifiers::none());
        vcx.run_until_parked();

        assert!(vcx.debug_bounds("agent-wheel-overlay").is_some());
        assert!(vcx.debug_bounds("agent-wheel-hub").is_some());
        for selector in [
            "agent-wheel-node-0",
            "agent-wheel-node-1",
            "agent-wheel-node-2",
            "agent-wheel-node-3",
            "agent-wheel-node-4",
            "agent-wheel-node-5",
        ] {
            let bounds = vcx
                .debug_bounds(selector)
                .expect("each wheel node should render");
            assert!(bounds.size.width > px(0.) && bounds.size.height > px(0.));
        }

        app.update(&mut vcx, |app, _| {
            assert_eq!(app.agent_wheel.as_ref().map(|w| w.selected), Some(0));
        });

        vcx.simulate_keystrokes("right");
        vcx.run_until_parked();
        app.update(&mut vcx, |app, _| {
            assert_eq!(app.agent_wheel.as_ref().map(|w| w.selected), Some(1));
        });

        let claude_node = vcx.debug_bounds("agent-wheel-node-2").unwrap();
        vcx.simulate_mouse_move(claude_node.center(), None, gpui::Modifiers::none());
        vcx.run_until_parked();
        app.update(&mut vcx, |app, _| {
            assert_eq!(app.agent_wheel.as_ref().map(|w| w.selected), Some(2));
        });

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        app.update(&mut vcx, |app, _| {
            assert!(app.agent_wheel.is_none());
        });
    }

    #[gpui::test]
    fn agent_wheel_auto_closes_when_pointer_leaves_wheel(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);
        let alpha = GroupKey::Auto(AutoKey::Repo(PathBuf::from("/w/alpha")));
        app.update(&mut vcx, |app, cx| {
            *app.tabs[0].auto_group.borrow_mut() = alpha.auto().cloned();
            cx.notify();
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        let add_btn = vcx.debug_bounds("sidebar-group-add-0").unwrap();
        vcx.simulate_mouse_down(add_btn.center(), MouseButton::Left, gpui::Modifiers::none());
        vcx.simulate_mouse_up(add_btn.center(), MouseButton::Left, gpui::Modifiers::none());
        vcx.run_until_parked();

        // Moving outside then back inside within the grace delay cancels auto-close.
        vcx.simulate_mouse_move(
            gpui::point(px(900.), px(700.)),
            None,
            gpui::Modifiers::none(),
        );
        vcx.executor()
            .advance_clock(std::time::Duration::from_millis(50));
        let top_node = vcx.debug_bounds("agent-wheel-node-0").unwrap();
        vcx.simulate_mouse_move(top_node.center(), None, gpui::Modifiers::none());
        vcx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        vcx.run_until_parked();
        app.update(&mut vcx, |app, _| {
            assert!(
                app.agent_wheel.is_some(),
                "moving back onto the wheel must cancel auto-close"
            );
        });

        // Leaving past the circular rim closes the wheel after the grace period.
        vcx.simulate_mouse_move(
            gpui::point(px(900.), px(700.)),
            None,
            gpui::Modifiers::none(),
        );
        vcx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        vcx.run_until_parked();
        app.update(&mut vcx, |app, _| {
            assert!(
                app.agent_wheel.is_none(),
                "leaving the wheel area should auto-close it"
            );
        });
    }

    #[gpui::test]
    fn working_matrix_spinner_renders_and_arms_pulse(cx: &mut TestAppContext) {
        let (_app, mut vcx, _streams) = harness_with_tabs(cx, 1);
        let pulse = Rc::new(SidebarTreePulse::default());
        assert!(!pulse.pending.get());

        let pulse_draw = pulse.clone();
        vcx.draw(
            gpui::point(px(0.), px(0.)),
            gpui::size(px(40.), px(40.)),
            |_, _| {
                working_matrix_spinner(pulse_draw, gpui::rgb(0x38BDF8).into(), || {
                    "test-working-spinner".into()
                })
            },
        );
        let bounds = vcx.debug_bounds("test-working-spinner").unwrap();
        assert_eq!(bounds.size, gpui::size(px(7.), px(11.)));
        assert!(pulse.pending.get());
        vcx.executor()
            .advance_clock(std::time::Duration::from_millis(43));
        vcx.run_until_parked();
        assert!(!pulse.pending.get());
    }

    #[gpui::test]
    fn tree_pulse_only_rearms_for_visible_work_in_an_active_window(cx: &mut TestAppContext) {
        use crate::core::cli_agent::AgentStatus;
        let (_app, mut vcx, _streams) = harness_with_tabs(cx, 1);
        let pulse = Rc::new(SidebarTreePulse::default());
        let draw = |vcx: &mut gpui::VisualTestContext, status, tip_y| {
            let pulse = pulse.clone();
            vcx.draw(
                gpui::point(px(0.), px(0.)),
                gpui::size(px(100.), px(100.)),
                |_, _| {
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, cx| {
                            let branch = TreeBranch::new(10., 10., gpui::point(px(30.), px(tip_y)));
                            window.with_content_mask(
                                Some(gpui::ContentMask { bounds }),
                                |window| {
                                    paint_sidebar_tree(
                                        &[TreeBranchItem {
                                            branch,
                                            status,
                                            agent: Some(
                                                crate::core::cli_agent::CLIAgent::Antigravity,
                                            ),
                                        }],
                                        gpui::rgb(0x555555).into(),
                                        gpui::rgb(0x55ccdd).into(),
                                        gpui::rgb(0xddaa55).into(),
                                        &pulse,
                                        window,
                                        cx,
                                    );
                                },
                            );
                        },
                    )
                    .w(px(100.))
                    .h(px(100.))
                },
            );
        };
        for status in [
            None,
            Some(AgentStatus::Idle),
            Some(AgentStatus::Done),
            Some(AgentStatus::Waiting),
        ] {
            draw(&mut vcx, status, 50.);
            assert!(
                !pulse.pending.get(),
                "static states must not request animation frames"
            );
        }
        draw(&mut vcx, Some(AgentStatus::Working), 150.);
        assert!(
            !pulse.pending.get(),
            "an offscreen working row must not animate"
        );
        draw(&mut vcx, Some(AgentStatus::Working), 50.);
        assert!(pulse.pending.get(), "visible work schedules a frame");
        draw(&mut vcx, Some(AgentStatus::Working), 50.);
        vcx.run_until_parked();
        vcx.executor()
            .advance_clock(std::time::Duration::from_millis(43));
        vcx.run_until_parked();
        assert!(
            !pulse.pending.get(),
            "the timer is one-shot, not a background loop"
        );
        draw(&mut vcx, Some(AgentStatus::Done), 50.);
        assert!(!pulse.pending.get(), "completion stops renewal");
        vcx.deactivate_window();
        draw(&mut vcx, Some(AgentStatus::Working), 50.);
        assert!(!pulse.pending.get(), "an inactive window stays still");
    }

    #[test]
    fn sidebar_pulse_avatar_glow_matches_wheel_and_falls_back_to_antigravity() {
        use crate::core::cli_agent::CLIAgent;
        use crate::ui::agent_wheel::{AgentWheelTarget, item_glow_rgb};

        for agent in [
            CLIAgent::Antigravity,
            CLIAgent::Codex,
            CLIAgent::Claude,
            CLIAgent::Kimi,
            CLIAgent::Pi,
        ] {
            assert_eq!(
                sidebar_pulse_avatar_glow_rgb(Some(agent)),
                item_glow_rgb(AgentWheelTarget::Agent(agent)),
                "wheel agent {agent:?} should reuse its wheel glow color"
            );
        }

        let antigravity_rgb = item_glow_rgb(AgentWheelTarget::Agent(CLIAgent::Antigravity));
        assert_eq!(antigravity_rgb, 0x38BDF8);
        for agent in [
            CLIAgent::Gemini,
            CLIAgent::Cursor,
            CLIAgent::Aider,
            CLIAgent::Copilot,
            CLIAgent::Grok,
            CLIAgent::OpenCode,
            CLIAgent::CommandCode,
        ] {
            assert_eq!(
                sidebar_pulse_avatar_glow_rgb(Some(agent)),
                antigravity_rgb,
                "non-wheel agent {agent:?} should default to Antigravity's color"
            );
        }

        assert_eq!(
            sidebar_pulse_avatar_glow_rgb(None),
            item_glow_rgb(AgentWheelTarget::Shell),
        );
    }

    #[test]
    fn tree_arrival_strength_peaks_at_tip_and_fades_before_cycle_end() {
        let len = 80.;
        assert_eq!(
            tree_arrival_strength(len - TREE_ARRIVAL_LEAD_IN - 2., len),
            0.
        );
        assert_eq!(tree_arrival_strength(len - TREE_ARRIVAL_LEAD_IN, len), 0.);
        assert_eq!(tree_arrival_strength(len, len), 1.);
        assert_eq!(tree_arrival_strength(len + TREE_ARRIVAL_DECAY, len), 0.);
        assert_eq!(tree_arrival_strength(len + TREE_PULSE_LENGTH, len), 0.);

        let mut prev = 0.;
        for step in 1..=8 {
            let s = tree_arrival_strength(len - TREE_ARRIVAL_LEAD_IN + step as f32, len);
            assert!(s > prev && s <= 1., "lead-in should rise monotonically");
            prev = s;
        }
        assert_eq!(prev, 1.);

        let mut prev = 1.;
        for step in 1..=36 {
            let s = tree_arrival_strength(len + step as f32, len);
            assert!(s < prev && s >= 0., "decay should fall monotonically");
            prev = s;
        }
        assert_eq!(prev, 0.);
    }

    #[gpui::test]
    fn sidebar_tree_pulse_paints_agent_avatar_glow_across_agents(cx: &mut TestAppContext) {
        use crate::core::cli_agent::{AgentStatus, CLIAgent};
        let (_app, mut vcx, _streams) = harness_with_tabs(cx, 1);
        let pulse = Rc::new(SidebarTreePulse::default());
        let draw_pulse = pulse.clone();
        vcx.draw(
            gpui::point(px(0.), px(0.)),
            gpui::size(px(160.), px(280.)),
            |_, _| {
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        let agents = [
                            CLIAgent::Claude,
                            CLIAgent::Codex,
                            CLIAgent::OpenCode,
                            CLIAgent::Pi,
                            CLIAgent::Antigravity,
                            CLIAgent::Gemini,
                        ];
                        let items: Vec<TreeBranchItem> = agents
                            .iter()
                            .enumerate()
                            .map(|(ix, &agent)| TreeBranchItem {
                                branch: TreeBranch::new(
                                    10.,
                                    10.,
                                    gpui::point(px(30.), px(30. + ix as f32 * 40.)),
                                ),
                                status: Some(AgentStatus::Working),
                                agent: Some(agent),
                            })
                            .collect();
                        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                            paint_sidebar_tree(
                                &items,
                                gpui::rgb(0x555555).into(),
                                gpui::rgb(0x55ccdd).into(),
                                gpui::rgb(0xddaa55).into(),
                                &draw_pulse,
                                window,
                                cx,
                            );
                            for item in &items {
                                let glow: gpui::Hsla =
                                    gpui::rgb(sidebar_pulse_avatar_glow_rgb(item.agent)).into();
                                paint_avatar_pulse_glow(window, item.branch.tip, 1.0, glow);
                            }
                        });
                    },
                )
                .w(px(160.))
                .h(px(280.))
            },
        );
        assert!(
            pulse.pending.get(),
            "visible multi-agent working tree should schedule next pulse frame"
        );
    }

    #[test]
    fn review_branch_groups_align_tips_to_child_avatars_and_group_by_parent() {
        use crate::core::cli_agent::{AgentStatus, CLIAgent};

        let row = |left: f32, top: f32, width: f32, height: f32| {
            Bounds::new(
                gpui::point(px(left), px(top)),
                gpui::size(px(width), px(height)),
            )
        };
        let rows = [
            row(0., 10., 220., 40.),
            row(52., 120., 168., 40.),
            row(52., 60., 168., 40.),
            row(52., 180., 168., 0.),
        ];
        let statuses = [
            Some(AgentStatus::Done),
            Some(AgentStatus::Working),
            Some(AgentStatus::Waiting),
            Some(AgentStatus::Working),
        ];
        let agents = [
            Some(CLIAgent::Antigravity),
            Some(CLIAgent::Claude),
            Some(CLIAgent::Codex),
            Some(CLIAgent::Pi),
        ];
        let pairs = [(0, 1), (0, 2), (0, 3)];

        let groups = review_branch_groups(&pairs, &rows, &statuses, &agents, true, 1.0);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].len(), 2);
        assert_eq!(groups[0][0].branch.tip.y, px(80.));
        assert_eq!(groups[0][1].branch.tip.y, px(140.));
        assert_eq!(groups[0][0].branch.tip.x, px(52. + row_metrics::ROW_PAD));
        assert_eq!(groups[0][0].status, Some(AgentStatus::Waiting));
        assert_eq!(groups[0][0].agent, Some(CLIAgent::Codex));
        assert_eq!(groups[0][1].status, Some(AgentStatus::Working));
        assert_eq!(groups[0][1].agent, Some(CLIAgent::Claude));

        let ungrouped_rows = [row(0., 10., 220., 40.), row(28., 60., 192., 40.)];
        let ungrouped = review_branch_groups(
            &[(0, 1)],
            &ungrouped_rows,
            &[Some(AgentStatus::Done), Some(AgentStatus::Working)],
            &[Some(CLIAgent::Antigravity), Some(CLIAgent::Codex)],
            false,
            1.0,
        );
        assert_eq!(ungrouped.len(), 1);
        assert_eq!(ungrouped[0].len(), 1);
        assert_eq!(ungrouped[0][0].branch.tip.x, px(28. + row_metrics::ROW_PAD));
    }

    #[gpui::test]
    fn review_links_pulse_only_rearms_for_visible_working_children_in_active_window(
        cx: &mut TestAppContext,
    ) {
        use crate::core::cli_agent::{AgentStatus, CLIAgent};

        let (_app, mut vcx, _streams) = harness_with_tabs(cx, 1);
        let pulse = Rc::new(SidebarTreePulse::default());
        let draw = |vcx: &mut gpui::VisualTestContext, status, agent, child_y: f32| {
            let pulse = pulse.clone();
            vcx.draw(
                gpui::point(px(0.), px(0.)),
                gpui::size(px(180.), px(160.)),
                |_, _| {
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, cx| {
                            let rows = [
                                Bounds::new(
                                    gpui::point(px(0.), px(10.)),
                                    gpui::size(px(180.), px(40.)),
                                ),
                                Bounds::new(
                                    gpui::point(px(52.), px(child_y)),
                                    gpui::size(px(128.), px(40.)),
                                ),
                            ];
                            let statuses = [Some(AgentStatus::Done), status];
                            let agents = [Some(CLIAgent::Antigravity), agent];
                            window.with_content_mask(
                                Some(gpui::ContentMask { bounds }),
                                |window| {
                                    paint_review_links(
                                        &[(0, 1)],
                                        &rows,
                                        &statuses,
                                        &agents,
                                        true,
                                        gpui::rgb(0x555555).into(),
                                        gpui::rgb(0x55ccdd).into(),
                                        gpui::rgb(0xddaa55).into(),
                                        &pulse,
                                        window,
                                        cx,
                                    );
                                },
                            );
                        },
                    )
                    .w(px(180.))
                    .h(px(160.))
                },
            );
        };

        for status in [
            None,
            Some(AgentStatus::Idle),
            Some(AgentStatus::Done),
            Some(AgentStatus::Waiting),
        ] {
            draw(&mut vcx, status, Some(CLIAgent::Claude), 60.);
            assert!(
                !pulse.pending.get(),
                "static review child states must not request animation frames"
            );
        }

        draw(
            &mut vcx,
            Some(AgentStatus::Working),
            Some(CLIAgent::Claude),
            200.,
        );
        assert!(
            !pulse.pending.get(),
            "an offscreen working review child must not animate"
        );

        draw(
            &mut vcx,
            Some(AgentStatus::Working),
            Some(CLIAgent::Claude),
            60.,
        );
        assert!(
            pulse.pending.get(),
            "visible working review child should schedule pulse animation frame"
        );

        vcx.run_until_parked();
        vcx.executor()
            .advance_clock(std::time::Duration::from_millis(43));
        vcx.run_until_parked();
        assert!(
            !pulse.pending.get(),
            "the pulse timer is one-shot and clears after firing"
        );

        draw(
            &mut vcx,
            Some(AgentStatus::Working),
            Some(CLIAgent::Codex),
            60.,
        );
        assert!(
            pulse.pending.get(),
            "visible working Codex review child should also schedule pulse frame"
        );

        vcx.run_until_parked();
        vcx.executor()
            .advance_clock(std::time::Duration::from_millis(43));
        vcx.run_until_parked();
        assert!(!pulse.pending.get());

        vcx.deactivate_window();
        draw(
            &mut vcx,
            Some(AgentStatus::Working),
            Some(CLIAgent::Claude),
            60.,
        );
        assert!(
            !pulse.pending.get(),
            "an inactive window must not schedule review pulse frames"
        );
    }

    #[gpui::test]
    fn tree_tips_meet_avatar_centers_in_short_and_tall_rows(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 3);
        app.update(&mut vcx, |app, cx| {
            let kept = label(app, "mixed-rows", cx);
            for i in 0..3 {
                app.set_tab_group(i, Some(kept), cx);
            }
            plant_repo(app, 0, "/w/alpha", "/w/alpha", cx);
            plant_repo(app, 2, "/w/beta", "/w/beta", cx);
            cx.update_global::<GitStatusCache, _>(|cache, _| {
                cache.finish_probe(
                    crate::ui::host_ops::HostId::LOCAL,
                    Path::new("/w/beta"),
                    Some(crate::terminal::git_status::RepoSnapshot {
                        root: PathBuf::from("/w/beta"),
                        home: PathBuf::from("/w/beta"),
                        branch: "feature".into(),
                        counts: Some((0, 0)),
                    }),
                );
            });
            cx.notify();
        });
        for width in [MIN_SIDEBAR_WIDTH, 248., 420.] {
            app.update(&mut vcx, |app, cx| {
                app.sidebar_width.set(width);
                cx.notify();
            });
            vcx.run_until_parked();
            vcx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            for (i, selector) in [(0, "sidebar-avatar-box-0"), (1, "sidebar-avatar-box-1")] {
                let avatar = vcx.debug_bounds(selector).expect("avatar is laid out");
                let row = app.update(&mut vcx, |app, _| app.sidebar_slots.borrow()[i]);
                assert_eq!(
                    row.size.height,
                    px(SESSION_ROW_HEIGHT - 2. + if i == 0 { 16. } else { 0. })
                );
                let branch = TreeBranch::for_row(row, row.top().as_f32() - 10., 1.);
                assert!(
                    (branch.tip.x - avatar.left()).abs() < px(0.1),
                    "the line reaches the avatar"
                );
                assert!(
                    (branch.tip.y - avatar.center().y).abs() < px(0.1),
                    "the elbow is centered"
                );
            }
        }
    }

    #[gpui::test]
    fn session_summaries_and_trailing_pins_fit_a_narrow_sidebar(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);
        vcx.simulate_resize(gpui::size(px(1200.), px(800.)));
        app.update(&mut vcx, |app, cx| {
            let kept = label(app, "a-project-with-a-long-name", cx);
            for i in 0..2 {
                app.set_tab_group(i, Some(kept), cx);
            }
            cx.notify();
        });

        for width in [MIN_SIDEBAR_WIDTH, 248., 420.] {
            app.update(&mut vcx, |app, cx| {
                app.sidebar_width.set(width);
                cx.notify();
            });
            vcx.run_until_parked();
            let name = vcx
                .debug_bounds("sidebar-group-name-0")
                .expect("group name");
            let pin = vcx.debug_bounds("sidebar-group-pin-mark").expect("pin");
            assert!(name.size.width > px(0.));
            assert!(
                name.right() <= pin.left(),
                "the pin does not cover the name"
            );
            let group = app.update(&mut vcx, |app, _| app.sidebar_group_slots.borrow()[0].1);
            assert!(
                pin.right() >= group.right() - px(20.),
                "the pin stays at the trailing edge"
            );
            for i in 0..2 {
                let row = app.update(&mut vcx, |app, _| app.sidebar_slots.borrow()[i]);
                let (heading_selector, summary_selector) = match i {
                    0 => ("sidebar-session-heading-0", "sidebar-session-summary-0"),
                    _ => ("sidebar-session-heading-1", "sidebar-session-summary-1"),
                };
                let heading = vcx.debug_bounds(heading_selector).expect("heading");
                let summary = vcx.debug_bounds(summary_selector).expect("summary");
                assert!(
                    summary.size.width > px(0.),
                    "a shell keeps room for its title"
                );
                assert!(
                    heading.bottom() <= summary.top(),
                    "the title gets its own line"
                );
                assert!(
                    summary.bottom() <= row.bottom(),
                    "the summary fits vertically"
                );
                assert!(
                    summary.right() <= row.right(),
                    "the summary fits horizontally"
                );
            }
        }
    }

    #[gpui::test]
    fn group_header_omits_git_branch_pill_and_keeps_full_name_width(cx: &mut TestAppContext) {
        use crate::terminal::git_status::{GitStatusCache, RepoSnapshot};
        use crate::ui::host_ops::HostId;

        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);
        vcx.simulate_resize(gpui::size(px(1200.), px(800.)));
        app.update(&mut vcx, |app, cx| {
            let kept = label(app, "a-project-with-a-very-long-name", cx);
            for i in 0..2 {
                app.set_tab_group(i, Some(kept), cx);
            }
            app.sidebar_width.set(248.);
            cx.notify();
        });
        vcx.run_until_parked();
        let plain_name = vcx
            .debug_bounds("sidebar-group-name-0")
            .expect("group name without git");

        app.update(&mut vcx, |app, cx| {
            for i in 0..2 {
                plant_repo(app, i, "/w/long-project", "/w/long-project", cx);
            }
            cx.update_global::<GitStatusCache, _>(|cache, _| {
                cache.finish_probe(
                    HostId::LOCAL,
                    Path::new("/w/long-project"),
                    Some(RepoSnapshot {
                        root: PathBuf::from("/w/long-project"),
                        home: PathBuf::from("/w/long-project"),
                        branch: "feature/very-long-branch-name-that-used-to-shrink-header".into(),
                        counts: Some((3, 1)),
                    }),
                );
            });
            cx.notify();
        });
        vcx.run_until_parked();

        let git_name = vcx
            .debug_bounds("sidebar-group-name-0")
            .expect("group name with git");
        let add_btn = vcx
            .debug_bounds("sidebar-group-add-0")
            .expect("trailing add button");
        let pin_btn = vcx
            .debug_bounds("sidebar-group-pin-mark")
            .expect("trailing pin button");
        assert!(
            vcx.debug_bounds("sidebar-group-files-0").is_some(),
            "shared git still renders the Files & Diff row"
        );
        assert!(
            (git_name.size.width - plain_name.size.width).abs() < px(0.5),
            "project name keeps full header width without reserving space for a branch pill: {:?} vs {:?}",
            git_name.size.width,
            plain_name.size.width
        );
        assert!(
            git_name.right() <= add_btn.left(),
            "project name does not overlap trailing actions"
        );
        assert!(add_btn.right() <= pin_btn.left());
        for i in 0..2 {
            let row = app.update(&mut vcx, |app, _| app.sidebar_slots.borrow()[i]);
            assert_eq!(
                row.size.height,
                px(SESSION_ROW_HEIGHT - 2.),
                "shared git still suppresses per-row branch lines"
            );
        }
    }

    #[gpui::test]
    fn clicking_sidebar_files_and_diff_opens_and_toggles_three_pane_workspace(
        cx: &mut TestAppContext,
    ) {
        use crate::terminal::git_status::{GitStatusCache, RepoSnapshot};
        use crate::ui::host_ops::HostId;

        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);
        vcx.simulate_resize(gpui::size(px(1200.), px(800.)));
        app.update(&mut vcx, |app, cx| {
            let kept = label(app, "three-pane", cx);
            for i in 0..2 {
                app.set_tab_group(i, Some(kept), cx);
                plant_repo(app, i, "/w/three-pane", "/w/three-pane", cx);
            }
            app.sidebar_width.set(248.);
            cx.update_global::<GitStatusCache, _>(|cache, _| {
                cache.finish_probe(
                    HostId::LOCAL,
                    Path::new("/w/three-pane"),
                    Some(RepoSnapshot {
                        root: PathBuf::from("/w/three-pane"),
                        home: PathBuf::from("/w/three-pane"),
                        branch: "main".into(),
                        counts: Some((5, 2)),
                    }),
                );
            });
            cx.notify();
        });
        vcx.run_until_parked();

        let files_row = vcx
            .debug_bounds("sidebar-group-files-0")
            .expect("Files & Diff row is laid out");
        vcx.simulate_mouse_down(files_row.center(), MouseButton::Left, Default::default());
        vcx.simulate_mouse_up(files_row.center(), MouseButton::Left, Default::default());
        vcx.run_until_parked();

        assert!(
            app.read_with(&vcx, |app, cx| app.diff_explorer_active(cx)),
            "clicking Files & Diff opens the three-pane workspace"
        );
        let middle = vcx
            .debug_bounds("diff-explorer-middle")
            .expect("middle navigator renders beside the left sidebar");
        let right = vcx
            .debug_bounds("diff-explorer-right")
            .expect("right diff pane renders beside the middle navigator");
        assert!(files_row.right() <= middle.left() + px(2.));
        assert!(middle.right() <= right.left() + px(1.));

        // Clicking Files & Diff again closes the three-pane workspace.
        vcx.simulate_mouse_down(files_row.center(), MouseButton::Left, Default::default());
        vcx.simulate_mouse_up(files_row.center(), MouseButton::Left, Default::default());
        vcx.run_until_parked();

        assert!(
            !app.read_with(&vcx, |app, cx| app.diff_explorer_active(cx)),
            "clicking Files & Diff a second time closes the three-pane workspace"
        );
    }

    #[gpui::test]
    fn sidebar_footer_settings_button_sits_right_of_workspace_and_opens_settings(
        cx: &mut TestAppContext,
    ) {
        use gpui::AssetSource as _;
        use gpui_component::IconNamed as _;

        assert!(
            crate::ui::assets::Assets
                .load(IconName::Settings.path().as_ref())
                .expect("settings icon asset lookup succeeds")
                .is_some(),
            "settings button icon must resolve from bundled assets"
        );

        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);
        vcx.simulate_resize(gpui::size(px(1200.), px(800.)));

        for width in [248., MIN_SIDEBAR_WIDTH] {
            app.update(&mut vcx, |app, cx| {
                app.sidebar_width.set(width);
                cx.notify();
            });
            vcx.run_until_parked();

            let workspace = vcx
                .debug_bounds("sidebar-workspace-head")
                .expect("workspace button is laid out in the sidebar footer");
            let settings = vcx
                .debug_bounds("sidebar-settings")
                .expect("settings button is laid out in the sidebar footer");
            assert!(
                workspace.right() <= settings.left(),
                "settings button sits to the right of workspace at width {width}: {workspace:?} vs {settings:?}"
            );
            assert!(
                (workspace.center().y - settings.center().y).abs() <= px(1.),
                "settings button aligns vertically with workspace at width {width}: {workspace:?} vs {settings:?}"
            );
            assert_eq!(settings.size.width, px(28.));
            assert_eq!(settings.size.height, px(28.));
        }

        let settings = vcx
            .debug_bounds("sidebar-settings")
            .expect("settings button is clickable");
        vcx.simulate_mouse_down(settings.center(), MouseButton::Left, Default::default());
        vcx.simulate_mouse_up(settings.center(), MouseButton::Left, Default::default());
        vcx.run_until_parked();

        assert!(
            app.read_with(&vcx, |app, _| app.has_settings()),
            "clicking the sidebar footer settings button opens settings"
        );

        // In tests settings renders as a full-window overlay; close it and
        // verify clicking the footer button opens it cleanly again.
        vcx.update(|window, cx| {
            app.update(cx, |app, cx| app.toggle_settings(window, cx));
        });
        vcx.run_until_parked();
        assert!(!app.read_with(&vcx, |app, _| app.has_settings()));

        let settings = vcx
            .debug_bounds("sidebar-settings")
            .expect("settings button is visible again after closing settings");
        vcx.simulate_mouse_down(settings.center(), MouseButton::Left, Default::default());
        vcx.simulate_mouse_up(settings.center(), MouseButton::Left, Default::default());
        vcx.run_until_parked();
        assert!(
            app.read_with(&vcx, |app, _| app.has_settings()),
            "clicking the sidebar footer settings button reopens settings"
        );
    }

    /// Put tab `i` in a directory and tell the cache that directory is in the
    /// repo `root`, whose home is `home` — the same as `root` unless the
    /// checkout is a linked worktree. Both halves are needed: the sidebar
    /// reads the tab's cwd and looks it up in the cache, and either one
    /// missing makes it return "no decision", which would leave every group
    /// below untouched and every assertion about moving vacuous.
    fn plant(app: &Tty7App, i: usize, cwd: &str, root: &str, home: &str, cx: &mut gpui::App) {
        use crate::terminal::git_status::{GitStatusCache, RepoSnapshot};
        use crate::ui::host_ops::HostId;

        let cwd = PathBuf::from(cwd);
        let leaf = app.tabs[i].pane.first_leaf().expect("test tab has a pane");
        leaf.terminal()
            .expect("test pane is a terminal")
            .update(cx, |view, _| {
                view.set_git_status_cwd_for_test(Some(cwd.clone()))
            });
        cx.update_global::<GitStatusCache, _>(|cache, _| {
            cache.finish_probe(
                HostId::LOCAL,
                &cwd,
                Some(RepoSnapshot {
                    root: PathBuf::from(root),
                    home: PathBuf::from(home),
                    branch: "main".into(),
                    counts: Some((0, 0)),
                }),
            );
        });
    }

    fn plant_repo(app: &Tty7App, i: usize, cwd: &str, root: &str, cx: &mut gpui::App) {
        plant(app, i, cwd, root, root, cx);
    }

    /// Put tab `i` somewhere the cache knows is in no repo at all.
    fn plant_plain(app: &Tty7App, i: usize, cwd: &str, cx: &mut gpui::App) {
        use crate::terminal::git_status::GitStatusCache;
        use crate::ui::host_ops::HostId;

        let cwd = PathBuf::from(cwd);
        let leaf = app.tabs[i].pane.first_leaf().expect("test tab has a pane");
        leaf.terminal()
            .expect("test pane is a terminal")
            .update(cx, |view, _| {
                view.set_git_status_cwd_for_test(Some(cwd.clone()))
            });
        cx.update_global::<GitStatusCache, _>(|cache, _| {
            cache.finish_probe(HostId::LOCAL, &cwd, None);
        });
    }

    fn repo(s: &str) -> Option<GroupKey> {
        Some(GroupKey::Auto(AutoKey::Repo(PathBuf::from(s))))
    }

    /// Pin a label group called `name`, answering its id.
    fn label(app: &mut Tty7App, name: &str, cx: &mut Context<Tty7App>) -> GroupId {
        let group = PinnedGroup::label(name);
        let id = group.id;
        app.edit_groups(cx, |groups| groups.pinned.push(group));
        id
    }

    /// Pin `folder`, answering the group's id.
    fn folder(app: &mut Tty7App, folder: &str, cx: &mut Context<Tty7App>) -> GroupId {
        app.pin_folder(PathBuf::from(folder), cx);
        app.sidebar_groups
            .pinned
            .iter()
            .find(|g| g.folder.as_deref() == Some(folder))
            .expect("just pinned")
            .id
    }

    /// Rule 1. A tab kept in a pinned group is not the probe's to move:
    /// without this the cwd would drag a hand-placed tab back into its repo
    /// on the very next frame, and no amount of clicking would keep it where
    /// it was put.
    ///
    /// Tab 1 is the control. It is kept nowhere, so the same probe that must
    /// leave tab 0 alone has to file tab 1 — otherwise this test would pass
    /// just as well with the probe switched off entirely.
    #[gpui::test]
    fn a_probe_files_an_auto_tab_and_never_a_pinned_one(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);

        let work = app.update(&mut vcx, |app, cx| {
            let work = label(app, "work", cx);
            app.set_tab_group(0, Some(work), cx);
            for i in 0..2 {
                plant_repo(app, i, "/w/probed/sub", "/w/probed", cx);
            }
            cx.notify();
            work
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, cx| {
            let keys = app.sidebar_group_keys(cx);
            assert_eq!(
                keys[0],
                Some(GroupKey::Pinned(work)),
                "the pinned group survived a probe that had a real answer"
            );
            assert_eq!(
                keys[1],
                repo("/w/probed"),
                "and that same probe did file the tab that was kept nowhere"
            );
        });
    }

    #[gpui::test]
    fn plain_directories_group_by_path_and_follow_cwd_without_moving_pins(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 4);

        app.update(&mut vcx, |app, cx| {
            let work = label(app, "work", cx);
            app.set_tab_group(3, Some(work), cx);
            for i in [0, 1, 3] {
                plant_plain(app, i, "/w/notes", cx);
            }
            plant_plain(app, 2, "/other/notes", cx);
            let keys = app.sidebar_group_keys(cx);
            assert_eq!(
                keys,
                vec![
                    repo("/w/notes"),
                    repo("/w/notes"),
                    repo("/other/notes"),
                    Some(GroupKey::Pinned(work)),
                ]
            );
            let sections = sidebar_sections(&keys, &app.sidebar_groups);
            assert_eq!(
                sections
                    .iter()
                    .map(|s| s.name.as_deref())
                    .collect::<Vec<_>>(),
                vec![Some("work"), Some("w/notes"), Some("other/notes")]
            );
            assert_eq!(sections[1].tabs, vec![0, 1]);

            let cwd = PathBuf::from("/w/next");
            app.tabs[0]
                .pane
                .first_leaf()
                .unwrap()
                .terminal()
                .unwrap()
                .update(cx, |view, _| view.set_git_status_cwd_for_test(Some(cwd)));
            assert_eq!(app.sidebar_group_keys(cx)[0], repo("/w/notes"));
            plant_plain(app, 0, "/w/next", cx);
            plant_plain(app, 3, "/w/next", cx);
            app.settle_sidebar_groups(cx);
            let keys = app.sidebar_group_keys(cx);
            assert_eq!(keys[0], repo("/w/next"));
            assert_eq!(keys[3], Some(GroupKey::Pinned(work)));
            let (desired, _, _) = crate::ui::tree_sync::desired_tabs(app, cx);
            assert_eq!(desired[0].last_auto, Some(AutoKey::Repo("/w/next".into())));

            plant_repo(app, 0, "/w/project/src", "/w/project", cx);
            assert_eq!(app.sidebar_group_keys(cx)[0], repo("/w/project"));
        });
    }

    #[gpui::test]
    fn a_plain_directory_group_seeds_new_tabs_and_can_be_pinned(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);

        app.update(&mut vcx, |app, cx| {
            plant_plain(app, 0, "/w/notes", cx);
            let cwd = PathBuf::from("/w/notes");
            let place = app.spawn_group(Some(&cwd), cx);
            assert_eq!(place.group, None);
            assert_eq!(place.auto, Some(Some(AutoKey::Repo(cwd.clone()))));
            app.sidebar_group_keys(cx);
            app.pin_auto_group(AutoKey::Repo(cwd), cx);
            let pinned = &app.sidebar_groups.pinned[0];
            assert_eq!(pinned.folder.as_deref(), Some("/w/notes"));
            assert_eq!(app.tabs[0].group.get(), Some(pinned.id));
        });
    }

    /// Dropping a tab below the divider is the way out of a pinned group: the
    /// cwd decides again.
    #[gpui::test]
    fn a_tab_handed_back_to_auto_follows_its_cwd_again(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);

        let (work, dragged) = app.update(&mut vcx, |app, cx| {
            plant_repo(app, 0, "/w/probed/sub", "/w/probed", cx);
            let work = label(app, "work", cx);
            app.set_tab_group(0, Some(work), cx);
            (work, app.tabs[0].tree_id.get())
        });
        vcx.run_until_parked();
        app.update(&mut vcx, |app, cx| {
            assert_eq!(app.sidebar_group_keys(cx)[0], Some(GroupKey::Pinned(work)));
        });

        app.update(&mut vcx, |app, cx| {
            app.regroup_tab(dragged, reorder::Regroup::ToAuto, cx)
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, cx| {
            assert_eq!(
                app.sidebar_group_keys(cx)[0],
                repo("/w/probed"),
                "dropped below the divider, so the probe takes the tab back"
            );
        });
    }

    /// A drag is several frames long, so the tab it is carrying is named by
    /// id. Were it an index, any tab closing before the drop — in another
    /// window on the same workspace, or by a shell exiting — would shift it,
    /// and the drop would land on whichever tab slid into that slot.
    #[gpui::test]
    fn a_drop_finds_its_tab_after_the_indexes_shift(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 3);

        let dragged = app.update(&mut vcx, |app, _| app.tabs[2].tree_id.get());
        let work = app.update_in(&mut vcx, |app, window, cx| {
            let work = label(app, "work", cx);
            app.close_tab(0, window, cx);
            app.regroup_tab(dragged, reorder::Regroup::Into(work), cx);
            work
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            let moved = app
                .tabs
                .iter()
                .find(|t| t.tree_id.get() == dragged)
                .expect("the dragged tab is still open");
            assert_eq!(
                moved.group.get(),
                Some(work),
                "the tab that was picked up is the tab that moved"
            );
            assert!(
                app.tabs
                    .iter()
                    .filter(|t| t.tree_id.get() != dragged)
                    .all(|t| t.group.get().is_none()),
                "and no bystander was regrouped in its place"
            );
        });
    }

    /// ⌘T inside a pinned group has to land in it. Otherwise the new tab
    /// goes wherever its cwd says, and if the group it was opened from is
    /// folded, the only thing that happens on screen is the header's count
    /// going up by one — the symptom #804 fixed for repo groups.
    #[gpui::test]
    fn a_tab_spawned_inside_a_pinned_group_joins_it(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);

        let work = app.update(&mut vcx, |app, cx| {
            // A probe that would send the tab somewhere else if it were
            // consulted, so this cannot pass by there being no answer.
            plant_repo(app, 0, "/w/probed/sub", "/w/probed", cx);
            let work = label(app, "work", cx);
            app.set_tab_group(0, Some(work), cx);
            app.active = 0;
            work
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, cx| {
            let place = app.spawn_group(Some(&PathBuf::from("/w/probed/sub")), cx);
            assert_eq!(
                place.group,
                Some(work),
                "the pinned group is inherited ahead of anything the cwd says"
            );
        });

        app.update(&mut vcx, |app, cx| app.set_tab_group(0, None, cx));
        vcx.run_until_parked();

        app.update(&mut vcx, |app, cx| {
            let place = app.spawn_group(Some(&PathBuf::from("/w/probed/sub")), cx);
            assert_eq!(place.group, None, "with nothing kept, nothing inherited");
            assert_eq!(
                place.auto,
                Some(Some(AutoKey::Repo(PathBuf::from("/w/probed")))),
                "and the cwd seeds the auto group from the warm cache"
            );
        });
    }

    /// ⌘T from an SSH tab dials the same host, and the new tab is filed
    /// under that host before its pane has reported where it is — not in
    /// Ungrouped, which is where the local shell it used to open landed.
    #[gpui::test]
    fn a_tab_dialling_a_host_is_filed_under_it(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);

        app.update(&mut vcx, |app, cx| {
            let place = app.spawn_group(None, cx).on_host(Some("hermes_ali".into()));
            assert_eq!(
                place.auto,
                Some(Some(AutoKey::SshHost("hermes_ali".into())))
            );
            let place = app.spawn_group(None, cx).on_host(None);
            assert_eq!(place.auto, None, "no host, no opinion");
        });
    }

    /// A tab opened in a pinned folder is filed there before its shell has
    /// said a word — from the cwd it was opened in.
    #[gpui::test]
    fn a_tab_spawned_in_a_pinned_folder_joins_it(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);

        app.update(&mut vcx, |app, cx| {
            let tty7 = folder(app, "/w/tty7", cx);
            let place = app.spawn_group(Some(&PathBuf::from("/w/tty7/src")), cx);
            assert_eq!(place.group, Some(tty7));
            let place = app.spawn_group(Some(&PathBuf::from("/w/else")), cx);
            assert_eq!(place.group, None);
        });
    }

    /// A rename lands on the group itself: its tabs point at it by id, so
    /// nothing about them has to change.
    #[gpui::test]
    fn renaming_a_group_keeps_its_tabs_in_it(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);

        let work = app.update_in(&mut vcx, |app, window, cx| {
            let work = label(app, "work", cx);
            app.set_tab_group(0, Some(work), cx);
            app.set_tab_group(1, Some(work), cx);
            app.start_group_rename(work, window, cx);
            app.group_rename
                .as_ref()
                .expect("the box is up")
                .input
                .update(cx, |state, cx| state.set_value("urgent", window, cx));
            app.commit_group_rename(window, cx);
            work
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            assert_eq!(app.pinned_group_names(), vec![(work, "urgent".to_string())]);
            assert!(app.tabs.iter().all(|t| t.group.get() == Some(work)));
        });
    }

    /// Clearing the box and dismissing it must not leave a label group with
    /// no name to draw; a folder group, which has its folder's name to fall
    /// back on, goes back to reading it.
    #[gpui::test]
    fn a_blank_rename_keeps_a_label_and_resets_a_folder(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);

        app.update_in(&mut vcx, |app, window, cx| {
            let work = label(app, "work", cx);
            let tty7 = folder(app, "/w/tty7", cx);
            app.edit_groups(cx, |groups| {
                groups.get_mut(tty7).expect("pinned").name = Some("mine".into())
            });
            for id in [work, tty7] {
                app.start_group_rename(id, window, cx);
                app.group_rename
                    .as_ref()
                    .expect("the box is up")
                    .input
                    .update(cx, |state, cx| state.set_value("   ", window, cx));
                app.commit_group_rename(window, cx);
            }
            assert_eq!(
                app.pinned_group_names(),
                vec![(work, "work".to_string()), (tty7, "tty7".to_string())],
                "the label kept its name; the folder went back to its own"
            );
        });
    }

    /// The placeholder only has to be unique — the box opens selected, so
    /// the first keystroke replaces it. But two headers with one name are two
    /// groups nobody can tell apart.
    #[gpui::test]
    fn a_second_new_group_does_not_land_on_the_first(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);

        app.update_in(&mut vcx, |app, window, cx| {
            app.new_tab_group(0, window, cx);
            app.commit_group_rename(window, cx);
            app.new_tab_group(1, window, cx);
            app.commit_group_rename(window, cx);
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            let names = app.pinned_group_names();
            assert_eq!(names.len(), 2, "two groups, not one shared by both tabs");
            assert_ne!(names[0].1, names[1].1);
            assert_ne!(app.tabs[0].group.get(), app.tabs[1].group.get());
        });
    }

    /// "Auto grouping off" hides the groups the sidebar works out, and
    /// Ungrouped's header with them — but a pinned group is the user's, and
    /// still stands.
    #[gpui::test]
    fn auto_grouping_off_hides_auto_groups_and_keeps_pinned_ones(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 3);

        let work = app.update(&mut vcx, |app, cx| {
            let work = label(app, "work", cx);
            app.set_tab_group(0, Some(work), cx);
            plant_repo(app, 1, "/w/alpha", "/w/alpha", cx);
            plant_plain(app, 2, "/tmp", cx);
            let mut cfg = cx.global::<Config>().clone();
            cfg.sidebar_auto_grouping = false;
            cx.set_global(cfg);
            cx.notify();
            work
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, cx| {
            let keys = app.sidebar_group_keys(cx);
            assert_eq!(keys, vec![Some(GroupKey::Pinned(work)), None, None]);
            let sections = sidebar_sections(&keys, &app.sidebar_groups);
            assert_eq!(
                sections.iter().map(|s| s.name.clone()).collect::<Vec<_>>(),
                vec![Some("work".into()), None],
                "the pinned header, then a flat list with no header over it"
            );
        });

        app.update(&mut vcx, |_, cx| {
            let mut cfg = cx.global::<Config>().clone();
            cfg.sidebar_auto_grouping = true;
            cx.set_global(cfg);
            cx.notify();
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, cx| {
            let keys = app.sidebar_group_keys(cx);
            assert_eq!(
                keys,
                vec![Some(GroupKey::Pinned(work)), repo("/w/alpha"), repo("/tmp")]
            );
            let sections = sidebar_sections(&keys, &app.sidebar_groups);
            assert_eq!(
                sections.last().and_then(|s| s.name.clone()),
                Some("tmp".into()),
                "plain directories regain their auto groups too"
            );
        });
    }

    /// Rule 2: a tab walking into a pinned folder joins it.
    #[gpui::test]
    fn a_tab_walking_into_a_pinned_folder_joins_it(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);

        let probed = app.update(&mut vcx, |app, cx| {
            plant_plain(app, 0, "/w/elsewhere", cx);
            plant_plain(app, 1, "/w/elsewhere", cx);
            let probed = folder(app, "/w/probed", cx);
            cx.notify();
            probed
        });
        vcx.run_until_parked();
        app.update(&mut vcx, |app, cx| {
            plant_repo(app, 0, "/w/probed/sub", "/w/probed", cx);
            cx.notify();
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, cx| {
            assert_eq!(app.tabs[0].group.get(), Some(probed), "walked in: joined");
            assert_eq!(app.tabs[1].group.get(), None, "stayed out: did not");
            assert_eq!(
                app.sidebar_group_keys(cx)[0],
                Some(GroupKey::Pinned(probed)),
                "and the pinned folder beats the repo root it sits in"
            );
        });
    }

    /// Nested folders: the deepest one a tab is inside wins, so pinning a
    /// monorepo and a package in it files the package's tabs under the
    /// package.
    #[gpui::test]
    fn nested_pinned_folders_file_a_tab_under_the_deepest(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);

        let (mono, pkg) = app.update(&mut vcx, |app, cx| {
            let mono = folder(app, "/w/mono", cx);
            let pkg = folder(app, "/w/mono/pkg", cx);
            plant_repo(app, 0, "/w/mono/pkg/src", "/w/mono", cx);
            plant_repo(app, 1, "/w/mono/docs", "/w/mono", cx);
            cx.notify();
            (mono, pkg)
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            assert_eq!(app.tabs[0].group.get(), Some(pkg));
            assert_eq!(app.tabs[1].group.get(), Some(mono));
        });
    }

    /// A linked worktree lives outside its main checkout, but its repo home
    /// is that checkout — so pinning the repo keeps its worktrees too.
    #[gpui::test]
    fn a_worktree_joins_the_folder_its_repo_home_is_pinned_as(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);

        let tty7 = app.update(&mut vcx, |app, cx| {
            let tty7 = folder(app, "/w/tty7", cx);
            plant(
                app,
                0,
                "/tmp/wt/feature/src",
                "/tmp/wt/feature",
                "/w/tty7",
                cx,
            );
            cx.notify();
            tty7
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            assert_eq!(app.tabs[0].group.get(), Some(tty7));
        });
    }

    /// The edge the whole rule turns on. A tab dragged out of a folder group
    /// while it is still in the folder has been told where to go; it must not
    /// be pulled straight back, and only walking out and in again rejoins it.
    #[gpui::test]
    fn a_tab_dragged_out_is_not_pulled_back_until_it_re_enters(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);

        let probed = app.update(&mut vcx, |app, cx| {
            let probed = folder(app, "/w/probed", cx);
            plant_repo(app, 0, "/w/probed/sub", "/w/probed", cx);
            cx.notify();
            probed
        });
        vcx.run_until_parked();
        app.update(&mut vcx, |app, cx| {
            assert_eq!(
                app.tabs[0].group.get(),
                Some(probed),
                "joined on the way in"
            );
            app.set_tab_group(0, None, cx);
        });
        for _ in 0..3 {
            app.update(&mut vcx, |_, cx| cx.notify());
            vcx.run_until_parked();
        }
        app.update(&mut vcx, |app, cx| {
            assert_eq!(app.tabs[0].group.get(), None, "still inside: stays out");
            plant_plain(app, 0, "/w/elsewhere", cx);
            cx.notify();
        });
        vcx.run_until_parked();
        app.update(&mut vcx, |app, cx| {
            assert_eq!(app.tabs[0].group.get(), None, "left: nothing to join");
            plant_repo(app, 0, "/w/probed/sub", "/w/probed", cx);
            cx.notify();
        });
        vcx.run_until_parked();
        app.update(&mut vcx, |app, _| {
            assert_eq!(app.tabs[0].group.get(), Some(probed), "re-entered: joined");
        });
    }

    /// A tab restored from the machine tree was filed by whoever had it
    /// last. Sitting in a folder at launch is not walking into it.
    #[gpui::test]
    fn a_restored_tab_is_not_pulled_in_by_where_it_already_is(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);

        app.update(&mut vcx, |app, cx| {
            app.tabs[0]
                .folder_watch
                .set(crate::core::group_key::EntryWatch::baseline());
            folder(app, "/w/probed", cx);
            plant_repo(app, 0, "/w/probed/sub", "/w/probed", cx);
            cx.notify();
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            assert_eq!(app.tabs[0].group.get(), None);
        });
    }

    /// Deleting a group closes nothing: its tabs go back to auto grouping.
    #[gpui::test]
    fn deleting_a_group_returns_its_tabs_to_auto_grouping(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);

        let work = app.update(&mut vcx, |app, cx| {
            let work = label(app, "work", cx);
            plant_repo(app, 0, "/w/alpha", "/w/alpha", cx);
            app.set_tab_group(0, Some(work), cx);
            app.set_tab_group(1, Some(work), cx);
            work
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, cx| app.delete_group(work, cx));
        vcx.run_until_parked();

        app.update(&mut vcx, |app, cx| {
            assert_eq!(app.tabs.len(), 2, "no tab was closed");
            assert!(app.sidebar_groups.pinned.is_empty());
            assert!(app.tabs.iter().all(|t| t.group.get().is_none()));
            assert_eq!(app.sidebar_group_keys(cx)[0], repo("/w/alpha"));
        });
    }

    /// Clicking a pinned folder's pin returns its tabs to auto grouping,
    /// without closing them or folding the resulting auto group.
    #[gpui::test]
    fn clicking_a_folder_groups_pin_unpins_without_closing_or_folding(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);

        let kept = app.update(&mut vcx, |app, cx| {
            plant_repo(app, 0, "/w/kept/src", "/w/kept", cx);
            let kept = folder(app, "/w/kept", cx);
            app.set_tab_group(0, Some(kept), cx);
            cx.notify();
            kept
        });
        vcx.run_until_parked();

        let pin = vcx
            .debug_bounds("sidebar-group-pin-mark")
            .expect("a pinned group's header draws its pin");
        vcx.simulate_click(pin.center(), gpui::Modifiers::none());
        vcx.run_until_parked();

        app.update(&mut vcx, |app, cx| {
            assert!(
                !app.sidebar_groups.pinned.iter().any(|g| g.id == kept),
                "clicking the pin unpins the group"
            );
            assert_eq!(app.tabs.len(), 1, "the session is not closed");
            assert_eq!(app.tabs[0].group.get(), None);
            assert_eq!(app.sidebar_group_keys(cx)[0], repo("/w/kept"));
            assert!(
                app.sidebar_groups.auto_collapsed.is_empty(),
                "the pin click does not fold the group"
            );
        });
    }

    #[gpui::test]
    fn clicking_a_groups_pin_twice_returns_to_auto_grouping(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);
        app.update(&mut vcx, |app, cx| {
            plant_repo(app, 0, "/w/kept", "/w/kept", cx);
            cx.notify();
        });
        vcx.run_until_parked();

        let pin = vcx
            .debug_bounds("sidebar-group-pin-0")
            .expect("auto group pin");
        vcx.simulate_click(pin.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        app.update(&mut vcx, |app, _| {
            assert_eq!(app.sidebar_groups.pinned.len(), 1);
            assert!(!app.sidebar_groups.pinned[0].collapsed);
        });

        let pin = vcx
            .debug_bounds("sidebar-group-pin-mark")
            .expect("pinned group pin");
        vcx.simulate_click(pin.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        app.update(&mut vcx, |app, cx| {
            assert!(app.sidebar_groups.pinned.is_empty());
            assert_eq!(app.tabs.len(), 1);
            assert_eq!(app.tabs[0].group.get(), None);
            assert_eq!(app.sidebar_group_keys(cx)[0], repo("/w/kept"));
            assert!(app.sidebar_groups.auto_collapsed.is_empty());
        });
    }

    /// Pinning an auto group keeps the tabs in it now, keeps its fold, and —
    /// for a repo — keeps its folder, so tabs walking in later join too.
    #[gpui::test]
    fn pinning_an_auto_group_keeps_its_tabs_and_its_folder(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 3);

        app.update(&mut vcx, |app, cx| {
            plant_repo(app, 0, "/w/alpha", "/w/alpha", cx);
            plant_repo(app, 1, "/w/alpha/src", "/w/alpha", cx);
            plant_repo(app, 2, "/w/beta", "/w/beta", cx);
            app.toggle_sidebar_group(repo("/w/alpha").as_ref(), cx);
            cx.notify();
        });
        vcx.run_until_parked();
        app.update(&mut vcx, |app, cx| {
            app.pin_auto_group(AutoKey::Repo(PathBuf::from("/w/alpha")), cx)
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            let group = app.sidebar_groups.pinned.first().expect("pinned");
            assert_eq!(group.folder.as_deref(), Some("/w/alpha"));
            assert!(group.collapsed, "the fold came along");
            assert!(app.sidebar_groups.auto_collapsed.is_empty());
            assert_eq!(app.tabs[0].group.get(), Some(group.id));
            assert_eq!(app.tabs[1].group.get(), Some(group.id));
            assert_eq!(app.tabs[2].group.get(), None, "beta stays auto");
        });
    }

    /// Moving a tab into an auto group pins that group, in one edit: the
    /// group's own tabs and the moved one end up in a single folder group.
    #[gpui::test]
    fn moving_a_tab_into_an_auto_group_pins_it_with_the_tab(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 3);
        let r = AutoKey::Repo(PathBuf::from("/w/r"));
        app.update(&mut vcx, |app, cx| {
            for i in 0..2 {
                *app.tabs[i].auto_group.borrow_mut() = Some(r.clone());
            }
            *app.tabs[2].auto_group.borrow_mut() = Some(AutoKey::Repo(PathBuf::from("/w/s")));
            cx.notify();
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, cx| {
            app.move_tab_to(2, GroupKey::Auto(r.clone()), cx)
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, cx| {
            let [group] = app.sidebar_groups.pinned.as_slice() else {
                panic!("exactly one pinned group: {:?}", app.sidebar_groups.pinned);
            };
            assert_eq!(group.folder.as_deref(), Some("/w/r"));
            for i in 0..3 {
                assert_eq!(app.tabs[i].group.get(), Some(group.id), "tab {i}");
            }
            let keys = app.sidebar_group_keys(cx);
            assert!(
                !keys.contains(&Some(GroupKey::Auto(r.clone()))),
                "r is no longer an auto group"
            );
        });
    }

    /// A tab dragged out of a folder group while still in the repo is drawn
    /// under the repo's auto group, beside the folder group keeping the same
    /// directory. Moving a tab into that auto group joins the kept group
    /// rather than pinning the folder a second time.
    #[gpui::test]
    fn moving_into_an_auto_group_whose_folder_is_kept_joins_the_kept_group(
        cx: &mut TestAppContext,
    ) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 3);
        let r = AutoKey::Repo(PathBuf::from("/w/r"));
        let kept = PinnedGroup::folder(Path::new("/w/r"));
        let id = kept.id;
        app.update(&mut vcx, |app, cx| {
            app.sidebar_groups.pinned.push(kept);
            app.tabs[0].group.set(Some(id));
            for i in 0..2 {
                *app.tabs[i].auto_group.borrow_mut() = Some(r.clone());
            }
            *app.tabs[2].auto_group.borrow_mut() = Some(AutoKey::Repo(PathBuf::from("/w/s")));
            cx.notify();
        });
        vcx.run_until_parked();
        app.update(&mut vcx, |app, cx| {
            assert!(
                app.sidebar_group_keys(cx)
                    .contains(&Some(GroupKey::Auto(r.clone()))),
                "tab 1 is drawn under the repo's auto group"
            );
            app.move_tab_to(2, GroupKey::Auto(r.clone()), cx)
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            let [group] = app.sidebar_groups.pinned.as_slice() else {
                panic!("still one pinned group: {:?}", app.sidebar_groups.pinned);
            };
            assert_eq!(group.id, id);
            for i in 0..3 {
                assert_eq!(app.tabs[i].group.get(), Some(id), "tab {i}");
            }
        });
    }

    /// A pinned group with no tabs is still drawn — it is kept until it is
    /// deleted — while an auto group with none simply is not there.
    #[gpui::test]
    fn an_empty_pinned_group_still_has_a_section(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);

        app.update(&mut vcx, |app, cx| {
            let work = label(app, "work", cx);
            let keys = app.sidebar_group_keys(cx);
            let sections = sidebar_sections(&keys, &app.sidebar_groups);
            assert_eq!(sections[0].key, Some(GroupKey::Pinned(work)));
            assert!(sections[0].tabs.is_empty());
        });
    }

    #[gpui::test]
    fn folding_a_group_takes_its_rows_off_the_sidebar(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 3);
        let alpha = AutoKey::Repo(PathBuf::from("/w/alpha"));
        let beta = AutoKey::Repo(PathBuf::from("/w/beta"));

        app.update(&mut vcx, |app, cx| {
            for (i, root) in [(0, &alpha), (1, &alpha), (2, &beta)] {
                *app.tabs[i].auto_group.borrow_mut() = Some(root.clone());
            }
            app.active = 2;
            cx.notify();
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            assert!(
                (0..3).all(|i| drawn(app, i)),
                "every row is on screen before anything is folded"
            );
        });

        let alpha_key = GroupKey::Auto(alpha.clone());
        app.update(&mut vcx, |app, cx| {
            app.toggle_sidebar_group(Some(&alpha_key), cx)
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            assert!(
                !drawn(app, 0) && !drawn(app, 1),
                "the folded group's rows left no rectangle behind"
            );
            assert!(drawn(app, 2), "the group next to it is untouched");
            assert_eq!(
                app.sidebar_groups.auto_collapsed,
                vec![alpha.clone()],
                "the fold is kept with the workspace, where the next launch reads it"
            );
        });

        app.update(&mut vcx, |app, cx| {
            app.toggle_sidebar_group(Some(&alpha_key), cx)
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            assert!((0..3).all(|i| drawn(app, i)), "unfolding brings them back");
            assert!(
                app.sidebar_groups.auto_collapsed.is_empty(),
                "and takes the entry back out rather than piling up"
            );
        });
    }

    /// A middle click closes the row under it, wherever on the row it lands,
    /// and leaves the others and the active tab alone.
    #[gpui::test]
    fn a_middle_click_closes_the_row_under_it(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 3);
        vcx.run_until_parked();

        let (row, kept) = app.update(&mut vcx, |app, _| {
            assert!(drawn(app, 1), "the row is on screen to be clicked");
            let kept = [app.tabs[0].tree_id.get(), app.tabs[2].tree_id.get()];
            (app.sidebar_slots.borrow()[1], kept)
        });
        vcx.simulate_mouse_down(row.center(), MouseButton::Middle, gpui::Modifiers::none());
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            let left: Vec<_> = app.tabs.iter().map(|t| t.tree_id.get()).collect();
            assert_eq!(left, kept, "only the middle-clicked tab is gone");
            assert_eq!(app.active, 0, "the active tab stays active");
        });
    }

    #[gpui::test]
    fn a_search_outranks_a_fold(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);
        let alpha = AutoKey::Repo(PathBuf::from("/w/alpha"));

        app.update(&mut vcx, |app, cx| {
            for i in 0..2 {
                *app.tabs[i].auto_group.borrow_mut() = Some(alpha.clone());
            }
            app.toggle_sidebar_group(Some(&GroupKey::Auto(alpha.clone())), cx);
        });
        vcx.run_until_parked();
        app.update(&mut vcx, |app, _| {
            assert!(!drawn(app, 1), "folded, so the row is not drawn");
        });

        // Whatever the row is actually showing — the label is derived from the
        // test process's cwd, and this has to be a query that matches it.
        app.update_in(&mut vcx, |app, window, cx| {
            let label = app.tab_label(&app.tabs[1], 1, Some(window), cx).to_string();
            app.sidebar_search.update(cx, |state, cx| {
                state.set_value(&label, window, cx);
            });
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            assert!(
                drawn(app, 1),
                "a row a query matches has to show, fold or no fold"
            );
        });
    }

    /// A fold hides every row the group has, the active one included. The
    /// alternative — leaving the active row on screen under a shut chevron,
    /// with the header counting rows that are not drawn — looks like a list
    /// that failed to load, which is what folding a group you are working in
    /// used to produce.
    #[gpui::test]
    fn a_fold_hides_the_active_row_too(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);
        let alpha = GroupKey::Auto(AutoKey::Repo(PathBuf::from("/w/alpha")));

        app.update(&mut vcx, |app, cx| {
            for i in 0..2 {
                *app.tabs[i].auto_group.borrow_mut() = alpha.auto().cloned();
            }
            app.active = 0;
            app.toggle_sidebar_group(Some(&alpha), cx);
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            assert!(!drawn(app, 0), "the active row folds away with the rest");
            assert!(!drawn(app, 1), "and so does everything else in the group");
        });

        app.update(&mut vcx, |app, cx| {
            app.toggle_sidebar_group(Some(&alpha), cx)
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            assert!((0..2).all(|i| drawn(app, i)), "unfolding brings both back");
        });
    }
    /// The divider stands between kept and derived groups, so it is there
    /// exactly when something is kept — and it is recorded, because a tab
    /// dropped below it leaves its pinned group.
    #[gpui::test]
    fn the_divider_is_drawn_once_something_is_pinned(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);
        app.update(&mut vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
        app.update(&mut vcx, |app, _| {
            assert!(app.sidebar_divider.get().is_none(), "nothing kept, no line");
        });

        app.update(&mut vcx, |app, cx| {
            label(app, "work", cx);
        });
        vcx.run_until_parked();
        app.update(&mut vcx, |app, _| {
            assert!(app.sidebar_divider.get().is_some(), "kept, so a line");
        });
    }

    /// An empty pinned group stays on screen, and takes drops like any other:
    /// its block is recorded where a dragged tab looks for somewhere to land.
    #[gpui::test]
    fn an_empty_pinned_group_is_drawn_and_takes_drops(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);

        let work = app.update(&mut vcx, |app, cx| label(app, "work", cx));
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            let landing = app.sidebar_group_slots.borrow();
            let block = landing
                .iter()
                .find(|(id, _)| *id == work)
                .expect("the empty group was drawn");
            assert!(block.1.size.height > px(0.));
        });
    }

    /// Pinned headers are ordered by hand; a drag lands as a new order for
    /// the list, not for the tabs.
    #[gpui::test]
    fn a_pinned_drag_reorders_the_groups_not_the_tabs(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);

        app.update(&mut vcx, |app, cx| {
            let (a, b, c) = (
                label(app, "a", cx),
                label(app, "b", cx),
                label(app, "c", cx),
            );
            app.set_tab_group(0, Some(a), cx);
            app.set_tab_group(1, Some(c), cx);
            let tabs: Vec<_> = app.tabs.iter().map(|t| t.tree_id.get()).collect();
            app.apply_pinned_order(&[2, 0, 1], cx);
            assert_eq!(
                app.pinned_group_names()
                    .into_iter()
                    .map(|(id, _)| id)
                    .collect::<Vec<_>>(),
                vec![c, a, b]
            );
            assert_eq!(
                app.tabs.iter().map(|t| t.tree_id.get()).collect::<Vec<_>>(),
                tabs,
                "the tabs stayed where they were"
            );
            // An order that is not a permutation of the list changes nothing.
            app.apply_pinned_order(&[0, 1], cx);
            assert_eq!(app.sidebar_groups.pinned.len(), 3);
        });
    }

    /// "New Tab" on a pinned group opens a tab in it — joining outright,
    /// without waiting for a cwd to walk in, since a label group has nothing
    /// to walk into.
    #[gpui::test]
    fn a_label_group_can_be_filled_from_its_header(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);

        let before = app.update(&mut vcx, |app, _| app.tabs.len());
        let work = app.update_in(&mut vcx, |app, window, cx| {
            let work = label(app, "work", cx);
            app.new_tab_in_group(GroupKey::Pinned(work), window, cx);
            work
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            // A harness without a daemon may refuse to spawn; when it does
            // open one, it has to be in the group.
            if app.tabs.len() > before {
                assert_eq!(app.tabs[app.active].group.get(), Some(work));
            }
        });
    }

    /// Clearing a folder keeps the name the header was showing: a folder
    /// group nobody renamed reads its folder's name, and would read nothing
    /// once the folder is gone.
    #[gpui::test]
    fn clearing_a_folder_keeps_the_name_it_was_showing(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);

        app.update(&mut vcx, |app, cx| {
            let tty7 = folder(app, "/w/tty7", cx);
            app.set_group_folder(tty7, None, cx);
            let group = app.sidebar_groups.get(tty7).expect("still pinned");
            assert_eq!(group.folder, None);
            assert_eq!(group.given_name(), Some("tty7"));
            app.set_group_folder(tty7, Some(PathBuf::from("/w/else")), cx);
            let group = app.sidebar_groups.get(tty7).expect("still pinned");
            assert_eq!(group.folder.as_deref(), Some("/w/else"));
            assert_eq!(group.given_name(), Some("tty7"), "a set name stays");
        });
    }
    /// A folder dropped from Finder is pinned; a file is let fall, and a
    /// folder already pinned is not pinned twice.
    #[gpui::test]
    fn a_dropped_folder_is_pinned_and_a_dropped_file_is_not(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("notes.txt");
        std::fs::write(&file, "x").expect("write");

        app.update(&mut vcx, |app, cx| {
            let paths = [dir.path().to_path_buf(), file.clone()];
            app.pin_dropped_folders(&paths, cx);
            app.pin_dropped_folders(&paths, cx);
            let folders: Vec<_> = app
                .sidebar_groups
                .pinned
                .iter()
                .map(|g| g.folder.clone())
                .collect();
            assert_eq!(
                folders,
                vec![Some(dir.path().to_string_lossy().into_owned())]
            );
        });
    }

    /// The palette's "New Group" makes an empty pinned group and opens its
    /// name for typing.
    #[gpui::test]
    fn the_palette_makes_an_empty_group_ready_to_name(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);

        app.update_in(&mut vcx, |app, window, cx| {
            app.new_empty_group(window, cx);
            let id = app.sidebar_groups.pinned[0].id;
            assert_eq!(app.group_rename.as_ref().map(|r| r.group), Some(id));
            assert!(app.tabs.iter().all(|t| t.group.get().is_none()));
            let kinds: Vec<_> = app
                .search_actions(window, cx)
                .into_iter()
                .map(|c| c.kind)
                .collect();
            assert!(kinds.contains(&crate::ui::search::CommandKind::NewGroup));
            assert!(
                kinds.contains(&crate::ui::search::CommandKind::OpenFolderAsGroup),
                "a workspace on this computer can pick a folder"
            );
        });
    }

    /// Groups that arrive from another window, or from the machine at launch,
    /// are not folders this window's tabs walked into. A tab sitting in one —
    /// here, one that was dragged out of it — stays where it is.
    #[gpui::test]
    fn groups_arriving_from_elsewhere_pull_no_tab_in(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);

        app.update(&mut vcx, |app, cx| {
            plant_repo(app, 0, "/w/probed/sub", "/w/probed", cx);
            cx.notify();
        });
        vcx.run_until_parked();
        app.update(&mut vcx, |app, cx| {
            let mut groups = WorkspaceGroups::default();
            groups
                .pinned
                .push(PinnedGroup::folder(Path::new("/w/probed")));
            app.adopt_sidebar_groups(groups, cx);
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            assert_eq!(app.tabs[0].group.get(), None);
        });
    }

    /// A tab restored from the tree is drawn in the auto group it last had
    /// before any probe has answered — the launch no longer parks every tab
    /// in Ungrouped — and the live answer, once it lands, wins and becomes
    /// the new hint. A hint never outranks a pinned group.
    #[gpui::test]
    fn a_restored_tab_is_drawn_from_its_hint_until_a_probe_answers(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);

        app.update(&mut vcx, |app, cx| {
            for i in 0..2 {
                let pane = std::mem::replace(&mut app.tabs[i].pane, crate::ui::pane::Pane::Empty);
                let tree = tty7_core::core::machine::Tab {
                    id: app.tabs[i].tree_id.get(),
                    name: None,
                    group: None,
                    last_auto: Some(AutoKey::Repo(PathBuf::from("/w/alpha"))),
                    root: tty7_core::core::machine::PaneNode::Leaf { pane: 1 },
                    hibernated: false,
                };
                app.tabs[i] = crate::ui::app::Tab::from_tree(&tree, pane);
            }
            let work = label(app, "work", cx);
            app.tabs[1].group.set(Some(work));
            let keys = app.sidebar_group_keys(cx);
            assert_eq!(
                keys[0],
                repo("/w/alpha"),
                "drawn from the hint, no probe yet"
            );
            assert_eq!(
                keys[1],
                Some(GroupKey::Pinned(work)),
                "a pinned group outranks any hint"
            );
            plant_repo(app, 0, "/w/beta/src", "/w/beta", cx);
            cx.notify();
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, cx| {
            assert_eq!(
                app.sidebar_group_keys(cx)[0],
                repo("/w/beta"),
                "the probe wins"
            );
            let (desired, _, _) = crate::ui::tree_sync::desired_tabs(app, cx);
            assert_eq!(
                desired[0].last_auto,
                Some(AutoKey::Repo(PathBuf::from("/w/beta"))),
                "and is what goes up as the next launch's hint"
            );
        });
    }

    /// A header's pin and "+" are 24px targets though the header is 22px,
    /// and take a press while faded out: the pointer has not been over the
    /// header yet, so the buttons are at zero opacity when the click lands.
    #[gpui::test]
    fn header_buttons_are_full_size_targets_that_take_a_press(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);
        let alpha = AutoKey::Repo(PathBuf::from("/w/alpha"));
        app.update(&mut vcx, |app, cx| {
            for i in 0..2 {
                *app.tabs[i].auto_group.borrow_mut() = Some(alpha.clone());
            }
            cx.notify();
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        let min = px(crate::ui::tab_strip::MIN_TARGET);
        let pin = vcx
            .debug_bounds("sidebar-group-pin-0")
            .expect("an auto group's header draws a pin button");
        let add = vcx
            .debug_bounds("sidebar-group-add-0")
            .expect("and a new-tab button");
        for (name, b) in [("pin", pin), ("+", add)] {
            assert!(
                b.size.width >= min && b.size.height >= min,
                "the {name} button is a {:?} target, under the 24px floor",
                b.size
            );
        }

        vcx.simulate_click(pin.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        app.update(&mut vcx, |app, _| {
            assert!(
                app.sidebar_groups
                    .pinned
                    .iter()
                    .any(|g| g.folder.as_deref() == Some("/w/alpha")),
                "a press on the faded pin keeps the group"
            );
        });
    }

    /// Double-clicking a row opens the same rename box the context menu does,
    /// on that row's tab. The box has to survive the click that opened it: a
    /// focus left behind on the terminal would blur it shut straight away.
    #[gpui::test]
    fn double_clicking_a_row_renames_its_tab(cx: &mut TestAppContext) {
        use crate::ui::app::test_window::double_click;
        use gpui::Focusable;

        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);
        vcx.simulate_resize(gpui::size(px(1200.), px(800.)));
        vcx.run_until_parked();

        let (row, id) = app.update(&mut vcx, |app, _| {
            assert!(drawn(app, 1), "the sidebar row is on screen to click");
            assert!(app.renaming.is_none());
            (app.sidebar_slots.borrow()[1], app.tabs[1].tree_id.get())
        });
        double_click(&mut vcx, row.center());

        app.update_in(&mut vcx, |app, window, cx| {
            assert_eq!(app.active, 1, "the first click put the tab on screen");
            let renaming = app.renaming.as_ref().expect("the second opened a rename");
            assert_eq!(renaming.tab, id, "on the row that was clicked");
            assert!(
                renaming.input.focus_handle(cx).is_focused(window),
                "with the box focused for typing"
            );
        });
    }

    #[gpui::test]
    fn project_cards_do_not_shrink_or_clip_rows_in_scroll_viewport(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 12);
        vcx.simulate_resize(gpui::size(px(1200.), px(460.)));
        app.update(&mut vcx, |app, cx| {
            for g in 0..6 {
                let id = label(app, &format!("proj-{g}"), cx);
                app.set_tab_group(2 * g, Some(id), cx);
                app.set_tab_group(2 * g + 1, Some(id), cx);
            }
            cx.notify();
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        app.update(&mut vcx, |app, _| {
            let groups = app.sidebar_group_slots.borrow();
            let rows = app.sidebar_slots.borrow();
            assert_eq!(groups.len(), 6, "all 6 project cards are laid out");
            assert_eq!(rows.len(), 12, "all 12 session rows are laid out");

            let min_group_h = px(HEADER_HEIGHT + 2. * SESSION_ROW_HEIGHT);
            for (g, (_, group_bounds)) in groups.iter().enumerate() {
                assert!(
                    group_bounds.size.height >= min_group_h - px(1.),
                    "card {g} compressed vertically to {:?} (expected >= {:?})",
                    group_bounds.size.height,
                    min_group_h
                );
                for slot in [2 * g, 2 * g + 1] {
                    let row = rows[slot];
                    // `canvas` sits inside `.border_1()` (1px top + 1px bottom), so its
                    // uncompressed inner height is `SESSION_ROW_HEIGHT - 2.`.
                    assert!(
                        row.size.height >= px(SESSION_ROW_HEIGHT - 3.),
                        "row {slot} compressed vertically to {:?}",
                        row.size.height
                    );
                    assert!(
                        row.top() >= group_bounds.top()
                            && row.bottom() <= group_bounds.bottom() + px(1.),
                        "row {slot} ({:?}..{:?}) clipped outside card {g} ({:?}..{:?})",
                        row.top(),
                        row.bottom(),
                        group_bounds.top(),
                        group_bounds.bottom(),
                    );
                }
            }
        });
    }

    #[gpui::test]
    fn sidebar_divider_keeps_group_gap_when_list_scrolls(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 10);
        vcx.simulate_resize(gpui::size(px(1200.), px(420.)));
        app.update(&mut vcx, |app, cx| {
            let pinned = label(app, "pinned-proj", cx);
            app.set_tab_group(0, Some(pinned), cx);
            app.set_tab_group(1, Some(pinned), cx);
            for (g, pair) in [(0, [2, 3]), (1, [4, 5]), (2, [6, 7]), (3, [8, 9])] {
                let root = format!("/w/auto-{g}");
                for i in pair {
                    plant_repo(app, i, &root, &root, cx);
                }
            }
            cx.notify();
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        let divider = app
            .update(&mut vcx, |app, _| app.sidebar_divider.get())
            .expect("divider should be laid out between pinned and auto groups");
        assert!(
            (divider.size.height - px(GROUP_GAP)).abs() < px(0.5),
            "divider must not shrink below GROUP_GAP ({GROUP_GAP}), got {:?}",
            divider.size.height
        );

        let card0 = vcx
            .debug_bounds("sidebar-group-card-0")
            .expect("pinned card bounds");
        let card1 = vcx
            .debug_bounds("sidebar-group-card-1")
            .expect("first auto card bounds");
        let card2 = vcx
            .debug_bounds("sidebar-group-card-2")
            .expect("second auto card bounds");
        let pinned_to_auto = card1.top() - card0.bottom();
        let auto_to_auto = card2.top() - card1.bottom();
        assert!(
            (pinned_to_auto - px(GROUP_GAP)).abs() < px(0.5),
            "pinned-to-auto gap ({pinned_to_auto:?}) should equal GROUP_GAP ({GROUP_GAP})"
        );
        assert!(
            (auto_to_auto - px(GROUP_GAP)).abs() < px(0.5),
            "auto-to-auto gap ({auto_to_auto:?}) should equal GROUP_GAP ({GROUP_GAP})"
        );
    }

    #[gpui::test]
    fn sidebar_list_scrolls_without_scrollbar_overlay(cx: &mut TestAppContext) {
        use gpui::{ScrollDelta, ScrollWheelEvent, point};

        let (app, mut vcx, _streams) = harness_with_tabs(cx, 12);
        vcx.simulate_resize(gpui::size(px(1200.), px(360.)));
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        let scroll = app.read_with(&vcx, |app, _| app.sidebar_scroll.clone());
        assert!(
            scroll.max_offset().y > px(0.),
            "sidebar list should overflow vertically in a 360px window, got {:?}",
            scroll.max_offset()
        );
        assert_eq!(scroll.offset().y, px(0.));

        let bounds = scroll.bounds();
        vcx.simulate_mouse_move(bounds.center(), None, gpui::Modifiers::none());
        vcx.simulate_event(ScrollWheelEvent {
            position: bounds.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-60.))),
            modifiers: gpui::Modifiers::none(),
            touch_phase: Default::default(),
        });
        vcx.run_until_parked();

        let scrolled_offset = scroll.offset().y;
        assert!(
            scrolled_offset < px(0.),
            "wheel scroll should still scroll the sidebar list, got {:?}",
            scrolled_offset
        );

        let right_edge_spot = point(bounds.right() - px(4.), bounds.bottom() - px(6.));
        vcx.simulate_click(right_edge_spot, gpui::Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(
            scroll.offset().y,
            scrolled_offset,
            "clicking the right edge must not jump an invisible scrollbar track"
        );

        vcx.simulate_mouse_move(bounds.center(), None, gpui::Modifiers::none());
        vcx.simulate_event(ScrollWheelEvent {
            position: bounds.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(120.))),
            modifiers: gpui::Modifiers::none(),
            touch_phase: Default::default(),
        });
        vcx.run_until_parked();
        assert_eq!(scroll.offset().y, px(0.));

        app.update_in(&mut vcx, |app, window, cx| {
            app.activate(11, window, cx);
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(
            scroll.offset().y < px(0.),
            "activating an off-screen tab should still reveal it via sidebar_scroll, got {:?}",
            scroll.offset().y
        );
    }

    #[gpui::test]
    fn sidebar_projects_header_stays_fixed_when_list_scrolls(cx: &mut TestAppContext) {
        use gpui::{ScrollDelta, ScrollWheelEvent, point};

        let (app, mut vcx, _streams) = harness_with_tabs(cx, 12);
        vcx.simulate_resize(gpui::size(px(1200.), px(360.)));
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        let scroll = app.read_with(&vcx, |app, _| app.sidebar_scroll.clone());
        assert!(
            scroll.max_offset().y > px(0.),
            "sidebar list should overflow vertically in a 360px window, got {:?}",
            scroll.max_offset()
        );

        let header_before = vcx
            .debug_bounds("sidebar-projects-header")
            .expect("sidebar projects header bounds");
        let count_before = vcx
            .debug_bounds("sidebar-sessions-count")
            .expect("sidebar sessions count bounds");
        let row0_before = vcx
            .debug_bounds("sidebar-tab-row-0")
            .expect("first sidebar tab row bounds");
        assert!(
            header_before.bottom() <= scroll.bounds().top() + px(0.5),
            "projects header ({header_before:?}) must sit above scrolling list ({:?})",
            scroll.bounds()
        );

        let bounds = scroll.bounds();
        vcx.simulate_mouse_move(bounds.center(), None, gpui::Modifiers::none());
        vcx.simulate_event(ScrollWheelEvent {
            position: bounds.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-120.))),
            modifiers: gpui::Modifiers::none(),
            touch_phase: Default::default(),
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        assert!(
            scroll.offset().y < px(0.),
            "wheel scroll should scroll the sidebar list, got {:?}",
            scroll.offset().y
        );
        let header_after = vcx
            .debug_bounds("sidebar-projects-header")
            .expect("sidebar projects header bounds after scroll");
        let count_after = vcx
            .debug_bounds("sidebar-sessions-count")
            .expect("sidebar sessions count bounds after scroll");
        let row0_after = vcx
            .debug_bounds("sidebar-tab-row-0")
            .expect("first sidebar tab row bounds after scroll");
        assert_eq!(header_after, header_before);
        assert_eq!(count_after, count_before);
        assert!(
            row0_after.top() < row0_before.top(),
            "first tab row should move up on scroll: before={row0_before:?}, after={row0_after:?}"
        );

        vcx.simulate_click(count_after.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        assert!(
            vcx.debug_bounds("session-overview-overlay").is_some(),
            "session count button should still open the overview after scrolling"
        );
    }

    #[gpui::test]
    fn recent_tasks_renders_collapsed_projects_expands_and_toggles_show_more(
        cx: &mut TestAppContext,
    ) {
        use crate::core::cli_agent::CLIAgent;

        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);
        vcx.simulate_resize(gpui::size(px(1200.), px(900.)));
        vcx.run_until_parked();

        app.update(&mut vcx, |app, cx| {
            let host_id = app.spawn_host(cx);
            app.sidebar_recent.host = Some(host_id);
            let mut sessions = Vec::new();
            for i in 0..10usize {
                let dir = PathBuf::from(format!("/w/recent-{i}"));
                let base_ts = 10_000_u64 - (i as u64 * 100);
                sessions.push(PastSession {
                    agent: CLIAgent::Codex,
                    id: format!("sess-{i}-a"),
                    cwd: Some(dir.clone()),
                    title: format!("Task {i} primary"),
                    branch: None,
                    updated: base_ts,
                });
                if i == 0 {
                    sessions.push(PastSession {
                        agent: CLIAgent::Antigravity,
                        id: format!("sess-{i}-b"),
                        cwd: Some(dir),
                        title: "Task 0 secondary".into(),
                        branch: None,
                        updated: base_ts - 10,
                    });
                }
            }
            app.sidebar_recent.sessions = sessions;
            cx.notify();
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        for selector in [
            "sidebar-recent-project-0",
            "sidebar-recent-project-1",
            "sidebar-recent-project-2",
            "sidebar-recent-project-3",
            "sidebar-recent-project-4",
            "sidebar-recent-project-5",
            "sidebar-recent-project-6",
            "sidebar-recent-project-7",
        ] {
            assert!(
                vcx.debug_bounds(selector).is_some(),
                "{selector} should render by default"
            );
        }
        assert!(
            vcx.debug_bounds("sidebar-recent-project-8").is_none(),
            "projects beyond RECENT_TASKS_DEFAULT_PROJECTS stay hidden before clicking show more"
        );
        assert!(
            vcx.debug_bounds("sidebar-recent-session-0-0").is_none(),
            "recent project sessions should start collapsed"
        );

        let project0 = vcx
            .debug_bounds("sidebar-recent-project-0")
            .expect("project 0 bounds");
        vcx.simulate_click(project0.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(
            vcx.debug_bounds("sidebar-recent-session-0-0").is_some(),
            "clicking recent project 0 expands its first session"
        );
        assert!(
            vcx.debug_bounds("sidebar-recent-session-0-1").is_some(),
            "clicking recent project 0 expands its second session"
        );

        let toggle_more = vcx
            .debug_bounds("sidebar-recent-toggle-more")
            .expect("show more toggle bounds");
        vcx.simulate_click(toggle_more.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(vcx.debug_bounds("sidebar-recent-project-8").is_some());
        assert!(vcx.debug_bounds("sidebar-recent-project-9").is_some());
    }

    #[gpui::test]
    fn recent_tasks_hides_and_restores_with_config_switch(cx: &mut TestAppContext) {
        use crate::core::cli_agent::CLIAgent;

        crate::core::config::pin_test_config_dir();
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);
        vcx.simulate_resize(gpui::size(px(1200.), px(900.)));
        vcx.run_until_parked();

        app.update(&mut vcx, |app, cx| {
            let host_id = app.spawn_host(cx);
            app.sidebar_recent.host = Some(host_id);
            app.sidebar_recent.sessions = vec![PastSession {
                agent: CLIAgent::Codex,
                id: "sess-toggle-0".into(),
                cwd: Some(PathBuf::from("/w/recent-toggle")),
                title: "Toggle recent task".into(),
                branch: None,
                updated: 10_000,
            }];
            cx.notify();
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        assert!(vcx.debug_bounds("sidebar-recent-project-0").is_some());

        app.update(&mut vcx, |app, cx| {
            app.set_sidebar_show_recent_tasks(false, cx);
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(
            vcx.debug_bounds("sidebar-recent-project-0").is_none(),
            "turning off sidebar_show_recent_tasks hides the section"
        );

        app.update(&mut vcx, |app, cx| {
            app.set_sidebar_show_recent_tasks(true, cx);
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(
            vcx.debug_bounds("sidebar-recent-project-0").is_some(),
            "turning on sidebar_show_recent_tasks restores the section"
        );
    }

    #[gpui::test]
    fn leaving_a_pinned_folder_follows_the_new_directory_or_target_folder(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);

        app.update(&mut vcx, |app, cx| {
            let alpha = folder(app, "/w/alpha", cx);
            let beta = folder(app, "/w/beta", cx);

            // Immediate `cd` right after spawning inside a pinned folder, before
            // the first settled frame in `/w/alpha`.
            let place = app.spawn_group(Some(Path::new("/w/alpha/sub")), cx);
            place.seat(&app.tabs[1]);
            assert_eq!(app.tabs[1].group.get(), Some(alpha));
            plant_plain(app, 1, "/w/else", cx);
            app.settle_sidebar_groups(cx);
            assert_eq!(app.tabs[1].group.get(), None);
            assert_eq!(app.sidebar_group_keys(cx)[1], repo("/w/else"));

            // Settled inside `/w/alpha`, then `cd` outside to a repo, into
            // another pinned folder, and back across pinned folders.
            plant_repo(app, 0, "/w/alpha/sub", "/w/alpha", cx);
            app.settle_sidebar_groups(cx);
            assert_eq!(app.tabs[0].group.get(), Some(alpha));

            plant_repo(app, 0, "/w/gamma/src", "/w/gamma", cx);
            app.settle_sidebar_groups(cx);
            assert_eq!(app.tabs[0].group.get(), None);
            assert_eq!(app.sidebar_group_keys(cx)[0], repo("/w/gamma"));

            plant_repo(app, 0, "/w/beta/src", "/w/beta", cx);
            app.settle_sidebar_groups(cx);
            assert_eq!(app.tabs[0].group.get(), Some(beta));

            plant_repo(app, 0, "/w/alpha/src", "/w/alpha", cx);
            app.settle_sidebar_groups(cx);
            assert_eq!(app.tabs[0].group.get(), Some(alpha));
            assert_eq!(app.sidebar_group_keys(cx)[0], Some(GroupKey::Pinned(alpha)));
        });
    }

    #[gpui::test]
    fn a_tab_in_a_label_group_stays_put_when_cding_out_of_a_pinned_folder(cx: &mut TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);

        app.update(&mut vcx, |app, cx| {
            let work = label(app, "work", cx);
            folder(app, "/w/alpha", cx);
            app.set_tab_group(0, Some(work), cx);
            plant_repo(app, 0, "/w/alpha/sub", "/w/alpha", cx);
            app.settle_sidebar_groups(cx);
            assert_eq!(app.tabs[0].group.get(), Some(work));

            plant_plain(app, 0, "/w/else", cx);
            app.settle_sidebar_groups(cx);
            assert_eq!(app.tabs[0].group.get(), Some(work));
            assert_eq!(app.sidebar_group_keys(cx)[0], Some(GroupKey::Pinned(work)));
        });
    }

    #[gpui::test]
    fn a_tab_manually_placed_in_a_folder_group_from_outside_stays_until_it_enters_and_leaves(
        cx: &mut TestAppContext,
    ) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);

        app.update(&mut vcx, |app, cx| {
            let alpha = folder(app, "/w/alpha", cx);
            plant_plain(app, 0, "/w/else", cx);
            app.settle_sidebar_groups(cx);

            app.set_tab_group(0, Some(alpha), cx);
            app.settle_sidebar_groups(cx);
            app.settle_sidebar_groups(cx);
            assert_eq!(
                app.tabs[0].group.get(),
                Some(alpha),
                "a manually placed external tab is not kicked out before entering"
            );

            plant_repo(app, 0, "/w/alpha/sub", "/w/alpha", cx);
            app.settle_sidebar_groups(cx);
            assert_eq!(app.tabs[0].group.get(), Some(alpha));

            plant_plain(app, 0, "/w/other", cx);
            app.settle_sidebar_groups(cx);
            assert_eq!(app.tabs[0].group.get(), None);
            assert_eq!(app.sidebar_group_keys(cx)[0], repo("/w/other"));
        });
    }

    #[gpui::test]
    fn clearing_a_pinned_groups_folder_keeps_existing_tabs_in_it_after_settling(
        cx: &mut TestAppContext,
    ) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);

        app.update(&mut vcx, |app, cx| {
            let alpha = folder(app, "/w/alpha", cx);
            plant_repo(app, 0, "/w/alpha/sub", "/w/alpha", cx);
            app.settle_sidebar_groups(cx);
            assert_eq!(app.tabs[0].group.get(), Some(alpha));

            app.set_group_folder(alpha, None, cx);
            app.settle_sidebar_groups(cx);
            assert_eq!(app.tabs[0].group.get(), Some(alpha));

            plant_plain(app, 0, "/w/else", cx);
            app.settle_sidebar_groups(cx);
            assert_eq!(app.tabs[0].group.get(), Some(alpha));
        });
    }

    #[gpui::test]
    fn seating_a_new_tab_in_an_auto_group_clears_inherited_pinned_group_and_follows_cd(
        cx: &mut TestAppContext,
    ) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 2);

        app.update(&mut vcx, |app, cx| {
            let alpha = folder(app, "/w/alpha", cx);
            app.set_tab_group(0, Some(alpha), cx);
            app.active = 0;

            let beta = PathBuf::from("/w/beta");
            let place = app.spawn_group(Some(&beta), cx);
            place.seat(&app.tabs[1]);
            assert_eq!(
                app.tabs[1].group.get(),
                Some(alpha),
                "spawn_group inherits the active tab's pinned group"
            );

            app.seat_tab_in_group(1, GroupKey::Auto(AutoKey::Repo(beta)), true, cx);
            assert_eq!(app.tabs[1].group.get(), None);
            assert_eq!(app.sidebar_group_keys(cx)[1], repo("/w/beta"));

            plant_plain(app, 1, "/w/beta", cx);
            app.settle_sidebar_groups(cx);
            assert_eq!(app.sidebar_group_keys(cx)[1], repo("/w/beta"));

            plant_plain(app, 1, "/w/gamma", cx);
            app.settle_sidebar_groups(cx);
            assert_eq!(app.sidebar_group_keys(cx)[1], repo("/w/gamma"));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_light_follows_a_tangent_round_elbow_without_jumps() {
        let branch = TreeBranch::new(10., 0., gpui::point(px(30.), px(50.)));
        assert_eq!(branch.radius, 8.);
        assert_eq!(branch.point(-1.), gpui::point(px(10.), px(0.)));
        assert_eq!(branch.point(branch.length() + 1.), branch.tip);
        let turn_start = branch.vertical();
        let turn_end = turn_start + branch.radius * std::f32::consts::FRAC_PI_2;
        for distance in [turn_start, turn_end] {
            let before = branch.point(distance - 0.01);
            let after = branch.point(distance + 0.01);
            assert!((after.x - before.x).abs() < px(0.021));
            assert!((after.y - before.y).abs() < px(0.021));
        }
        let a = branch.point(turn_start + 0.01);
        assert!((a.x - px(branch.x)).abs() < px(0.001), "vertical tangent");
        let b = branch.point(turn_end - 0.01);
        assert!((b.y - branch.tip.y).abs() < px(0.001), "horizontal tangent");
        for step in 0..branch.length().floor() as usize {
            let a = branch.point(step as f32);
            let b = branch.point(step as f32 + 1.);
            let distance = ((b.x - a.x).as_f32().powi(2) + (b.y - a.y).as_f32().powi(2)).sqrt();
            assert!(
                (distance - 1.).abs() < 0.01,
                "uniform speed through the corner"
            );
        }
    }

    #[test]
    fn codex_status_title_is_not_a_task_summary() {
        let view = crate::ui::machine_mirror::TabView {
            id: crate::core::machine::TabId::new(),
            name: None,
            title: String::new(),
            osc_title: Some("codex|tty7|Ready|01a0xxx".into()),
            cwd: Some("/home/test/project".into()),
            agent: Some(crate::core::cli_agent::CLIAgent::Codex),
            status: None,
            live: true,
            panes: 1,
        };
        assert_eq!(
            agent_task_summary(&view, view.osc_title.clone(), None),
            Some(t(L10nKey::SessionNewTitle).into()),
        );
    }

    #[test]
    fn agent_summary_prefers_session_names_and_preserves_explicit_tab_names() {
        use crate::core::cli_agent::CLIAgent;
        use crate::ui::machine_mirror::TabView;

        let mut view = TabView {
            id: crate::core::machine::TabId::new(),
            name: None,
            title: String::new(),
            osc_title: None,
            cwd: Some("/home/test/project".to_string()),
            agent: Some(CLIAgent::Codex),
            status: None,
            live: true,
            panes: 1,
        };
        assert_eq!(
            agent_task_summary(&view, Some("Codex".into()), None),
            Some(t(L10nKey::SessionNewTitle).into()),
        );
        view.cwd = None;
        assert_eq!(
            agent_task_summary(&view, Some("Codex".into()), None),
            Some(t(L10nKey::SessionNewTitle).into())
        );

        view.osc_title = Some("Fix sidebar layout".into());
        assert_eq!(
            agent_task_summary(&view, view.osc_title.clone(), Some("Generated task name")),
            Some("Generated task name".into()),
        );
        // An explicit name remains a task title even when it names the agent.
        view.name = Some("Codex".into());
        assert_eq!(
            agent_task_summary(&view, Some("Codex".into()), Some("Generated task name")),
            Some("Codex".into()),
        );
    }

    #[test]
    fn supported_agents_use_session_names_and_other_agents_keep_their_osc_title() {
        use crate::core::cli_agent::CLIAgent;
        let mut view = crate::ui::machine_mirror::TabView {
            id: crate::core::machine::TabId::new(),
            name: None,
            title: String::new(),
            osc_title: Some("agent status".into()),
            cwd: Some("/repo".into()),
            agent: None,
            status: None,
            live: true,
            panes: 1,
        };
        for agent in [
            CLIAgent::Codex,
            CLIAgent::Claude,
            CLIAgent::OpenCode,
            CLIAgent::Antigravity,
        ] {
            view.agent = Some(agent);
            view.osc_title = Some(
                if agent == CLIAgent::Antigravity {
                    "agy"
                } else {
                    "agent status"
                }
                .into(),
            );
            assert_eq!(
                agent_task_summary(&view, view.osc_title.clone(), Some("Fix login")),
                Some("Fix login".into()),
            );
            assert_eq!(
                agent_task_summary(&view, view.osc_title.clone(), Some("  ")),
                Some(t(L10nKey::SessionNewTitle).into()),
            );
        }
        view.osc_title = Some("agent status".into());
        view.agent = Some(CLIAgent::CommandCode);
        assert_eq!(
            agent_task_summary(&view, view.osc_title.clone(), None),
            Some("agent status".into()),
        );
    }

    #[test]
    fn reveal_shift_moves_only_rows_out_of_view() {
        let view = (px(100.), px(400.));
        // On screen, or cut by an edge: a click there scrolls nothing.
        assert_eq!(reveal_shift((px(200.), px(230.)), px(0.), view), px(0.));
        assert_eq!(reveal_shift((px(90.), px(120.)), px(0.), view), px(0.));
        assert_eq!(reveal_shift((px(390.), px(420.)), px(0.), view), px(0.));
        // Above: its top lands on the top edge.
        assert_eq!(reveal_shift((px(10.), px(40.)), px(0.), view), px(90.));
        // Below: its bottom lands on the bottom edge.
        assert_eq!(reveal_shift((px(500.), px(530.)), px(0.), view), px(-130.));
    }

    #[test]
    fn a_first_row_revealed_from_above_brings_its_header() {
        let view = (px(100.), px(400.));
        // The header's top, not the row's, lands on the top edge.
        assert_eq!(reveal_shift((px(10.), px(40.)), px(23.), view), px(113.));
        // A header half under the top edge, row on screen: still nothing.
        assert_eq!(reveal_shift((px(110.), px(140.)), px(23.), view), px(0.));
        // Below: the header is already above the row, only the bottom counts.
        assert_eq!(reveal_shift((px(500.), px(530.)), px(23.), view), px(-130.));
    }

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    /// The auto group keyed on repo root `s`.
    fn g(s: &str) -> GroupKey {
        GroupKey::Auto(AutoKey::Repo(p(s)))
    }

    fn host(s: &str) -> GroupKey {
        GroupKey::Auto(AutoKey::SshHost(s.into()))
    }

    fn none() -> WorkspaceGroups {
        WorkspaceGroups::default()
    }

    /// Two machines' `/home/ubuntu` are two directories: each host gets a
    /// group of its own, named for the host.
    #[test]
    fn ssh_tabs_on_two_hosts_land_in_two_groups() {
        let keys = [
            Some(host("ubuntu@alpha")),
            Some(host("ubuntu@beta")),
            Some(host("ubuntu@alpha")),
        ];
        let sections = sidebar_sections(&keys, &none());
        let shape: Vec<(Option<String>, Vec<usize>)> =
            sections.into_iter().map(|s| (s.name, s.tabs)).collect();
        assert_eq!(
            shape,
            vec![
                (Some("ubuntu@alpha".into()), vec![0, 2]),
                (Some("ubuntu@beta".into()), vec![1]),
            ]
        );
    }

    #[test]
    fn a_shell_that_sshd_onward_groups_by_host_and_wsl_does_not() {
        use crate::daemon::protocol::{RemoteContext, RemoteKind};
        let ctx = |kind| RemoteContext {
            kind,
            argv: vec![],
            target: "u@h".into(),
        };
        assert_eq!(
            ssh_host(Some(&ctx(RemoteKind::Ssh))).as_deref(),
            Some("u@h")
        );
        assert_eq!(
            ssh_host(Some(&ctx(RemoteKind::NativeSsh))).as_deref(),
            Some("u@h")
        );
        assert_eq!(ssh_host(Some(&ctx(RemoteKind::Wsl))), None);
        assert_eq!(ssh_host(None), None);
    }

    #[test]
    fn sections_order_groups_by_first_appearance_ungrouped_last() {
        let keys = vec![
            Some(g("/w/beta")),
            None,
            Some(g("/w/alpha")),
            Some(g("/w/beta")),
        ];
        let sections = sidebar_sections(&keys, &none());
        let shape: Vec<(Option<GroupKey>, Option<String>, Vec<usize>)> = sections
            .into_iter()
            .map(|s| (s.key, s.name, s.tabs))
            .collect();
        assert_eq!(
            shape,
            vec![
                (Some(g("/w/beta")), Some("beta".into()), vec![0, 3]),
                (Some(g("/w/alpha")), Some("alpha".into()), vec![2]),
                (None, Some("Ungrouped".into()), vec![1]),
            ]
        );

        let flat = sidebar_sections(&[None, None], &none());
        assert_eq!(flat.len(), 1);
        assert_eq!(flat[0].name, None);
        assert_eq!(flat[0].tabs, vec![0, 1]);
    }

    /// Pinned groups come first, in the order the user gave them, whatever
    /// order their tabs are in — and an empty one keeps its place.
    #[test]
    fn pinned_groups_lead_in_their_own_order_empty_or_not() {
        let mut groups = none();
        let (a, b, c) = (
            PinnedGroup::label("a"),
            PinnedGroup::folder(Path::new("/w/b")),
            PinnedGroup::label("c"),
        );
        groups.pinned = vec![a.clone(), b.clone(), c.clone()];
        let keys = vec![
            Some(g("/w/r")),
            Some(GroupKey::Pinned(c.id)),
            Some(GroupKey::Pinned(a.id)),
            None,
        ];
        let sections = sidebar_sections(&keys, &groups);
        let shape: Vec<(Option<String>, Vec<usize>)> =
            sections.into_iter().map(|s| (s.name, s.tabs)).collect();
        assert_eq!(
            shape,
            vec![
                (Some("a".into()), vec![2]),
                (Some("b".into()), vec![]),
                (Some("c".into()), vec![1]),
                (Some("r".into()), vec![0]),
                (Some("Ungrouped".into()), vec![3]),
            ]
        );
    }

    /// "Move to Group" offers every group the sidebar draws — auto groups
    /// too, not just the pinned ones — in sidebar order.
    #[test]
    fn move_targets_list_every_sidebar_group_in_order() {
        let mut groups = none();
        let work = PinnedGroup::label("work");
        groups.pinned = vec![work.clone()];
        let keys = vec![
            Some(g("/w/r")),
            Some(GroupKey::Pinned(work.id)),
            Some(host("u@h")),
            None,
        ];
        let shape = |index| -> Vec<(GroupKey, String, bool)> {
            move_targets(&keys, &groups, index)
                .into_iter()
                .map(|m| (m.key, m.name, m.checked))
                .collect()
        };
        assert_eq!(
            shape(0),
            vec![
                (GroupKey::Pinned(work.id), "work".into(), false),
                (g("/w/r"), "r".into(), true),
                (host("u@h"), "u@h".into(), false),
            ]
        );
        let checked = |index| -> Vec<bool> { shape(index).into_iter().map(|m| m.2).collect() };
        assert_eq!(checked(1), vec![true, false, false]);
        assert_eq!(
            checked(3),
            vec![false, false, false],
            "an ungrouped tab is in none"
        );
        assert!(move_targets(&[None], &none(), 0).is_empty());
    }

    /// With pinned groups and nothing auto-grouped below them, the rest is
    /// just the list — a header reading "Ungrouped" over all of it would be a
    /// label on nothing.
    #[test]
    fn below_pinned_groups_the_rest_needs_no_header_on_its_own() {
        let mut groups = none();
        let work = PinnedGroup::label("work");
        groups.pinned = vec![work.clone()];
        let keys = vec![Some(GroupKey::Pinned(work.id)), None];
        let sections = sidebar_sections(&keys, &groups);
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[1].name, None);
        assert_eq!(sections[1].tabs, vec![1]);
    }

    /// The badge on a row and the tab ⌘N opens are two readings of one order,
    /// taken in two places. Grouping makes them diverge from `self.tabs`
    /// order — tab 3 sits in the second row here — so if they are ever read
    /// off different things, the badge names a chord that opens another tab.
    #[test]
    fn a_row_badge_names_the_chord_that_opens_that_row() {
        let keys = vec![
            Some(g("/w/beta")),
            None,
            Some(g("/w/alpha")),
            Some(g("/w/beta")),
        ];
        // What `visual_tab_order` returns for a left tab bar.
        let order: Vec<usize> = sidebar_sections(&keys, &none())
            .into_iter()
            .flat_map(|s| s.tabs)
            .collect();
        assert_eq!(order, vec![0, 3, 2, 1]);

        let mut badge_pos = vec![0usize; keys.len()];
        for (n, i) in order.iter().copied().enumerate() {
            badge_pos[i] = n;
        }
        for (row, tab) in order.iter().copied().enumerate() {
            // ActivateTabN → activate_visual(N - 1) → order[N - 1].
            let chord = tab_badge_label(badge_pos[tab]);
            let opens = order[badge_pos[tab]];
            assert_eq!(
                opens, tab,
                "row {row} badges ⌘{chord}, which opens tab {opens}"
            );
        }
    }

    #[test]
    fn reordered_rows_moves_within_the_group_only() {
        let keys = vec![
            Some(g("/w/alpha")),
            Some(g("/w/beta")),
            Some(g("/w/alpha")),
            None,
        ];
        let alpha = Some(g("/w/alpha"));
        assert_eq!(
            reordered_rows(&keys, &none(), &alpha, &[0, 2], 0, 1),
            Some(vec![2, 0, 1, 3])
        );
        assert_eq!(
            reordered_rows(&keys, &none(), &alpha, &[0, 2], 1, 0),
            Some(vec![2, 0, 1, 3])
        );
        assert_eq!(reordered_rows(&keys, &none(), &alpha, &[0, 2], 1, 1), None);
    }

    #[test]
    fn reordered_rows_leaves_filtered_out_rows_alone() {
        let keys = vec![Some(g("/w/a")), Some(g("/w/a")), Some(g("/w/a"))];
        let a = Some(g("/w/a"));
        assert_eq!(
            reordered_rows(&keys, &none(), &a, &[0, 2], 0, 1),
            Some(vec![1, 2, 0])
        );
    }

    /// A pinned group is where a tab was put, and rows move within it the
    /// same way they move within a repo group.
    #[test]
    fn rows_reorder_inside_a_pinned_group_too() {
        let mut groups = none();
        let work = PinnedGroup::label("work");
        groups.pinned = vec![work.clone()];
        let w = Some(GroupKey::Pinned(work.id));
        let keys = vec![w.clone(), Some(g("/w/beta")), w.clone()];
        assert_eq!(
            reordered_rows(&keys, &groups, &w, &[0, 2], 0, 1),
            Some(vec![2, 0, 1])
        );
    }

    #[test]
    fn regrouped_order_moves_the_group_into_the_target_slot() {
        let keys = vec![
            Some(g("/w/alpha")),
            None,
            Some(g("/w/beta")),
            Some(g("/w/alpha")),
            Some(g("/w/gamma")),
        ];
        let r = |s: &str| AutoKey::Repo(p(s));
        assert_eq!(
            regrouped_order(&keys, &r("/w/gamma"), &r("/w/alpha")),
            Some(vec![4, 0, 3, 2, 1])
        );
        assert_eq!(
            regrouped_order(&keys, &r("/w/alpha"), &r("/w/gamma")),
            Some(vec![2, 4, 0, 3, 1])
        );
    }

    #[test]
    fn regrouped_order_ignores_self_and_unknown_roots() {
        let keys = vec![Some(g("/w/alpha")), Some(g("/w/beta"))];
        let r = |s: &str| AutoKey::Repo(p(s));
        assert_eq!(regrouped_order(&keys, &r("/w/alpha"), &r("/w/alpha")), None);
        assert_eq!(regrouped_order(&keys, &r("/w/gone"), &r("/w/beta")), None);
        assert_eq!(regrouped_order(&keys, &r("/w/alpha"), &r("/w/gone")), None);
    }

    #[test]
    fn reordered_pinned_moves_a_header_among_the_ones_shown() {
        let ids: Vec<GroupId> = (0..4).map(|_| GroupId::new()).collect();
        // All four shown: dragging the first onto the third.
        assert_eq!(reordered_pinned(&ids, &ids, 0, 2), Some(vec![1, 2, 0, 3]));
        assert_eq!(reordered_pinned(&ids, &ids, 3, 0), Some(vec![3, 0, 1, 2]));
        assert_eq!(reordered_pinned(&ids, &ids, 1, 1), None);
        // A search hides the second; it keeps its place.
        let shown = [ids[0], ids[2], ids[3]];
        assert_eq!(reordered_pinned(&ids, &shown, 2, 0), Some(vec![3, 0, 1, 2]));
    }

    #[test]
    fn relative_age_formats_recent_minutes_hours_days_and_clock_skew() {
        let now = 10_000_000_000u64;
        assert_eq!(
            format_relative_age(now - 30_000, now),
            t(L10nKey::SidebarTimeJustNow)
        );
        // Clock skew (timestamp slightly ahead of local clock) should clamp to "just now".
        assert_eq!(
            format_relative_age(now + 15_000, now),
            t(L10nKey::SidebarTimeJustNow)
        );
        assert_eq!(format_relative_age(now - 5 * 60_000, now), "5m");
        assert_eq!(format_relative_age(now - 15 * 3_600_000, now), "15h");
        assert_eq!(format_relative_age(now - 3 * 86_400_000, now), "3d");
    }

    #[test]
    fn active_row_tint_lifts_dark_accent_luminance() {
        let accent: gpui::Hsla = gpui::rgb(0x3B82F6).into();
        let fg: gpui::Hsla = gpui::rgb(0xF8FAFC).into();
        let lifted = active_row_tint(accent, fg);
        assert!(lifted.l > accent.l);
    }

    #[test]
    fn working_matrix_cells_chases_clockwise_around_six_dot_perimeter() {
        let f0 = working_matrix_cells(0);
        let f1 = working_matrix_cells(WORKING_SPINNER_STEP_MS);
        let coords_f1: Vec<(u8, u8)> = f1.iter().map(|&(c, r, _)| (c, r)).collect();
        assert_eq!(coords_f1, vec![(1, 0), (1, 1), (1, 2), (0, 2)]);
        assert_eq!(working_matrix_cells(WORKING_SPINNER_STEP_MS * 6), f0);
        for pair in f1.windows(2) {
            assert!(pair[1].2 > pair[0].2);
        }
    }

    #[test]
    fn build_recent_task_groups_groups_sorts_dedups_disambiguates_and_caps() {
        use crate::core::cli_agent::CLIAgent;

        let dir_alpha = PathBuf::from("/work/team-a/app");
        let dir_beta = PathBuf::from("/work/team-b/app");
        let mut sessions = vec![
            PastSession {
                agent: CLIAgent::Claude,
                id: "no-cwd".into(),
                cwd: None,
                title: "Ignored".into(),
                branch: None,
                updated: 99_999,
            },
            PastSession {
                agent: CLIAgent::Codex,
                id: "hidden-id".into(),
                cwd: Some(dir_alpha.clone()),
                title: "Hidden".into(),
                branch: None,
                updated: 5_000,
            },
            PastSession {
                agent: CLIAgent::Codex,
                id: "active-id".into(),
                cwd: Some(dir_alpha.clone()),
                title: "Currently open".into(),
                branch: None,
                updated: 5_000,
            },
            PastSession {
                agent: CLIAgent::Antigravity,
                id: "beta-1".into(),
                cwd: Some(dir_beta.clone()),
                title: "Beta oldest kept".into(),
                branch: None,
                updated: 2_000,
            },
        ];
        for i in 0..12u64 {
            sessions.push(PastSession {
                agent: CLIAgent::Codex,
                id: format!("alpha-{i}"),
                cwd: Some(dir_alpha.clone()),
                title: format!("Alpha {i}"),
                branch: None,
                updated: 1_000 + i,
            });
        }
        // Duplicate `(agent, id)` should only appear once.
        sessions.push(PastSession {
            agent: CLIAgent::Codex,
            id: "alpha-11".into(),
            cwd: Some(dir_alpha.clone()),
            title: "Alpha 11 dup".into(),
            branch: None,
            updated: 1_011,
        });

        let active: HashSet<String> = [session_key(CLIAgent::Codex, "active-id")].into();
        let hidden: std::collections::BTreeSet<String> =
            [session_key(CLIAgent::Codex, "hidden-id")].into();

        let groups = build_recent_task_groups(&sessions, &active, &hidden, "");
        assert_eq!(groups.len(), 2);
        // `dir_beta` has updated=2000 > `dir_alpha` max updated=1011.
        assert_eq!(groups[0].dir, dir_beta);
        assert_eq!(groups[1].dir, dir_alpha);
        assert_ne!(
            groups[0].label, groups[1].label,
            "duplicate basenames should be disambiguated"
        );
        assert_eq!(groups[1].sessions.len(), RECENT_TASKS_PER_PROJECT);
        assert_eq!(groups[1].sessions[0].id, "alpha-11");
        assert_eq!(groups[1].sessions[9].id, "alpha-2");
    }

    #[test]
    fn build_recent_task_groups_filters_by_project_or_session_or_agent() {
        use crate::core::cli_agent::CLIAgent;

        let dir_tty = PathBuf::from("/work/tty7");
        let dir_kero = PathBuf::from("/work/kero");
        let sessions = vec![
            PastSession {
                agent: CLIAgent::Codex,
                id: "t1".into(),
                cwd: Some(dir_tty.clone()),
                title: "Fix sidebar gap".into(),
                branch: None,
                updated: 300,
            },
            PastSession {
                agent: CLIAgent::Claude,
                id: "t2".into(),
                cwd: Some(dir_tty.clone()),
                title: "Refactor parser".into(),
                branch: None,
                updated: 200,
            },
            PastSession {
                agent: CLIAgent::Antigravity,
                id: "k1".into(),
                cwd: Some(dir_kero.clone()),
                title: "Fix keybinding".into(),
                branch: None,
                updated: 100,
            },
        ];

        let empty_active = HashSet::new();
        let empty_hidden = std::collections::BTreeSet::new();
        // Project name match keeps every session under that directory.
        let by_proj = build_recent_task_groups(&sessions, &empty_active, &empty_hidden, "tty7");
        assert_eq!(by_proj.len(), 1);
        assert_eq!(by_proj[0].sessions.len(), 2);

        // Session title match selects across directories.
        let by_title = build_recent_task_groups(&sessions, &empty_active, &empty_hidden, "fix");
        assert_eq!(by_title.len(), 2);
        assert_eq!(by_title[0].sessions.len(), 1);
        assert_eq!(by_title[0].sessions[0].id, "t1");
        assert_eq!(by_title[1].sessions[0].id, "k1");

        // Agent name match filters accordingly.
        let by_agent =
            build_recent_task_groups(&sessions, &empty_active, &empty_hidden, "antigravity");
        assert_eq!(by_agent.len(), 1);
        assert_eq!(by_agent[0].dir, dir_kero);

        assert!(
            build_recent_task_groups(&sessions, &empty_active, &empty_hidden, "no-match")
                .is_empty()
        );
    }
}
