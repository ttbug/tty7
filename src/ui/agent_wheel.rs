//! Radial 6-slot Agent Wheel launcher opened from sidebar group target buttons.

use std::f32::consts::{FRAC_PI_2, TAU};
use std::path::Path;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, BorderStyle, Bounds, BoxShadow, Context, Corners,
    Edges, Hsla, Pixels, SharedString, Size, Window, canvas, div, ease_out_quint, point,
    prelude::*, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::core::cli_agent::CLIAgent;
use crate::core::config::Config;
use crate::core::group_key::{AutoKey, GroupKey};
use crate::ui::app::Tty7App;

const WHEEL_SIZE: f32 = 224.;
const WHEEL_RADIUS: f32 = WHEEL_SIZE * 0.5;
const TRACK_OUTER_RADIUS: f32 = 103.;
const ORBIT_RADIUS: f32 = 76.;
const NODE_DIAMETER: f32 = 38.;
const NODE_RADIUS: f32 = NODE_DIAMETER * 0.5;
const TRACK_INNER_RADIUS: f32 = 49.;
const HUB_DIAMETER: f32 = 86.;
const HUB_RADIUS: f32 = HUB_DIAMETER * 0.5;
const VIEWPORT_MARGIN: f32 = 12.;
const LEAVE_MARGIN: f32 = 14.;
const ANCHOR_EXIT_RADIUS: f32 = 24.;
const AUTO_CLOSE_DELAY: Duration = Duration::from_millis(120);
const OPEN_ANIM_MS: u64 = 180;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentWheelTarget {
    Agent(CLIAgent),
    Shell,
}

pub(crate) const WHEEL_ITEMS: [AgentWheelTarget; 6] = [
    AgentWheelTarget::Agent(CLIAgent::Antigravity),
    AgentWheelTarget::Agent(CLIAgent::Codex),
    AgentWheelTarget::Agent(CLIAgent::Claude),
    AgentWheelTarget::Agent(CLIAgent::Kimi),
    AgentWheelTarget::Agent(CLIAgent::Pi),
    AgentWheelTarget::Shell,
];

pub(crate) struct AgentWheelState {
    pub(crate) group_key: GroupKey,
    pub(crate) group_name: String,
    pub(crate) anchor: gpui::Point<Pixels>,
    pub(crate) selected: usize,
    pub(crate) generation: u64,
    pub(crate) focus_handle: gpui::FocusHandle,
    pub(crate) pointer_seen_inside: bool,
    pub(crate) leaving: bool,
    pub(crate) leave_seq: u64,
}

#[derive(Clone, Copy, Debug)]
struct WheelPalette {
    dark: bool,
    outer_fill: Hsla,
    outer_border: Hsla,
    bevel_highlight: Hsla,
    track_fill: Hsla,
    track_outer_border: Hsla,
    track_inner_border: Hsla,
    hub_fill: Hsla,
    hub_border: Hsla,
    hub_inner_ring: Hsla,
    node_fill: Hsla,
    node_border: Hsla,
    scrim: Hsla,
}

impl WheelPalette {
    fn from_colors(
        bg: Hsla,
        popover: Hsla,
        secondary: Hsla,
        fg: Hsla,
        border: Hsla,
        scrim_ink: Hsla,
    ) -> Self {
        let bg = bg.alpha(1.0);
        let popover = popover.alpha(1.0);
        let secondary = secondary.alpha(1.0);
        let fg = fg.alpha(1.0);
        let border = border.alpha(1.0);
        let scrim_ink = scrim_ink.alpha(1.0);
        let dark = bg.l < 0.5;

        if dark {
            Self {
                dark,
                outer_fill: popover.blend(fg.opacity(0.015)),
                outer_border: border.opacity(0.85),
                bevel_highlight: fg.opacity(0.06),
                track_fill: bg.blend(gpui::black().opacity(0.24)),
                track_outer_border: gpui::black().opacity(0.32),
                track_inner_border: fg.opacity(0.06),
                hub_fill: popover.blend(fg.opacity(0.055)),
                hub_border: border.opacity(0.80),
                hub_inner_ring: fg.opacity(0.05),
                node_fill: popover.blend(fg.opacity(0.045)),
                node_border: border.opacity(0.65),
                scrim: scrim_ink.opacity(0.20),
            }
        } else {
            Self {
                dark,
                outer_fill: popover.blend(fg.opacity(0.025)),
                outer_border: border.opacity(0.85),
                bevel_highlight: gpui::white().opacity(0.65),
                track_fill: secondary.blend(fg.opacity(0.03)),
                track_outer_border: border.opacity(0.55),
                track_inner_border: border.opacity(0.35),
                hub_fill: popover.blend(gpui::white().opacity(0.85)),
                hub_border: border.opacity(0.78),
                hub_inner_ring: border.opacity(0.26),
                node_fill: popover.blend(gpui::white().opacity(0.82)),
                node_border: border.opacity(0.68),
                scrim: scrim_ink.opacity(0.08),
            }
        }
    }
}

