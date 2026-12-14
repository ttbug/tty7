use std::time::{Duration, Instant};

use gpui::{
    Context, Hsla, IntoElement, ParentElement as _, Pixels, Render, Size, Styled as _, Task,
    Window, canvas, div, px, size,
};
use gpui_component::ActiveTheme as _;
use tty7_core::core::config::{AtmospherePreset, Config};

use super::scene::{AtmosphereScene, SceneRenderContext, SceneTone};
use super::scenes::build_scene;
use super::subtle_overlay_gradient;

const FRAME_INTERVAL: Duration = Duration::from_millis(33); // 30 fps
const MAX_DT: f32 = 0.05;
const UNFOCUS_SLEEP_DELAY: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AtmosphereConfig {
    pub preset: AtmospherePreset,
    pub intensity: f32,
    pub static_eco: bool,
}

impl Default for AtmosphereConfig {
    fn default() -> Self {
        Self {
            preset: AtmospherePreset::Off,
            intensity: tty7_core::core::config::ATMOSPHERE_INTENSITY_DEFAULT,
            static_eco: false,
        }
    }
}

impl AtmosphereConfig {
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            preset: cfg.atmosphere_preset,
            intensity: cfg.atmosphere_intensity,
            static_eco: cfg.atmosphere_static_eco,
        }
    }
}

pub struct AtmosphereView {
    config: AtmosphereConfig,
    scene: Box<dyn AtmosphereScene>,
    last_size: Size<Pixels>,
    window_active: bool,
    unfocused_sleeping: bool,
    preview_active: bool,
    covered_by_overlay: bool,
    tick_task: Option<Task<()>>,
    unfocus_sleep_task: Option<Task<()>>,
}

impl AtmosphereView {
    pub fn new(config: AtmosphereConfig, window_active: bool, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            config,
            scene: build_scene(config.preset),
            last_size: size(px(0.), px(0.)),
            window_active,
            unfocused_sleeping: false,
            preview_active: false,
            covered_by_overlay: false,
            tick_task: None,
            unfocus_sleep_task: None,
        };
        if !window_active {
            view.arm_unfocus_sleep(cx);
        }
        view.sync_scheduler(cx);
        view
    }

    pub fn should_animate(&self) -> bool {
        self.config.preset.is_active()
            && !self.config.static_eco
            && !self.covered_by_overlay
            && (!self.unfocused_sleeping || self.preview_active)
    }

    #[cfg(test)]
    pub(crate) fn is_ticking(&self) -> bool {
        self.tick_task.is_some()
    }

    pub fn sync_scheduler(&mut self, cx: &mut Context<Self>) {
        if !self.should_animate() {
            // Drop the timer task completely so GPUI wakes up 0 times/sec.
            self.tick_task = None;
            return;
        }
        if self.tick_task.is_some() {
            return;
        }
        self.tick_task = Some(cx.spawn(async move |this, cx| {
            let mut last = Instant::now();
            loop {
                cx.background_executor().timer(FRAME_INTERVAL).await;
                let now = Instant::now();
                let dt = (now - last).as_secs_f32().min(MAX_DT);
                last = now;

                let alive = this.update(cx, |view, cx| {
                    if !view.should_animate() {
                        view.tick_task = None;
                        return;
                    }
                    view.scene.update(dt, &view.config);
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
    }

    fn arm_unfocus_sleep(&mut self, cx: &mut Context<Self>) {
        if self.window_active
            || self.preview_active
            || !self.config.preset.is_active()
            || self.config.static_eco
        {
            self.unfocus_sleep_task = None;
            return;
        }
        if self.unfocused_sleeping || self.unfocus_sleep_task.is_some() {
            return;
        }
        self.unfocus_sleep_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(UNFOCUS_SLEEP_DELAY).await;
            let _ = this.update(cx, |view, cx| {
                view.unfocus_sleep_task = None;
                if !view.window_active && !view.preview_active {
                    view.unfocused_sleeping = true;
                    view.sync_scheduler(cx);
                }
            });
        }));
    }

    pub fn set_config(&mut self, config: AtmosphereConfig, cx: &mut Context<Self>) {
        if self.config == config {
            return;
        }
        let preset_changed = self.config.preset != config.preset;
        self.config = config;
        if preset_changed {
            self.scene = build_scene(config.preset);
            if self.last_size.width > px(0.) && self.last_size.height > px(0.) {
                self.scene.resize(self.last_size);
            }
        }
        if !self.config.preset.is_active() || self.config.static_eco {
            self.unfocus_sleep_task = None;
            self.unfocused_sleeping = false;
        } else if !self.window_active && !self.preview_active {
            self.arm_unfocus_sleep(cx);
        }
        self.sync_scheduler(cx);
        cx.notify();
    }

    pub fn set_window_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.window_active == active {
            return;
        }
        self.window_active = active;
        if active {
            self.unfocus_sleep_task = None;
            if self.unfocused_sleeping {
                self.unfocused_sleeping = false;
            }
            self.sync_scheduler(cx);
        } else {
            self.arm_unfocus_sleep(cx);
        }
    }

    pub fn set_preview_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.preview_active == active {
            return;
        }
        self.preview_active = active;
        if active {
            self.unfocus_sleep_task = None;
            self.unfocused_sleeping = false;
            self.sync_scheduler(cx);
        } else if !self.window_active {
            self.arm_unfocus_sleep(cx);
        }
    }

    pub fn set_covered_by_overlay(&mut self, covered: bool, cx: &mut Context<Self>) {
        if self.covered_by_overlay == covered {
            return;
        }
        self.covered_by_overlay = covered;
        self.sync_scheduler(cx);
    }

    pub fn trigger_easter_egg(&mut self, accent: Hsla, cx: &mut Context<Self>) {
        if !self.config.preset.is_active() {
            return;
        }
        self.scene.trigger_easter_egg(accent);
        if !self.config.static_eco {
            self.unfocused_sleeping = false;
            self.unfocus_sleep_task = None;
            if !self.window_active && !self.preview_active {
                self.arm_unfocus_sleep(cx);
            }
            self.sync_scheduler(cx);
        }
        cx.notify();
    }
}

