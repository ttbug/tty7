use gpui::{Bounds, Corners, Hsla, PathBuilder, Pixels, Size, Window, fill, hsla, point, px, size};

use crate::ui::atmosphere::AtmosphereConfig;
use crate::ui::atmosphere::scene::{
    AtmosphereScene, Rng, SceneRenderContext, active_count, paint_ambient_blob,
    paint_hollow_ellipse, push_slanted_quad,
};

const FAR_COUNT: usize = 78;
const MID_COUNT: usize = 78;
const NEAR_COUNT: usize = 54;
const RIPPLE_COUNT: usize = 18;
const GLASS_DROP_COUNT: usize = 20;

const FLASH_DURATION: f32 = 0.34;
const SLANT_TAN: f32 = 0.25; // ~14 deg slant

#[derive(Clone, Copy)]
struct RainDrop {
    x: f32, // normalized [0, 1)
    y: f32, // normalized [0, 1)
    speed: f32,
    len: f32,
}

#[derive(Clone, Copy)]
struct Ripple {
    x: f32,
    y: f32,
    age: f32,
    life: f32,
    max_rx: f32,
}

#[derive(Clone, Copy)]
struct GlassDrop {
    x: f32,
    y: f32,
    speed: f32,
    radius: f32,
    tail: f32,
    wobble: f32,
}

pub struct RainScene {
    rng: Rng,
    size: Size<Pixels>,
    far: Vec<RainDrop>,
    mid: Vec<RainDrop>,
    near: Vec<RainDrop>,
    ripples: Vec<Ripple>,
    glass_drops: Vec<GlassDrop>,
    flash_elapsed: f32,
    flash_active: bool,
    flash_tint: Option<Hsla>,
    next_natural_flash: f32,
    elapsed: f32,
}

impl RainScene {
    pub fn new() -> Self {
        let mut rng = Rng::new(0x51a7_92e3_b4c8_1001);
        let far = (0..FAR_COUNT)
            .map(|_| RainDrop {
                x: rng.next_f32(),
                y: rng.next_f32(),
                speed: rng.range(520., 680.),
                len: rng.range(14., 22.),
            })
            .collect();
        let mid = (0..MID_COUNT)
            .map(|_| RainDrop {
                x: rng.next_f32(),
                y: rng.next_f32(),
                speed: rng.range(760., 960.),
                len: rng.range(22., 34.),
            })
            .collect();
        let near = (0..NEAR_COUNT)
            .map(|_| RainDrop {
                x: rng.next_f32(),
                y: rng.next_f32(),
                speed: rng.range(1020., 1280.),
                len: rng.range(34., 50.),
            })
            .collect();
        let ripples = (0..RIPPLE_COUNT)
            .map(|_| {
                let life = rng.range(0.85, 1.45);
                Ripple {
                    x: rng.next_f32(),
                    y: rng.range(0.87, 0.985),
                    age: rng.range(0., life),
                    life,
                    max_rx: rng.range(14., 28.),
                }
            })
            .collect();
        let glass_drops = (0..GLASS_DROP_COUNT)
            .map(|_| GlassDrop {
                x: rng.next_f32(),
                y: rng.next_f32(),
                speed: rng.range(16., 38.),
                radius: rng.range(1.6, 2.7),
                tail: rng.range(10., 22.),
                wobble: rng.range(0., std::f32::consts::TAU),
            })
            .collect();

        Self {
            next_natural_flash: rng.range(7.0, 14.0),
            rng,
            size: size(px(1280.), px(800.)),
            far,
            mid,
            near,
            ripples,
            glass_drops,
            flash_elapsed: 0.0,
            flash_active: false,
            flash_tint: None,
            elapsed: 0.0,
        }
    }

    /// Dual-peak lightning curve:
    /// 80ms main flash -> 60ms dip -> 180ms after-flash decay.
    pub fn flash_intensity(&self) -> f32 {
        if !self.flash_active {
            return 0.0;
        }
        let t = self.flash_elapsed;
        if t < 0.0 {
            return 0.0;
        }
        if t < 0.03 {
            t / 0.03
        } else if t < 0.08 {
            1.0 - (t - 0.03) / 0.05 * 0.25
        } else if t < 0.14 {
            0.75 - (t - 0.08) / 0.06 * 0.60
        } else if t < 0.18 {
            0.15 + (t - 0.14) / 0.04 * 0.55
        } else if t < FLASH_DURATION {
            let k = (t - 0.18) / (FLASH_DURATION - 0.18);
            0.70 * (1.0 - k) * (1.0 - k)
        } else {
            0.0
        }
    }