fn wheel_accent_color(target: AgentWheelTarget, theme_accent: Hsla, dark: bool) -> Hsla {
    match target {
        AgentWheelTarget::Shell => theme_accent.alpha(1.0),
        AgentWheelTarget::Agent(_) => {
            let mut color: Hsla = gpui::rgb(item_glow_rgb(target)).into();
            if !dark && color.l > 0.48 {
                color.l = (color.l * 0.80).clamp(0.32, 0.46);
            }
            color
        }
    }
}

fn drop_shadow(color: Hsla, y: f32, blur: f32, spread: f32) -> BoxShadow {
    BoxShadow {
        color,
        offset: point(px(0.), px(y)),
        blur_radius: px(blur),
        spread_radius: px(spread),
        inset: false,
    }
}

fn ring_shadow(color: Hsla, width: f32) -> BoxShadow {
    BoxShadow {
        color,
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(width),
        inset: false,
    }
}

pub(crate) fn item_glow_rgb(target: AgentWheelTarget) -> u32 {
    match target {
        AgentWheelTarget::Agent(CLIAgent::Antigravity) => 0x38BDF8,
        AgentWheelTarget::Agent(CLIAgent::Codex) => 0x34D399,
        AgentWheelTarget::Agent(CLIAgent::Claude) => 0xD97757,
        AgentWheelTarget::Agent(CLIAgent::Kimi) => 0x027AFF,
        AgentWheelTarget::Agent(CLIAgent::Pi) => 0xF59E0B,
        AgentWheelTarget::Agent(_) => 0x38BDF8,
        AgentWheelTarget::Shell => 0xCBD5E1,
    }
}

pub(crate) fn item_label(target: AgentWheelTarget) -> &'static str {
    match target {
        AgentWheelTarget::Agent(agent) => agent.display_name(),
        AgentWheelTarget::Shell => "Shell",
    }
}

pub(crate) fn clamp_wheel_center(
    anchor: gpui::Point<Pixels>,
    viewport: Size<Pixels>,
) -> gpui::Point<Pixels> {
    let min_pos = WHEEL_RADIUS + VIEWPORT_MARGIN;
    let max_x = (viewport.width.as_f32() - min_pos).max(min_pos);
    let max_y = (viewport.height.as_f32() - min_pos).max(min_pos);
    let cx = (anchor.x.as_f32() + 60.).clamp(min_pos, max_x);
    let cy = (anchor.y.as_f32() + 14.).clamp(min_pos, max_y);
    gpui::point(px(cx), px(cy))
}

pub(crate) fn point_within_wheel(pos: gpui::Point<Pixels>, center: gpui::Point<Pixels>) -> bool {
    let dx = pos.x.as_f32() - center.x.as_f32();
    let dy = pos.y.as_f32() - center.y.as_f32();
    let r = WHEEL_RADIUS + LEAVE_MARGIN;
    dx * dx + dy * dy <= r * r
}

fn slot_angle(idx: usize) -> f32 {
    -FRAC_PI_2 + (idx as f32) * (TAU / WHEEL_ITEMS.len() as f32)
}

fn circle_bounds(center: gpui::Point<Pixels>, radius: f32) -> Bounds<Pixels> {
    Bounds::new(
        gpui::point(center.x - px(radius), center.y - px(radius)),
        gpui::size(px(radius * 2.), px(radius * 2.)),
    )
}

fn paint_circle_fill(window: &mut Window, center: gpui::Point<Pixels>, radius: f32, color: Hsla) {
    if radius <= 0. {
        return;
    }
    window.paint_quad(
        gpui::fill(circle_bounds(center, radius), color)
            .corner_radii(gpui::Corners::all(px(radius))),
    );
}

fn paint_circle_stroke(
    window: &mut Window,
    center: gpui::Point<Pixels>,
    radius: f32,
    width: f32,
    color: Hsla,
) {
    if radius <= 0.5 || width <= 0. || color.a <= 0.001 {
        return;
    }
    window.paint_quad(gpui::quad(
        circle_bounds(center, radius),
        Corners::all(px(radius)),
        gpui::transparent_black(),
        Edges::all(px(width)),
        color,
        BorderStyle::Solid,
    ));
}

fn paint_arc_stroke(
    window: &mut Window,
    center: gpui::Point<Pixels>,
    radius: f32,
    start_rad: f32,
    end_rad: f32,
    width: f32,
    color: Hsla,
    segments: usize,
) {
    if radius <= 0. || segments == 0 {
        return;
    }
    let mut path = gpui::PathBuilder::stroke(px(width));
    for step in 0..=segments {
        let t = step as f32 / segments as f32;
        let angle = start_rad + (end_rad - start_rad) * t;
        let pt = gpui::point(
            center.x + px(radius * angle.cos()),
            center.y + px(radius * angle.sin()),
        );
        if step == 0 {
            path.move_to(pt);
        } else {
            path.line_to(pt);
        }
    }
    if let Ok(built) = path.build() {
        window.paint_path(built, color);
    }
}