impl Render for AtmosphereView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.config.preset.is_active() {
            return div().into_any_element();
        }

        let dark = cx.theme().mode.is_dark();
        let render_ctx = SceneRenderContext {
            tone: SceneTone::from_dark(dark),
            intensity: self.config.intensity,
            static_eco: self.config.static_eco,
        };
        let entity = cx.entity().clone();
        let paint_entity = entity.clone();

        div()
            .size_full()
            .bg(subtle_overlay_gradient(self.config.preset, dark))
            .child(
                canvas(
                    move |bounds, _window, cx| {
                        if entity.read(cx).last_size != bounds.size {
                            entity.update(cx, |view, _| {
                                view.last_size = bounds.size;
                                view.scene.resize(bounds.size);
                            });
                        }
                        bounds
                    },
                    move |bounds, _, window, cx| {
                        let view = paint_entity.read(cx);
                        view.scene.paint(bounds, &render_ctx, window);
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, TestAppContext, hsla};

    #[gpui::test]
    fn scheduler_respects_off_static_eco_overlay_and_unfocus_sleep(cx: &mut TestAppContext) {
        let view = cx.new(|cx| AtmosphereView::new(AtmosphereConfig::default(), true, cx));
        cx.update(|cx| {
            let v = view.read(cx);
            assert!(!v.should_animate());
            assert!(!v.is_ticking());
        });

        // Turn on Rain while window is active -> should tick.
        view.update(cx, |v, cx| {
            v.set_config(
                AtmosphereConfig {
                    preset: AtmospherePreset::Rain,
                    intensity: 0.65,
                    static_eco: false,
                },
                cx,
            );
        });
        cx.update(|cx| {
            let v = view.read(cx);
            assert!(v.should_animate());
            assert!(v.is_ticking());
        });

        // Static eco -> immediate 0 fps.
        view.update(cx, |v, cx| {
            v.set_config(
                AtmosphereConfig {
                    preset: AtmospherePreset::Rain,
                    intensity: 0.65,
                    static_eco: true,
                },
                cx,
            );
        });
        cx.update(|cx| {
            let v = view.read(cx);
            assert!(!v.should_animate());
            assert!(!v.is_ticking());
        });

        // Restore live animation, then cover with opaque overlay -> pauses.
        view.update(cx, |v, cx| {
            v.set_config(
                AtmosphereConfig {
                    preset: AtmospherePreset::Starfall,
                    intensity: 0.75,
                    static_eco: false,
                },
                cx,
            );
            v.set_covered_by_overlay(true, cx);
        });
        cx.update(|cx| {
            assert!(!view.read(cx).should_animate());
            assert!(!view.read(cx).is_ticking());
        });

        // Uncover -> resumes.
        view.update(cx, |v, cx| v.set_covered_by_overlay(false, cx));
        cx.update(|cx| {
            assert!(view.read(cx).should_animate());
            assert!(view.read(cx).is_ticking());
        });

        // Unfocus without preview -> sleeps after 5s.
        view.update(cx, |v, cx| v.set_window_active(false, cx));
        cx.executor().advance_clock(Duration::from_secs(6));
        cx.background_executor.run_until_parked();
        cx.update(|cx| {
            assert!(!view.read(cx).should_animate());
            assert!(!view.read(cx).is_ticking());
        });

        // Independent SettingsWindow preview overrides unfocused sleep.
        view.update(cx, |v, cx| v.set_preview_active(true, cx));
        cx.update(|cx| {
            assert!(view.read(cx).should_animate());
            assert!(view.read(cx).is_ticking());
        });

        // Closing preview while still unfocused re-sleeps after 5s.
        view.update(cx, |v, cx| v.set_preview_active(false, cx));
        cx.executor().advance_clock(Duration::from_secs(6));
        cx.background_executor.run_until_parked();
        cx.update(|cx| {
            assert!(!view.read(cx).should_animate());
            assert!(!view.read(cx).is_ticking());
        });

        // Easter egg wakes an unfocused sleeping view temporarily, then re-sleeps.
        view.update(cx, |v, cx| {
            v.trigger_easter_egg(hsla(0.55, 0.8, 0.6, 1.0), cx);
        });
        cx.update(|cx| {
            assert!(view.read(cx).should_animate());
            assert!(view.read(cx).is_ticking());
        });
        cx.executor().advance_clock(Duration::from_secs(6));
        cx.background_executor.run_until_parked();
        cx.update(|cx| {
            assert!(!view.read(cx).should_animate());
            assert!(!view.read(cx).is_ticking());
        });
    }
}
