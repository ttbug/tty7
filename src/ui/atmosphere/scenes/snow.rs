use gpui::{Bounds, Corners, Hsla, Pixels, Size, Window, fill, hsla, point, px, size};

use crate::ui::atmosphere::AtmosphereConfig;
use crate::ui::atmosphere::scene::{
    AtmosphereScene, Rng, SceneRenderContext, active_count, paint_ambient_blob, paint_glow_orb,
};

const FLAKE_COUNT: usize = 180;
const GUST_DURATION: f32 = 2.8;

#[derive(Clone, Copy)]
struct Snowflake {
    x: f32,
    y: f32,
    depth: u8, // 0 = far, 1 = mid, 2 = near
    radius: f32,
    fall_speed: f32,
    sway_amp: f32,
    sway_freq: f32,
    phase: f32,
    alpha: f32,
}

pub struct SnowScene {
    rng: Rng,
    size: Size<Pixels>,
    flakes: Vec<Snowflake>,
    elapsed: f32,
    gust_remaining: f32,
    gust_dir: f32,
}

impl SnowScene {
    pub fn new() -> Self {
        let mut rng = Rng::new(0x883a_10f4_c2e7_2002);
        let flakes = (0..FLAKE_COUNT)
            .map(|i| {
                let depth = match i % 10 {
                    0..=3 => 0,
                    4..=7 => 1,
                    _ => 2,
                };
                let (radius, fall_speed, sway_amp, alpha) = match depth {
                    0 => (
                        rng.range(1.1, 1.8),
                        rng.range(24., 40.),
                        rng.range(8., 16.),
                        rng.range(0.24, 0.42),
                    ),
                    1 => (
                        rng.range(1.9, 2.9),
                        rng.range(42., 68.),
                        rng.range(14., 26.),
                        rng.range(0.38, 0.58),
                    ),
                    _ => (
                        rng.range(3.0, 4.4),
                        rng.range(68., 104.),
                        rng.range(22., 38.),
                        rng.range(0.55, 0.80),
                    ),
                };
                Snowflake {
                    x: rng.next_f32(),
                    y: rng.next_f32(),
                    depth,
                    radius,
                    fall_speed,
                    sway_amp,
                    sway_freq: rng.range(0.7, 1.6),
                    phase: rng.range(0., std::f32::consts::TAU),
                    alpha,
                }
            })
            .collect();

        Self {
            rng,
            size: size(px(1280.), px(800.)),
            flakes,
            elapsed: 0.0,
            gust_remaining: 0.0,
            gust_dir: 1.0,
        }
    }

    pub fn gust_strength(&self) -> f32 {
        if self.gust_remaining <= 0.0 {
            0.0
        } else {
            let t = self.gust_remaining / GUST_DURATION;
            (t * std::f32::consts::PI).sin().max(t * 0.85)
        }
    }
}

impl AtmosphereScene for SnowScene {
    fn resize(&mut self, size: Size<Pixels>) {
        if size.width > px(0.) && size.height > px(0.) {
            self.size = size;
        }
    }

    fn update(&mut self, dt: f32, config: &AtmosphereConfig) {
        self.elapsed += dt;
        let w = self.size.width.as_f32().max(320.);
        let h = self.size.height.as_f32().max(240.);
        let count = active_count(self.flakes.len(), config.intensity);

        let gust = self.gust_strength();
        if self.gust_remaining > 0.0 {
            self.gust_remaining = (self.gust_remaining - dt).max(0.0);
        }

        let base_wind = (self.elapsed * 0.28).sin() * 14.0 + self.gust_dir * gust * 155.0;

        for flake in self.flakes.iter_mut().take(count) {
            let depth_mul = match flake.depth {
                0 => 0.65,
                1 => 1.0,
                _ => 1.35,
            };
            let swirl = (self.elapsed * flake.sway_freq + flake.phase).sin() * flake.sway_amp;
            let vx = base_wind * depth_mul + swirl;
            let vy = flake.fall_speed * (1.0 + 0.35 * gust);

            flake.x += (vx * dt) / w;
            flake.y += (vy * dt) / h;

            if flake.y > 1.04 {
                flake.y = -0.04;
                flake.x = self.rng.next_f32();
            }
            if flake.x > 1.04 {
                flake.x -= 1.08;
            } else if flake.x < -0.04 {
                flake.x += 1.08;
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
        let count = active_count(self.flakes.len(), ctx.intensity);

        // Soft winter moon / skylight haze.
        let haze = if dark {
            hsla(212. / 360., 0.55, 0.72, 0.07)
        } else {
            hsla(214. / 360., 0.40, 0.56, 0.06)
        };
        paint_ambient_blob(
            point(bounds.left() + px(w * 0.76), bounds.top() + px(h * 0.14)),
            w.min(h) * 0.24,
            haze,
            w.min(h) * 0.26,
            window,
        );

        for flake in self.flakes.iter().take(count) {
            let cx_pt = point(
                bounds.left() + px(flake.x * w),
                bounds.top() + px(flake.y * h),
            );

            if flake.depth == 2 {
                let (core, glow) = if dark {
                    (
                        hsla(208. / 360., 0.35, 0.96, flake.alpha * 0.88),
                        hsla(206. / 360., 0.55, 0.86, flake.alpha * 0.42),
                    )
                } else {
                    (
                        hsla(210. / 360., 0.35, 0.96, flake.alpha * 0.85),
                        hsla(216. / 360., 0.38, 0.52, flake.alpha * 0.45),
                    )
                };
                paint_glow_orb(cx_pt, flake.radius, core, glow, flake.radius * 2.6, window);
            } else {
                let color = if dark {
                    hsla(210. / 360., 0.28, 0.94, flake.alpha * 0.75)
                } else {
                    hsla(215. / 360., 0.36, 0.58, flake.alpha * 0.58)
                };
                let d = flake.radius * 2.0;
                let rect = Bounds::new(
                    point(cx_pt.x - px(flake.radius), cx_pt.y - px(flake.radius)),
                    size(px(d), px(d)),
                );
                window.paint_quad(fill(rect, color).corner_radii(Corners::all(px(flake.radius))));
            }
        }
    }

    fn trigger_easter_egg(&mut self, _accent: Hsla) {
        self.gust_remaining = GUST_DURATION;
        self.gust_dir = if self.rng.next_f32() >= 0.4 {
            1.0
        } else {
            -1.0
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tty7_core::core::config::AtmospherePreset;

    #[test]
    fn snow_updates_and_gust_decays() {
        let mut scene = SnowScene::new();
        scene.resize(size(px(1200.), px(800.)));
        let cfg = AtmosphereConfig {
            preset: AtmospherePreset::Snow,
            intensity: 0.8,
            static_eco: false,
        };
        assert_eq!(scene.gust_strength(), 0.0);

        scene.trigger_easter_egg(hsla(0.6, 0.7, 0.5, 1.0));
        assert!(scene.gust_strength() > 0.0);

        for _ in 0..100 {
            scene.update(0.033, &cfg);
        }
        assert_eq!(scene.gust_strength(), 0.0);
        for f in &scene.flakes {
            assert!(f.x.is_finite() && f.y.is_finite());
        }
    }
}