fn paint_dashed_circle(
    window: &mut Window,
    center: gpui::Point<Pixels>,
    radius: f32,
    dashes: usize,
    fill_ratio: f32,
    width: f32,
    color: Hsla,
) {
    let step = TAU / dashes as f32;
    let arc_span = step * fill_ratio;
    for i in 0..dashes {
        let a0 = -FRAC_PI_2 + i as f32 * step;
        paint_arc_stroke(window, center, radius, a0, a0 + arc_span, width, color, 2);
    }
}

fn render_wheel_icon(
    target: AgentWheelTarget,
    selected: bool,
    glow: Hsla,
    fg: Hsla,
    muted: Hsla,
) -> AnyElement {
    match target {
        AgentWheelTarget::Agent(agent) => {
            if let Some(path) = agent.colour_icon_path() {
                gpui::img(path)
                    .flex_shrink_0()
                    .size(px(17.))
                    .into_any_element()
            } else {
                let tint = if selected {
                    glow.blend(fg.opacity(0.45))
                } else if agent.accent_rgb() == 0x000000 {
                    fg.opacity(0.92)
                } else {
                    gpui::rgb(agent.accent_rgb()).into()
                };
                gpui::svg()
                    .path(agent.icon_path())
                    .flex_shrink_0()
                    .size(px(17.))
                    .text_color(tint)
                    .into_any_element()
            }
        }
        AgentWheelTarget::Shell => gpui::svg()
            .path("icons/terminal.svg")
            .flex_shrink_0()
            .size(px(16.))
            .text_color(if selected { fg } else { muted })
            .into_any_element(),
    }
}

impl Tty7App {
    pub(crate) fn open_agent_wheel(
        &mut self,
        group_key: GroupKey,
        group_name: String,
        anchor: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_wheel_gen = self.agent_wheel_gen.wrapping_add(1);
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let center = clamp_wheel_center(anchor, window.viewport_size());
        self.agent_wheel = Some(AgentWheelState {
            group_key,
            group_name,
            anchor,
            selected: 0,
            generation: self.agent_wheel_gen,
            focus_handle,
            pointer_seen_inside: point_within_wheel(anchor, center),
            leaving: false,
            leave_seq: 0,
        });
        cx.notify();
    }

