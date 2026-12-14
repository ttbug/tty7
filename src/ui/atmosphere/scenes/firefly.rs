use gpui::{Bounds, Hsla, Pixels, Size, Window, hsla, point, px, size};

use crate::ui::atmosphere::AtmosphereConfig;
use crate::ui::atmosphere::scene::{
    AtmosphereScene, Rng, SceneRenderContext, active_count, paint_ambient_blob, paint_glow_orb,
};

const FIREFLY_COUNT: usize = 95;
const SYNC_WAVE_DURATION: f32 = 3.2;

#[derive(Clone, Copy)]
struct Firefly {
    x: f32,
    y: f32,
    angle: f32,
    turn_rate: f32,
    speed: f32,
    radius: f32,
    pulse_phase: f32,
    pulse_freq: f32,
    hue_offset: f32,
}

pub struct FireflyScene {
    rng: Rng,
    size: Size<Pixels>,
    flies: Vec<Firefly>,
    elapsed: f32,
    sync_wave_elapsed: f32,
    sync_wave_active: bool,
    sync_accent: Option<Hsla>,
}

impl FireflyScene {
    pub fn new() -> Self {
        let mut rng = Rng::new(0x9a17_4f6c_820e_4004);
        let flies = (0..FIREFLY_COUNT)
            .map(|_| Firefly {
                x: rng.next_f32(),
                y: rng.range(0.08, 0.96),
                angle: rng.range(0., std::f32::consts::TAU),
                turn_rate: rng.range(-0.9, 0.9),
                speed: rng.range(12., 28.),
                radius: rng.range(1.6, 2.8),
                pulse_phase: rng.range(0., std::f32::consts::TAU),
                pulse_freq: rng.range(1.1, 2.3),
                hue_offset: rng.range(-0.04, 0.04),
            })
            .collect();

        Self {
            rng,
            size: size(px(1280.), px(800.)),
            flies,
            elapsed: 0.0,
            sync_wave_elapsed: 0.0,
            sync_wave_active: false,
            sync_accent: None,
        }
    }

    #[cfg(test)]
    pub fn is_sync_wave_active(&self) -> bool {
        self.sync_wave_active
    }
}

impl AtmosphereScene for FireflyScene {
    fn resize(&mut self, size: Size<Pixels>) {
        if size.width > px(0.) && size.height > px(0.) {
            self.size = size;
        }
    }

    fn update(&mut self, dt: f32, config: &AtmosphereConfig) {
        self.elapsed += dt;
        let w = self.size.width.as_f32().max(320.);
        let h = self.size.height.as_f32().max(240.);
        let count = active_count(self.flies.len(), config.intensity);

        for fly in self.flies.iter_mut().take(count) {
            fly.turn_rate = (fly.turn_rate + self.rng.range(-0.8, 0.8) * dt).clamp(-1.4, 1.4);
            fly.angle += fly.turn_rate * dt;

            let vx = fly.angle.cos() * fly.speed;
            let vy = fly.angle.sin() * fly.speed * 0.72 - 3.5; // gentle upward buoyancy

            fly.x += (vx * dt) / w;
            fly.y += (vy * dt) / h;

            if fly.x < -0.04 {
                fly.x += 1.08;
            } else if fly.x > 1.04 {
                fly.x -= 1.08;
            }
            if fly.y < -0.04 {
                fly.y = 1.02;
            } else if fly.y > 1.04 {
                fly.y = -0.02;
            }
        }

        if self.sync_wave_active {
            self.sync_wave_elapsed += dt;
            if self.sync_wave_elapsed >= SYNC_WAVE_DURATION {
                self.sync_wave_active = false;
                self.sync_wave_elapsed = 0.0;
                self.sync_accent = None;
            }
        }
    }