    fn step_layer(drops: &mut [RainDrop], count: usize, dt: f32, w: f32, h: f32, rng: &mut Rng) {
        for drop in drops.iter_mut().take(count) {
            let dy_norm = (drop.speed * dt) / h;
            let dx_norm = (-drop.speed * SLANT_TAN * dt) / w;
            drop.y += dy_norm;
            drop.x += dx_norm;
            if drop.y > 1.06 {
                drop.y -= 1.12;
                drop.x = rng.next_f32();
            } else if drop.x < -0.05 {
                drop.x += 1.10;
            }
        }
    }

    fn paint_layer(
        drops: &[RainDrop],
        count: usize,
        bounds: Bounds<Pixels>,
        half_width: f32,
        color: Hsla,
        window: &mut Window,
    ) {
        if count == 0 || color.a <= 0.002 {
            return;
        }
        let w = bounds.size.width.as_f32();
        let h = bounds.size.height.as_f32();
        let mut builder = PathBuilder::fill();
        for drop in drops.iter().take(count) {
            let ox = bounds.left() + px(drop.x * w);
            let oy = bounds.top() + px(drop.y * h);
            let dy = drop.len;
            let dx = -dy * SLANT_TAN;
            push_slanted_quad(&mut builder, point(ox, oy), dx, dy, half_width);
        }
        if let Ok(path) = builder.build() {
            window.paint_path(path, color);
        }
    }
}

impl AtmosphereScene for RainScene {
    fn resize(&mut self, size: Size<Pixels>) {
        if size.width > px(0.) && size.height > px(0.) {
            self.size = size;
        }
    }

