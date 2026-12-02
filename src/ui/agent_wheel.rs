//! Radial 6-slot Agent Wheel launcher opened from sidebar group target buttons.

use std::f32::consts::{FRAC_PI_2, TAU};
use std::path::Path;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, Bounds, Context, Hsla, Pixels, SharedString, Size,
    Window, canvas, div, ease_out_quint, prelude::*, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::core::cli_agent::CLIAgent;
use crate::core::config::Config;
use crate::core::group_key::{AutoKey, GroupKey};
use crate::ui::app::Tty7App;

const WHEEL_SIZE: f32 = 280.;
const WHEEL_RADIUS: f32 = WHEEL_SIZE * 0.5;
const HUB_DIAMETER: f32 = 104.;
const HUB_RADIUS: f32 = HUB_DIAMETER * 0.5;
const ORBIT_RADIUS: f32 = 96.;
const NODE_DIAMETER: f32 = 46.;
const NODE_RADIUS: f32 = NODE_DIAMETER * 0.5;
const VIEWPORT_MARGIN: f32 = 12.;
const LEAVE_MARGIN: f32 = 16.;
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
    AgentWheelTarget::Agent(CLIAgent::OpenCode),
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

pub(crate) fn item_glow_rgb(target: AgentWheelTarget) -> u32 {
    match target {
        AgentWheelTarget::Agent(CLIAgent::Antigravity) => 0x38BDF8,
        AgentWheelTarget::Agent(CLIAgent::Codex) => 0x34D399,
        AgentWheelTarget::Agent(CLIAgent::Claude) => 0xD97757,
        AgentWheelTarget::Agent(CLIAgent::OpenCode) => 0x8B5CF6,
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
    let cx = (anchor.x.as_f32() + 76.).clamp(min_pos, max_x);
    let cy = (anchor.y.as_f32() + 18.).clamp(min_pos, max_y);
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
                    .size(px(20.))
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
                    .size(px(20.))
                    .text_color(tint)
                    .into_any_element()
            }
        }
        AgentWheelTarget::Shell => gpui::svg()
            .path("icons/terminal.svg")
            .flex_shrink_0()
            .size(px(19.))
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
                let folder = match &state.group_key {
                    GroupKey::Pinned(id) => self
                        .sidebar_groups
                        .get(*id)
                        .and_then(|g| g.folder_path().map(Path::to_path_buf)),
                    GroupKey::Auto(AutoKey::Repo(root)) => Some(root.clone()),
                    GroupKey::Auto(AutoKey::SshHost(_)) => None,
                };
                let has_folder = folder.is_some();
                let command = agent.launch_command(&cx.global::<Config>().agent_launch);
                if let Some(slot) = self.new_tab_slot(folder, None, window, cx) {
                    self.seat_tab_in_group(self.active, state.group_key, has_folder, cx);
                    crate::ui::agent_launch::run_when_ready(&slot, command, cx);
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
            }
        }
        cx.notify();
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
        let glow: Hsla = gpui::rgb(item_glow_rgb(active_target)).into();
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let dark = cx.theme().background.l < 0.5;
        let disc_fill: Hsla = if dark {
            gpui::rgb(0x13161E).into()
        } else {
            cx.theme().popover
        };
        let well_fill: Hsla = if dark {
            gpui::rgb(0x1B202B).into()
        } else {
            cx.theme().secondary
        };
        let hub_fill: Hsla = if dark {
            gpui::rgb(0x10131A).into()
        } else {
            cx.theme().background
        };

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

                // Outer translucent wheel disc and soft bloom border.
                paint_circle_fill(window, c, WHEEL_RADIUS * scale, disc_fill.opacity(0.95));
                paint_circle_fill(window, sel_pos, 58. * scale, glow.opacity(0.05));
                paint_circle_fill(window, sel_pos, 42. * scale, glow.opacity(0.09));
                paint_arc_stroke(
                    window,
                    c,
                    (WHEEL_RADIUS - 2.) * scale,
                    0.,
                    TAU,
                    4. * scale,
                    glow.opacity(0.10),
                    64,
                );
                paint_arc_stroke(
                    window,
                    c,
                    (WHEEL_RADIUS - 1.) * scale,
                    0.,
                    TAU,
                    1.5,
                    glow.opacity(0.45),
                    64,
                );

                // Inner dashed orbital track.
                paint_dashed_circle(
                    window,
                    c,
                    ORBIT_RADIUS * scale,
                    36,
                    0.55,
                    1.1,
                    muted.opacity(0.24),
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
                        18,
                        0.56,
                        1.2,
                        muted.opacity(0.48),
                    );
                }

                // Selected node radial halo, outer bloom ring, and orbital side ticks.
                paint_circle_fill(window, sel_pos, 35. * scale, glow.opacity(0.12));
                paint_circle_fill(window, sel_pos, 29. * scale, glow.opacity(0.18));
                paint_arc_stroke(
                    window,
                    sel_pos,
                    29. * scale,
                    0.,
                    TAU,
                    1.2,
                    glow.opacity(0.55),
                    48,
                );
                paint_arc_stroke(
                    window,
                    sel_pos,
                    NODE_RADIUS * scale,
                    0.,
                    TAU,
                    1.6,
                    glow.opacity(0.95),
                    48,
                );
                let tick_span = 0.24_f32;
                let gap_span = 0.14_f32;
                paint_arc_stroke(
                    window,
                    c,
                    ORBIT_RADIUS * scale,
                    sel_angle - tick_span - gap_span,
                    sel_angle - gap_span,
                    2.0,
                    glow.opacity(0.9),
                    8,
                );
                paint_arc_stroke(
                    window,
                    c,
                    ORBIT_RADIUS * scale,
                    sel_angle + gap_span,
                    sel_angle + tick_span + gap_span,
                    2.0,
                    glow.opacity(0.9),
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
                let mut spoke = gpui::PathBuilder::stroke(px(2.));
                spoke.move_to(spoke_start);
                spoke.line_to(spoke_end);
                if let Ok(built) = spoke.build() {
                    window.paint_path(built, glow.opacity(0.90));
                }

                // Center hub disc, subtle bottom sheen, and directional highlight arc.
                paint_circle_fill(window, c, HUB_RADIUS * scale, hub_fill.opacity(0.96));
                let bottom_pill = Bounds::new(
                    gpui::point(c.x - px(28. * scale), c.y + px(28. * scale)),
                    gpui::size(px(56. * scale), px(14. * scale)),
                );
                window.paint_quad(
                    gpui::fill(bottom_pill, glow.opacity(0.14))
                        .corner_radii(gpui::Corners::all(px(7. * scale))),
                );
                paint_arc_stroke(
                    window,
                    c,
                    HUB_RADIUS * scale,
                    0.,
                    TAU,
                    1.0,
                    glow.opacity(0.28),
                    48,
                );
                paint_arc_stroke(
                    window,
                    c,
                    HUB_RADIUS * scale,
                    sel_angle - 0.42,
                    sel_angle + 0.42,
                    3.0,
                    glow.opacity(0.95),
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
                    .gap(px(4.))
                    .child(
                        div()
                            .max_w(px(HUB_DIAMETER - 18.))
                            .truncate()
                            .text_size(px(13.5))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(fg)
                            .child(group_name),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_center()
                            .gap(px(5.))
                            .child(div().size(px(6.)).rounded_full().bg(glow))
                            .child(
                                div()
                                    .max_w(px(HUB_DIAMETER - 26.))
                                    .truncate()
                                    .text_size(px(11.5))
                                    .text_color(fg.opacity(0.9))
                                    .child(active_label),
                            ),
                    ),
            );

        let nodes = WHEEL_ITEMS.iter().enumerate().map(|(idx, &target)| {
            let selected = idx == selected_idx;
            let item_glow: Hsla = gpui::rgb(item_glow_rgb(target)).into();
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
                    item_glow.opacity(0.18).blend(well_fill.opacity(0.85))
                } else {
                    well_fill.opacity(0.90)
                })
                .when(!is_shell || selected, |el| {
                    el.border_1().border_color(if selected {
                        item_glow.opacity(0.85)
                    } else {
                        fg.opacity(0.10)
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
                .child(render_wheel_icon(target, selected, item_glow, fg, muted))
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
                .bg(cx.theme().background.opacity(0.18))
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
                "OpenCode",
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
}