    pub(crate) fn close_agent_wheel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent_wheel.take().is_some() {
            self.focus_active(window, cx);
            cx.notify();
        }
    }

    pub(crate) fn handle_agent_wheel_pointer_move(
        &mut self,
        pos: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.agent_wheel.as_mut() else {
            return;
        };
        let center = clamp_wheel_center(state.anchor, window.viewport_size());
        if point_within_wheel(pos, center) {
            state.pointer_seen_inside = true;
            if state.leaving {
                state.leaving = false;
                state.leave_seq = state.leave_seq.wrapping_add(1);
            }
            return;
        }
        let dx = pos.x.as_f32() - state.anchor.x.as_f32();
        let dy = pos.y.as_f32() - state.anchor.y.as_f32();
        let moved_far_from_anchor = dx * dx + dy * dy > ANCHOR_EXIT_RADIUS * ANCHOR_EXIT_RADIUS;
        if (state.pointer_seen_inside || moved_far_from_anchor) && !state.leaving {
            self.schedule_agent_wheel_auto_close(window, cx);
        }
    }

    fn schedule_agent_wheel_auto_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.agent_wheel.as_mut() else {
            return;
        };
        if state.leaving {
            return;
        }
        state.leaving = true;
        state.leave_seq = state.leave_seq.wrapping_add(1);
        let generation = state.generation;
        let seq = state.leave_seq;

        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(AUTO_CLOSE_DELAY).await;
            let _ =
                this.update_in(cx, |app, window, cx| {
                    if app.agent_wheel.as_ref().is_some_and(|w| {
                        w.generation == generation && w.leaving && w.leave_seq == seq
                    }) {
                        app.close_agent_wheel(window, cx);
                    }
                });
        })
        .detach();
    }

    pub(crate) fn select_agent_wheel_index(&mut self, index: usize, cx: &mut Context<Self>) {
        let clamped = index.min(WHEEL_ITEMS.len() - 1);
        if let Some(state) = self.agent_wheel.as_mut()
            && state.selected != clamped
        {
            state.selected = clamped;
            cx.notify();
        }
    }

    pub(crate) fn launch_agent_wheel_item(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.agent_wheel.take() else {
            return;
        };
        let target = WHEEL_ITEMS[index.min(WHEEL_ITEMS.len() - 1)];
        match target {
            AgentWheelTarget::Shell => {
                self.new_tab_in_group(state.group_key, window, cx);
            }
            AgentWheelTarget::Agent(agent) => {
                let command = agent.launch_command(&cx.global::<Config>().agent_launch);
                if let GroupKey::Auto(AutoKey::SshHost(host)) = &state.group_key {
                    if self.new_tab_on_sidebar_host(host, window, cx).is_some() {
                        self.run_sidebar_ssh_agent(host.clone(), command, cx);
                        self.record_wheel_agent_launch(agent, cx);
                    }
                    cx.notify();
                    return;
                }
                let folder = match &state.group_key {
                    GroupKey::Pinned(id) => self
                        .sidebar_groups
                        .get(*id)
                        .and_then(|g| g.folder_path().map(Path::to_path_buf)),
                    GroupKey::Auto(AutoKey::Repo(root)) => Some(root.clone()),
                    GroupKey::Auto(AutoKey::SshHost(_)) => None,
                };
                let has_folder = folder.is_some();
                if let Some(slot) = self.new_tab_slot(folder, None, window, cx) {
                    self.seat_tab_in_group(self.active, state.group_key, has_folder, cx);
                    crate::ui::agent_launch::run_when_ready(&slot, command, cx);
                    self.record_wheel_agent_launch(agent, cx);
                }
            }
        }
        cx.notify();
    }

    fn record_wheel_agent_launch(&mut self, agent: CLIAgent, cx: &mut Context<Self>) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        self.update_config(cx, |cfg| {
            cfg.agent_frecency
                .entry(agent.slug().to_string())
                .or_default()
                .last_used = now;
        });
    }

    /// Follow the new tab even when its workspace pane is still connecting.
    /// A local or authentication prompt must never receive the agent command.
    pub(crate) fn run_sidebar_ssh_agent(
        &self,
        host: String,
        command: String,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self.tabs[self.active].tree_id.get();
        cx.spawn(async move |app, cx| {
            let mut prompt_deadline = None;
            loop {
                let waiting = app.read_with(cx, |app, cx| {
                    use crate::daemon::protocol::{RemoteKind, SshPhase};
                    let tab = app.tabs.iter().find(|tab| tab.tree_id.get() == tab_id)?;
                    let slot = tab.pane.first_leaf()?;
                    let Some(view) = slot.terminal() else {
                        return Some(true);
                    };
                    let view = view.read(cx);
                    if view.terminal.exited
                        || matches!(view.ssh_phase(), Some(SshPhase::Failed { .. }))
                    {
                        return None;
                    }
                    let ready = view.remote_context().is_some_and(|r| {
                        r.target == host
                            && match r.kind {
                                RemoteKind::NativeSsh => {
                                    view.ssh_phase() == Some(SshPhase::Connected)
                                }
                                // Foreground `ssh` is visible even while it
                                // asks for a password. Only the far shell's
                                // prompt proves that authentication finished.
                                RemoteKind::Ssh => view.terminal.at_prompt(),
                                _ => false,
                            }
                    });
                    if !ready {
                        prompt_deadline = None;
                        return Some(true);
                    }
                    let deadline = prompt_deadline
                        .get_or_insert_with(|| std::time::Instant::now() + Duration::from_secs(3));
                    if view.terminal.at_prompt() || std::time::Instant::now() >= *deadline {
                        view.run_command_line(&command);
                        return None;
                    }
                    Some(true)
                });
                if !matches!(waiting, Ok(Some(true))) {
                    return;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
            }
        })
        .detach();
    }

    pub(crate) fn render_agent_wheel_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = self.agent_wheel.as_ref()?;
        let center = clamp_wheel_center(state.anchor, window.viewport_size());
        let selected_idx = state.selected.min(WHEEL_ITEMS.len() - 1);
        let active_target = WHEEL_ITEMS[selected_idx];
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let theme_ring = cx.theme().ring;
        let scrim_ink = cx
            .try_global::<crate::ui::presets::Surfaces>()
            .map(|s| Hsla::from(gpui::rgb(s.scrim.ink)))
            .unwrap_or_else(gpui::black);
        let palette = WheelPalette::from_colors(
            cx.theme().background,
            cx.theme().popover,
            cx.theme().secondary,
            fg,
            cx.theme().border,
            scrim_ink,
        );
        let active_accent = wheel_accent_color(active_target, theme_ring, palette.dark);

        let generation = state.generation;
        let group_name = state.group_name.clone();
        let active_label = item_label(active_target);
        let focus_handle = state.focus_handle.clone();

        let wheel_canvas = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                if bounds.size.width <= px(0.) {
                    return;
                }
                let scale = (bounds.size.width.as_f32() / WHEEL_SIZE).clamp(0.5, 1.2);
                let c = bounds.center();
                let sel_angle = slot_angle(selected_idx);
                let sel_pos = gpui::point(
                    c.x + px(ORBIT_RADIUS * scale * sel_angle.cos()),
                    c.y + px(ORBIT_RADIUS * scale * sel_angle.sin()),
                );

                // 1. Outer floating bezel disc and crisp bevel rim.
                paint_circle_fill(
                    window,
                    c,
                    WHEEL_RADIUS * scale,
                    palette.outer_fill.opacity(0.98),
                );
                paint_circle_stroke(window, c, WHEEL_RADIUS * scale, 1.0, palette.outer_border);
                paint_circle_stroke(
                    window,
                    c,
                    (WHEEL_RADIUS - 1.25) * scale,
                    0.75,
                    palette.bevel_highlight,
                );

                // 2. Recessed orbital track channel.
                paint_circle_fill(
                    window,
                    c,
                    TRACK_OUTER_RADIUS * scale,
                    palette.track_fill.opacity(0.98),
                );
                paint_circle_stroke(
                    window,
                    c,
                    TRACK_OUTER_RADIUS * scale,
                    1.0,
                    palette.track_outer_border,
                );
                paint_dashed_circle(
                    window,
                    c,
                    ORBIT_RADIUS * scale,
                    36,
                    0.50,
                    1.0,
                    muted.opacity(if palette.dark { 0.20 } else { 0.24 }),
                );

                // Soft localized halo beneath the selected slot.
                let halo_shadow = BoxShadow {
                    color: active_accent.opacity(if palette.dark { 0.24 } else { 0.14 }),
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(14. * scale),
                    spread_radius: px(0.),
                    inset: false,
                };
                window.paint_drop_shadows(
                    circle_bounds(sel_pos, 18. * scale),
                    Corners::all(px(18. * scale)),
                    std::slice::from_ref(&halo_shadow),
                );

                // Unselected Shell slot dashed ring.
                if selected_idx != WHEEL_ITEMS.len() - 1 {
                    let shell_angle = slot_angle(WHEEL_ITEMS.len() - 1);
                    let shell_pos = gpui::point(
                        c.x + px(ORBIT_RADIUS * scale * shell_angle.cos()),
                        c.y + px(ORBIT_RADIUS * scale * shell_angle.sin()),
                    );
                    paint_dashed_circle(
                        window,
                        shell_pos,
                        NODE_RADIUS * scale,
                        16,
                        0.54,
                        1.1,
                        muted.opacity(0.45),
                    );
                }

                // Subtle selected node outer focus ring and orbital side ticks.
                paint_circle_stroke(
                    window,
                    sel_pos,
                    (NODE_RADIUS + 3.5) * scale,
                    1.0,
                    active_accent.opacity(if palette.dark { 0.42 } else { 0.34 }),
                );
                let tick_span = 0.20_f32;
                let gap_span = 0.16_f32;
                paint_arc_stroke(
                    window,
                    c,
                    ORBIT_RADIUS * scale,
                    sel_angle - tick_span - gap_span,
                    sel_angle - gap_span,
                    1.6,
                    active_accent.opacity(0.75),
                    8,
                );
                paint_arc_stroke(
                    window,
                    c,
                    ORBIT_RADIUS * scale,
                    sel_angle + gap_span,
                    sel_angle + tick_span + gap_span,
                    1.6,
                    active_accent.opacity(0.75),
                    8,
                );

                // Radial spoke connecting hub rim and selected node inner edge.
                let spoke_start = gpui::point(
                    c.x + px(HUB_RADIUS * scale * sel_angle.cos()),
                    c.y + px(HUB_RADIUS * scale * sel_angle.sin()),
                );
                let spoke_end = gpui::point(
                    c.x + px((ORBIT_RADIUS - NODE_RADIUS) * scale * sel_angle.cos()),
                    c.y + px((ORBIT_RADIUS - NODE_RADIUS) * scale * sel_angle.sin()),
                );
                let mut spoke = gpui::PathBuilder::stroke(px(1.6));
                spoke.move_to(spoke_start);
                spoke.line_to(spoke_end);
                if let Ok(built) = spoke.build() {
                    window.paint_path(built, active_accent.opacity(0.78));
                }

                // 3. Inner moat step and elevated center hub.
                paint_circle_stroke(
                    window,
                    c,
                    TRACK_INNER_RADIUS * scale,
                    0.8,
                    palette.track_inner_border,
                );
                let hub_shadow = drop_shadow(
                    gpui::black().opacity(if palette.dark { 0.44 } else { 0.16 }),
                    2. * scale,
                    10. * scale,
                    0.,
                );
                window.paint_drop_shadows(
                    circle_bounds(c, HUB_RADIUS * scale),
                    Corners::all(px(HUB_RADIUS * scale)),
                    std::slice::from_ref(&hub_shadow),
                );
                paint_circle_fill(
                    window,
                    c,
                    HUB_RADIUS * scale,
                    palette.hub_fill.opacity(0.99),
                );
                paint_circle_stroke(window, c, HUB_RADIUS * scale, 1.0, palette.hub_border);
                paint_circle_stroke(
                    window,
                    c,
                    (HUB_RADIUS - 3.0) * scale,
                    0.75,
                    palette.hub_inner_ring,
                );
                paint_arc_stroke(
                    window,
                    c,
                    HUB_RADIUS * scale,
                    sel_angle - 0.38,
                    sel_angle + 0.38,
                    2.4,
                    active_accent.opacity(0.90),
                    14,
                );
            },
        )
        .absolute()
        .inset_0();

        let hub_overlay = div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .id("agent-wheel-hub")
                    .debug_selector(|| "agent-wheel-hub".into())
                    .max_w(px(HUB_DIAMETER - 14.))
                    .items_center()
                    .justify_center()
                    .gap(px(3.))
                    .child(
                        div()
                            .max_w(px(HUB_DIAMETER - 16.))
                            .truncate()
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(fg)
                            .child(group_name),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_center()
                            .gap(px(4.))
                            .child(div().size(px(5.)).rounded_full().bg(active_accent))
                            .child(
                                div()
                                    .max_w(px(HUB_DIAMETER - 24.))
                                    .truncate()
                                    .text_size(px(10.5))
                                    .text_color(fg.opacity(0.84))
                                    .child(active_label),
                            ),
                    ),
            );

        let nodes = WHEEL_ITEMS.iter().enumerate().map(|(idx, &target)| {
            let selected = idx == selected_idx;
            let item_accent = wheel_accent_color(target, theme_ring, palette.dark);
            let angle = slot_angle(idx);
            let is_shell = matches!(target, AgentWheelTarget::Shell);

            div()
                .id(("agent-wheel-node", idx))
                .debug_selector(move || format!("agent-wheel-node-{idx}"))
                .absolute()
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .bg(if selected {
                    palette
                        .node_fill
                        .blend(item_accent.opacity(if palette.dark { 0.20 } else { 0.14 }))
                } else if is_shell {
                    palette.node_fill.opacity(0.75)
                } else {
                    palette.node_fill
                })
                .when(!is_shell || selected, |el| {
                    el.border_1()
                        .border_color(if selected {
                            item_accent.opacity(if palette.dark { 0.85 } else { 0.78 })
                        } else {
                            palette.node_border
                        })
                        .shadow(if selected {
                            vec![drop_shadow(
                                gpui::black().opacity(if palette.dark { 0.36 } else { 0.12 }),
                                2.,
                                6.,
                                0.,
                            )]
                        } else {
                            vec![drop_shadow(
                                gpui::black().opacity(if palette.dark { 0.26 } else { 0.08 }),
                                1.,
                                3.,
                                0.,
                            )]
                        })
                })
                .on_hover(cx.listener(move |this, over: &bool, _window, cx| {
                    if *over {
                        this.select_agent_wheel_index(idx, cx);
                    }
                }))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.launch_agent_wheel_item(idx, window, cx);
                }))
                .child(render_wheel_icon(target, selected, item_accent, fg, muted))
                .with_animation(
                    (
                        SharedString::from(format!("agent-wheel-node-{generation}")),
                        idx,
                    ),
                    Animation::new(Duration::from_millis(OPEN_ANIM_MS))
                        .with_easing(ease_out_quint()),
                    move |el, delta| {
                        let s = 0.86 + 0.14 * delta;
                        let half_wheel = WHEEL_SIZE * s * 0.5;
                        let node_d = NODE_DIAMETER * s;
                        let orbit = ORBIT_RADIUS * s;
                        let left = half_wheel + orbit * angle.cos() - node_d * 0.5;
                        let top = half_wheel + orbit * angle.sin() - node_d * 0.5;
                        el.left(px(left))
                            .top(px(top))
                            .size(px(node_d))
                            .opacity(0.2 + 0.8 * delta)
                    },
                )
        });

        let wheel = div()
            .id("agent-wheel-disc")
            .absolute()
            .rounded_full()
            .shadow(if palette.dark {
                vec![
                    ring_shadow(fg.opacity(0.06), 0.5),
                    drop_shadow(gpui::black().opacity(0.50), 10., 28., -4.),
                ]
            } else {
                vec![
                    ring_shadow(gpui::black().opacity(0.08), 0.5),
                    drop_shadow(gpui::black().opacity(0.18), 8., 24., -4.),
                ]
            })
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(wheel_canvas)
            .child(hub_overlay)
            .children(nodes)
            .with_animation(
                SharedString::from(format!("agent-wheel-open-{generation}")),
                Animation::new(Duration::from_millis(OPEN_ANIM_MS)).with_easing(ease_out_quint()),
                move |el, delta| {
                    let s = 0.86 + 0.14 * delta;
                    let w = WHEEL_SIZE * s;
                    el.left(px(center.x.as_f32() - w * 0.5))
                        .top(px(center.y.as_f32() - w * 0.5))
                        .size(px(w))
                        .opacity(0.2 + 0.8 * delta)
                },
            );

        Some(
            div()
                .id("agent-wheel-overlay")
                .debug_selector(|| "agent-wheel-overlay".into())
                .track_focus(&focus_handle)
                .absolute()
                .inset_0()
                .bg(palette.scrim)
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.close_agent_wheel(window, cx);
                    }),
                )
                .on_mouse_move(cx.listener(|this, ev: &gpui::MouseMoveEvent, window, cx| {
                    this.handle_agent_wheel_pointer_move(ev.position, window, cx);
                }))
                .on_hover(cx.listener(|this, over: &bool, window, cx| {
                    if !*over {
                        this.schedule_agent_wheel_auto_close(window, cx);
                    }
                }))
                .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                    let len = WHEEL_ITEMS.len();
                    match ev.keystroke.key.as_str() {
                        "escape" => {
                            cx.stop_propagation();
                            this.close_agent_wheel(window, cx);
                        }
                        "enter" | "space" => {
                            cx.stop_propagation();
                            if let Some(idx) = this.agent_wheel.as_ref().map(|w| w.selected) {
                                this.launch_agent_wheel_item(idx, window, cx);
                            }
                        }
                        "right" | "down" => {
                            cx.stop_propagation();
                            if let Some(cur) = this.agent_wheel.as_ref().map(|w| w.selected) {
                                this.select_agent_wheel_index((cur + 1) % len, cx);
                            }
                        }
                        "left" | "up" => {
                            cx.stop_propagation();
                            if let Some(cur) = this.agent_wheel.as_ref().map(|w| w.selected) {
                                this.select_agent_wheel_index((cur + len - 1) % len, cx);
                            }
                        }
                        "tab" => {
                            cx.stop_propagation();
                            if let Some(cur) = this.agent_wheel.as_ref().map(|w| w.selected) {
                                let next = if ev.keystroke.modifiers.shift {
                                    (cur + len - 1) % len
                                } else {
                                    (cur + 1) % len
                                };
                                this.select_agent_wheel_index(next, cx);
                            }
                        }
                        _ => {}
                    }
                }))
                .child(wheel)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn wheel_contains_exact_six_targets_with_distinct_glow_colors() {
        let labels: Vec<&str> = WHEEL_ITEMS.iter().map(|t| item_label(*t)).collect();
        assert_eq!(
            labels,
            vec![
                "Antigravity",
                "Codex",
                "Claude Code",
                "Kimi Code",
                "Pi",
                "Shell"
            ]
        );
        let glows: HashSet<u32> = WHEEL_ITEMS.iter().map(|t| item_glow_rgb(*t)).collect();
        assert_eq!(glows.len(), 6);
    }

    #[test]
    fn clamp_wheel_center_keeps_wheel_inside_viewport() {
        let viewport = gpui::size(px(1200.), px(800.));
        let min_c = WHEEL_RADIUS + VIEWPORT_MARGIN;

        let top_left = clamp_wheel_center(gpui::point(px(0.), px(0.)), viewport);
        assert!(top_left.x.as_f32() >= min_c);
        assert!(top_left.y.as_f32() >= min_c);

        let bottom_right = clamp_wheel_center(gpui::point(px(1190.), px(795.)), viewport);
        assert!(bottom_right.x.as_f32() <= 1200. - min_c);
        assert!(bottom_right.y.as_f32() <= 800. - min_c);
    }

    #[test]
    fn point_within_wheel_respects_circular_boundary_and_margin() {
        let center = gpui::point(px(300.), px(300.));
        assert!(point_within_wheel(center, center));
        assert!(point_within_wheel(
            gpui::point(px(300. + WHEEL_RADIUS + LEAVE_MARGIN - 1.), px(300.)),
            center
        ));
        assert!(!point_within_wheel(
            gpui::point(px(300. + WHEEL_RADIUS + LEAVE_MARGIN + 2.), px(300.)),
            center
        ));
        assert!(!point_within_wheel(
            gpui::point(px(300. + WHEEL_RADIUS), px(300. + WHEEL_RADIUS)),
            center
        ));
    }

    #[test]
    fn wheel_geometry_is_compact_and_layers_do_not_overlap() {
        assert!(WHEEL_SIZE <= 232.);
        assert!(HUB_RADIUS < TRACK_INNER_RADIUS);
        assert!(TRACK_INNER_RADIUS < ORBIT_RADIUS - NODE_RADIUS);
        assert!(ORBIT_RADIUS + NODE_RADIUS < TRACK_OUTER_RADIUS);
        assert!(TRACK_OUTER_RADIUS < WHEEL_RADIUS);
        assert!(ORBIT_RADIUS > NODE_DIAMETER);
    }

    #[test]
    fn wheel_palette_preserves_inner_outer_hierarchy_and_follows_theme() {
        let make_palette = |bg_hex: u32, fg_hex: u32, dark: bool, bg_alpha: f32| {
            let bg = Hsla::from(gpui::rgb(bg_hex)).alpha(bg_alpha);
            let fg: Hsla = gpui::rgb(fg_hex).into();
            let popover = if dark {
                bg.alpha(1.0).blend(fg.opacity(0.06))
            } else {
                bg.alpha(1.0)
            };
            let secondary = bg.alpha(1.0).blend(fg.opacity(0.09));
            let border = bg.alpha(1.0).blend(fg.opacity(0.16));
            let scrim_ink = gpui::black();
            WheelPalette::from_colors(bg, popover, secondary, fg, border, scrim_ink)
        };

        let dark_cases = [
            ("Dark", 0x18181a, 0xf4f4f5, 1.0),
            ("Gruvbox", 0x282828, 0xebdbb2, 1.0),
            ("Nord", 0x2e3440, 0xd8dee9, 0.8),
            ("PureBlack", 0x000000, 0xffffff, 1.0),
        ];
        let mut dark_palettes = Vec::new();
        for (name, bg, fg, alpha) in dark_cases {
            let p = make_palette(bg, fg, true, alpha);
            assert!(p.dark, "{name} should resolve as dark");
            assert!(
                p.hub_fill.l > p.outer_fill.l && p.outer_fill.l > p.track_fill.l,
                "{name}: expected hub ({}) > outer ({}) > track ({})",
                p.hub_fill.l,
                p.outer_fill.l,
                p.track_fill.l
            );
            assert!(
                p.node_fill.l > p.track_fill.l,
                "{name}: expected node ({}) > track ({})",
                p.node_fill.l,
                p.track_fill.l
            );
            assert!(
                (p.outer_fill.a - 1.0).abs() < 1e-4
                    && (p.track_fill.a - 1.0).abs() < 1e-4
                    && (p.hub_fill.a - 1.0).abs() < 1e-4,
                "{name}: translucent window background should normalize to opaque wheel surfaces"
            );
            dark_palettes.push(p);
        }

        // Different theme hues (Gruvbox vs Nord) must produce distinct surfaces.
        assert_ne!(dark_palettes[1].outer_fill, dark_palettes[2].outer_fill);
        assert_ne!(dark_palettes[1].track_fill, dark_palettes[2].track_fill);
        assert_ne!(dark_palettes[1].hub_fill, dark_palettes[2].hub_fill);

        let light_cases = [
            ("Light", 0xfcfcfb, 0x18181b, 1.0),
            ("RosePineDawn", 0xfaf4ed, 0x575279, 0.85),
            ("PureWhite", 0xffffff, 0x111111, 1.0),
        ];
        for (name, bg, fg, alpha) in light_cases {
            let p = make_palette(bg, fg, false, alpha);
            assert!(!p.dark, "{name} should resolve as light");
            assert!(
                p.hub_fill.l > p.outer_fill.l && p.outer_fill.l > p.track_fill.l,
                "{name}: expected hub ({}) > outer ({}) > track ({})",
                p.hub_fill.l,
                p.outer_fill.l,
                p.track_fill.l
            );
            assert!(
                p.node_fill.l > p.track_fill.l,
                "{name}: expected node ({}) > track ({})",
                p.node_fill.l,
                p.track_fill.l
            );
            assert!(
                (p.outer_fill.a - 1.0).abs() < 1e-4
                    && (p.track_fill.a - 1.0).abs() < 1e-4
                    && (p.hub_fill.a - 1.0).abs() < 1e-4,
                "{name}: translucent window background should normalize to opaque wheel surfaces"
            );
        }
    }

    #[test]
    fn wheel_accent_adapts_shell_to_theme_and_deepens_bright_hues_on_light() {
        let theme_ring: Hsla = gpui::rgb(0x2563EB).into();
        let shell_dark = wheel_accent_color(AgentWheelTarget::Shell, theme_ring.alpha(0.7), true);
        let shell_light = wheel_accent_color(AgentWheelTarget::Shell, theme_ring.alpha(0.7), false);
        assert_eq!(shell_dark, theme_ring.alpha(1.0));
        assert_eq!(shell_light, theme_ring.alpha(1.0));

        for target in WHEEL_ITEMS {
            if matches!(target, AgentWheelTarget::Agent(_)) {
                let c = wheel_accent_color(target, theme_ring, false);
                assert!(
                    c.l <= 0.48,
                    "light-theme accent for {:?} should stay <= 0.48, got {}",
                    target,
                    c.l
                );
            }
        }
    }
}