    fn update(&mut self, dt: f32, config: &AtmosphereConfig) {
        self.elapsed += dt;
        let w = self.size.width.as_f32().max(320.);
        let h = self.size.height.as_f32().max(240.);
        let intensity = config.intensity;

        let far_n = active_count(self.far.len(), intensity);
        let mid_n = active_count(self.mid.len(), intensity);
        let near_n = active_count(self.near.len(), intensity);

        Self::step_layer(&mut self.far, far_n, dt, w, h, &mut self.rng);
        Self::step_layer(&mut self.mid, mid_n, dt, w, h, &mut self.rng);
        Self::step_layer(&mut self.near, near_n, dt, w, h, &mut self.rng);

        let ripple_n = active_count(self.ripples.len(), intensity);
        for r in self.ripples.iter_mut().take(ripple_n) {
            r.age += dt;
            if r.age >= r.life {
                r.age = 0.0;
                r.x = self.rng.next_f32();
                r.y = self.rng.range(0.87, 0.985);
                r.life = self.rng.range(0.85, 1.45);
                r.max_rx = self.rng.range(14., 28.);
            }
        }

        let glass_n = active_count(self.glass_drops.len(), intensity);
        for gd in self.glass_drops.iter_mut().take(glass_n) {
            gd.y += (gd.speed * dt) / h;
            gd.x += ((self.elapsed * 1.3 + gd.wobble).sin() * 4.5 * dt) / w;
            if gd.y > 1.04 {
                gd.y = -0.04;
                gd.x = self.rng.next_f32();
            }
            if gd.x < 0.0 {
                gd.x += 1.0;
            } else if gd.x > 1.0 {
                gd.x -= 1.0;
            }
        }

        if self.flash_active {
            self.flash_elapsed += dt;
            if self.flash_elapsed >= FLASH_DURATION {
                self.flash_active = false;
                self.flash_elapsed = 0.0;
                self.flash_tint = None;
            }
        } else {
            self.next_natural_flash -= dt * (0.7 + 0.6 * intensity);
            if self.next_natural_flash <= 0.0 {
                self.flash_active = true;
                self.flash_elapsed = 0.0;
                self.flash_tint = None;
                self.next_natural_flash = self.rng.range(7.5, 15.0);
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
        let flash = self.flash_intensity();
        let intensity = ctx.intensity;

        // Ambient storm clouds / soft depth glow.
        let cloud_color = if dark {
            hsla(214. / 360., 0.55, 0.36, 0.09 + 0.05 * flash)
        } else {
            hsla(212. / 360., 0.36, 0.52, 0.06 + 0.03 * flash)
        };
        paint_ambient_blob(
            point(bounds.left() + px(w * 0.22), bounds.top() + px(h * 0.10)),
            w.min(h) * 0.26,
            cloud_color,
            w.min(h) * 0.28,
            window,
        );
        paint_ambient_blob(
            point(bounds.left() + px(w * 0.78), bounds.top() + px(h * 0.16)),
            w.min(h) * 0.22,
            cloud_color.opacity(0.75),
            w.min(h) * 0.24,
            window,
        );

        let far_color = if dark {
            hsla(212. / 360., 0.45, 0.76, 0.13)
        } else {
            hsla(214. / 360., 0.32, 0.44, 0.15)
        };
        let mid_color = if dark {
            hsla(210. / 360., 0.52, 0.80, 0.22)
        } else {
            hsla(214. / 360., 0.36, 0.40, 0.22)
        };
        let near_color = if dark {
            hsla(
                206. / 360.,
                0.60,
                (0.84 + 0.14 * flash).min(0.98),
                (0.32 + 0.36 * flash).min(0.72),
            )
        } else {
            hsla(
                215. / 360.,
                0.42,
                (0.34 - 0.08 * flash).max(0.22),
                (0.28 + 0.22 * flash).min(0.54),
            )
        };

        Self::paint_layer(
            &self.far,
            active_count(self.far.len(), intensity),
            bounds,
            0.45,
            far_color,
            window,
        );
        Self::paint_layer(
            &self.mid,
            active_count(self.mid.len(), intensity),
            bounds,
            0.65,
            mid_color,
            window,
        );
        Self::paint_layer(
            &self.near,
            active_count(self.near.len(), intensity),
            bounds,
            0.95,
            near_color,
            window,
        );

        // Bottom puddle ripples.
        let ripple_n = active_count(self.ripples.len(), intensity);
        for r in self.ripples.iter().take(ripple_n) {
            let p = (r.age / r.life).clamp(0.0, 1.0);
            let fade = 1.0 - p;
            let rx = 3.0 + r.max_rx * p;
            let ry = rx * 0.28;
            let border = if dark {
                hsla(208. / 360., 0.55, 0.78, 0.30 * fade)
            } else {
                hsla(214. / 360., 0.36, 0.42, 0.28 * fade)
            };
            paint_hollow_ellipse(
                point(bounds.left() + px(r.x * w), bounds.top() + px(r.y * h)),
                rx,
                ry,
                border,
                1.0,
                window,
            );
        }

        // Slow glass droplets sliding down the pane.
        let glass_n = active_count(self.glass_drops.len(), intensity);
        for gd in self.glass_drops.iter().take(glass_n) {
            let gx = bounds.left() + px(gd.x * w);
            let gy = bounds.top() + px(gd.y * h);
            let tail_color = if dark {
                hsla(208. / 360., 0.48, 0.80, 0.12)
            } else {
                hsla(214. / 360., 0.32, 0.42, 0.14)
            };
            let bead_color = if dark {
                hsla(205. / 360., 0.55, 0.88, 0.32 + 0.18 * flash)
            } else {
                hsla(215. / 360., 0.40, 0.36, 0.30 + 0.12 * flash)
            };
            let tail_rect = Bounds::new(
                point(gx - px(0.6), gy - px(gd.tail)),
                size(px(1.2), px(gd.tail)),
            );
            window.paint_quad(fill(tail_rect, tail_color).corner_radii(Corners::all(px(0.6))));
            let d = gd.radius * 2.0;
            let bead_rect = Bounds::new(
                point(gx - px(gd.radius), gy - px(gd.radius)),
                size(px(d), px(d)),
            );
            window
                .paint_quad(fill(bead_rect, bead_color).corner_radii(Corners::all(px(gd.radius))));
        }

        // Full-screen lightning wash.
        if flash > 0.002 {
            let base_wash = if let Some(accent) = self.flash_tint {
                hsla(
                    accent.h,
                    (accent.s * 0.45).min(0.45),
                    if dark { 0.86 } else { 0.72 },
                    1.0,
                )
            } else if dark {
                hsla(210. / 360., 0.65, 0.90, 1.0)
            } else {
                hsla(212. / 360., 0.42, 0.78, 1.0)
            };
            let max_alpha = if dark { 0.16 } else { 0.09 };
            window.paint_quad(fill(bounds, base_wash.opacity(max_alpha * flash)));
        }
    }

    fn trigger_easter_egg(&mut self, accent: Hsla) {
        self.flash_active = true;
        self.flash_elapsed = 0.0;
        self.flash_tint = Some(accent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tty7_core::core::config::AtmospherePreset;

    #[test]
    fn rain_updates_bounded_and_easter_egg_decays() {
        let mut scene = RainScene::new();
        scene.resize(size(px(1440.), px(900.)));
        let cfg = AtmosphereConfig {
            preset: AtmospherePreset::Rain,
            intensity: 0.7,
            static_eco: false,
        };
        assert_eq!(scene.flash_intensity(), 0.0);

        scene.trigger_easter_egg(hsla(0.55, 0.8, 0.6, 1.0));
        scene.update(0.033, &cfg);
        assert!(scene.flash_intensity() > 0.5);

        for _ in 0..20 {
            scene.update(0.033, &cfg);
        }
        assert_eq!(scene.flash_intensity(), 0.0);

        for drop in scene.far.iter().chain(&scene.mid).chain(&scene.near) {
            assert!(drop.x.is_finite() && drop.y.is_finite());
            assert!((-0.1..=1.15).contains(&drop.x));
            assert!((-0.1..=1.15).contains(&drop.y));
        }
    }
}