    fn paint(&self, bounds: Bounds<Pixels>, ctx: &SceneRenderContext, window: &mut Window) {
        let w = bounds.size.width.as_f32();
        let h = bounds.size.height.as_f32();
        if w <= 1. || h <= 1. {
            return;
        }

        let dark = ctx.tone.is_dark();

        // Warm meadow / dusk ambient glow near bottom edge.
        let meadow_glow = if dark {
            hsla(96. / 360., 0.52, 0.32, 0.11)
        } else {
            hsla(64. / 360., 0.36, 0.54, 0.06)
        };
        paint_ambient_blob(
            point(bounds.left() + px(w * 0.30), bounds.top() + px(h * 0.86)),
            w.min(h) * 0.25,
            meadow_glow,
            w.min(h) * 0.28,
            window,
        );
        paint_ambient_blob(
            point(bounds.left() + px(w * 0.74), bounds.top() + px(h * 0.80)),
            w.min(h) * 0.22,
            meadow_glow.opacity(0.8),
            w.min(h) * 0.25,
            window,
        );

        let wave_front = if self.sync_wave_active {
            Some(self.sync_wave_elapsed / (SYNC_WAVE_DURATION * 0.75))
        } else {
            None
        };

        let count = active_count(self.flies.len(), ctx.intensity);
        for fly in self.flies.iter().take(count) {
            let breathe = 0.5 + 0.5 * (self.elapsed * fly.pulse_freq + fly.pulse_phase).sin();
            let mut lum = 0.14 + 0.86 * breathe * breathe;
            let mut accent_blend = 0.0_f32;

            if let Some(front) = wave_front {
                let dist = (fly.x - front).abs();
                if dist < 0.24 {
                    let boost = (1.0 - dist / 0.24).powi(2);
                    lum = (lum + boost * 0.85).min(1.0);
                    accent_blend = boost * 0.45;
                }
            }

            let base_hue = if dark { 76. / 360. } else { 44. / 360. };
            let hue = match self.sync_accent {
                Some(accent) if accent_blend > 0.01 => {
                    (base_hue + fly.hue_offset) * (1.0 - accent_blend) + accent.h * accent_blend
                }
                _ => base_hue + fly.hue_offset,
            };

            let (core, glow) = if dark {
                (
                    hsla(hue, 0.90, 0.72 + 0.18 * lum, 0.35 + 0.60 * lum),
                    hsla(hue, 0.88, 0.58, 0.24 + 0.42 * lum),
                )
            } else {
                (
                    hsla(hue, 0.78, 0.44 + 0.10 * lum, 0.30 + 0.52 * lum),
                    hsla(hue, 0.72, 0.50, 0.18 + 0.28 * lum),
                )
            };

            let pt = point(bounds.left() + px(fly.x * w), bounds.top() + px(fly.y * h));
            paint_glow_orb(
                pt,
                fly.radius * (0.85 + 0.30 * lum),
                core,
                glow,
                10.0 + 4.0 * lum,
                window,
            );
        }
    }

    fn trigger_easter_egg(&mut self, accent: Hsla) {
        self.sync_wave_active = true;
        self.sync_wave_elapsed = 0.0;
        self.sync_accent = Some(accent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tty7_core::core::config::AtmospherePreset;

    #[test]
    fn firefly_sync_wave_activates_and_finishes() {
        let mut scene = FireflyScene::new();
        scene.resize(size(px(1280.), px(720.)));
        let cfg = AtmosphereConfig {
            preset: AtmospherePreset::Firefly,
            intensity: 0.65,
            static_eco: false,
        };
        assert!(!scene.is_sync_wave_active());

        scene.trigger_easter_egg(hsla(0.32, 0.8, 0.5, 1.0));
        assert!(scene.is_sync_wave_active());

        for _ in 0..110 {
            scene.update(0.033, &cfg);
        }
        assert!(!scene.is_sync_wave_active());
        for fly in &scene.flies {
            assert!(fly.x.is_finite() && fly.y.is_finite());
        }
    }
}
