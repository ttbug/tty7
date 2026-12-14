use gpui::{Bounds, Corners, Hsla, PathBuilder, Pixels, Size, Window, fill, hsla, point, px, size};

use crate::ui::atmosphere::AtmosphereConfig;
use crate::ui::atmosphere::scene::{
    AtmosphereScene, Rng, SceneRenderContext, active_count, paint_ambient_blob, paint_glow_orb,
};

const STAR_COUNT: usize = 160;
const DUST_COUNT: usize = 44;
const METEOR_SLOTS: usize = 10;

#[derive(Clone, Copy)]
struct Star {
    x: f32,
    y: f32,
    radius: f32,
    phase: f32,
    freq: f32,
    base_alpha: f32,
    warm: bool,
    halo: bool,
}

#[derive(Clone, Copy)]
struct DustMote {
    x: f32,
    y: f32,
    radius: f32,
    alpha: f32,
}

#[derive(Clone, Copy)]
struct Meteor {
    active: bool,
    delay: f32,
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    age: f32,
    life: f32,
    length: f32,
    tint: Option<Hsla>,
}

impl Default for Meteor {
    fn default() -> Self {
        Self {
            active: false,
            delay: 0.0,
            x: 0.0,
            y: 0.0,
            vx: 0.0,
            vy: 0.0,
            age: 0.0,
            life: 1.0,
            length: 120.0,
            tint: None,
        }
    }
}

pub struct StarfallScene {
    rng: Rng,
    size: Size<Pixels>,
    stars: Vec<Star>,
    dust: Vec<DustMote>,
    meteors: Vec<Meteor>,
    elapsed: f32,
    next_meteor_in: f32,
}

impl StarfallScene {
    pub fn new() -> Self {
        let mut rng = Rng::new(0x4c91_d82b_7731_3003);
        let stars = (0..STAR_COUNT)
            .map(|i| Star {
                x: rng.next_f32(),
                y: rng.next_f32(),
                radius: if i % 11 == 0 {
                    rng.range(1.6, 2.3)
                } else {
                    rng.range(0.8, 1.5)
                },
                phase: rng.range(0., std::f32::consts::TAU),
                freq: rng.range(1.2, 3.2),
                base_alpha: rng.range(0.32, 0.82),
                warm: i % 4 == 0,
                halo: i % 9 == 0,
            })
            .collect();

        // Subtle diagonal Milky Way band from bottom-left to top-right.
        let dust = (0..DUST_COUNT)
            .map(|_| {
                let u = rng.next_f32();
                let band_center_y = 0.82 - u * 0.64;
                let spread = (rng.next_f32() - 0.5) * 0.26;
                DustMote {
                    x: u,
                    y: (band_center_y + spread).clamp(0.03, 0.97),
                    radius: rng.range(0.7, 1.6),
                    alpha: rng.range(0.08, 0.22),
                }
            })
            .collect();

        let meteors = vec![Meteor::default(); METEOR_SLOTS];

        Self {
            next_meteor_in: rng.range(2.0, 5.0),
            rng,
            size: size(px(1280.), px(800.)),
            stars,
            dust,
            meteors,
            elapsed: 0.0,
        }
    }

    fn spawn_meteor(&mut self, delay: f32, tint: Option<Hsla>) {
        let Some(slot) = self.meteors.iter_mut().find(|m| !m.active) else {
            return;
        };
        let speed = self.rng.range(680., 980.);
        let angle = self.rng.range(0.42, 0.62); // down-right diagonal
        *slot = Meteor {
            active: true,
            delay,
            x: self.rng.range(0.05, 0.72),
            y: self.rng.range(0.02, 0.42),
            vx: speed * angle.cos(),
            vy: speed * angle.sin(),
            age: 0.0,
            life: self.rng.range(0.65, 1.05),
            length: self.rng.range(95., 160.),
            tint,
        };
    }

    #[cfg(test)]
    pub fn active_meteor_count(&self) -> usize {
        self.meteors.iter().filter(|m| m.active).count()
    }
}

impl AtmosphereScene for StarfallScene {
    fn resize(&mut self, size: Size<Pixels>) {
        if size.width > px(0.) && size.height > px(0.) {
            self.size = size;
        }
    }

    fn update(&mut self, dt: f32, config: &AtmosphereConfig) {
        self.elapsed += dt;
        let w = self.size.width.as_f32().max(320.);
        let h = self.size.height.as_f32().max(240.);

        for m in &mut self.meteors {
            if !m.active {
                continue;
            }
            if m.delay > 0.0 {
                m.delay = (m.delay - dt).max(0.0);
                continue;
            }
            m.age += dt;
            m.x += (m.vx * dt) / w;
            m.y += (m.vy * dt) / h;
            if m.age >= m.life || m.x > 1.2 || m.y > 1.2 {
                m.active = false;
            }
        }

        self.next_meteor_in -= dt * (0.65 + 0.7 * config.intensity);
        if self.next_meteor_in <= 0.0 {
            self.spawn_meteor(0.0, None);
            self.next_meteor_in = self.rng.range(3.0, 7.0);
        }
    }

    fn paint(&self, bounds: Bounds<Pixels>, ctx: &SceneRenderContext, window: &mut Window) {
        let w = bounds.size.width.as_f32();
        let h = bounds.size.height.as_f32();
        if w <= 1. || h <= 1. {
            return;
        }

        let dark = ctx.tone.is_dark();

        // Diagonal galactic dust nebula blobs.
        let (neb_a, neb_b) = if dark {
            (
                hsla(245. / 360., 0.55, 0.36, 0.11),
                hsla(210. / 360., 0.58, 0.40, 0.09),
            )
        } else {
            (
                hsla(244. / 360., 0.34, 0.58, 0.06),
                hsla(212. / 360., 0.32, 0.54, 0.05),
            )
        };
        paint_ambient_blob(
            point(bounds.left() + px(w * 0.28), bounds.top() + px(h * 0.65)),
            w.min(h) * 0.24,
            neb_a,
            w.min(h) * 0.26,
            window,
        );
        paint_ambient_blob(
            point(bounds.left() + px(w * 0.70), bounds.top() + px(h * 0.30)),
            w.min(h) * 0.22,
            neb_b,
            w.min(h) * 0.24,
            window,
        );

        // Galactic dust motes.
        let dust_n = active_count(self.dust.len(), ctx.intensity);
        for d in self.dust.iter().take(dust_n) {
            let color = if dark {
                hsla(232. / 360., 0.45, 0.78, d.alpha)
            } else {
                hsla(234. / 360., 0.34, 0.44, d.alpha * 0.8)
            };
            let px_d = d.radius * 2.0;
            let rect = Bounds::new(
                point(
                    bounds.left() + px(d.x * w - d.radius),
                    bounds.top() + px(d.y * h - d.radius),
                ),
                size(px(px_d), px(px_d)),
            );
            window.paint_quad(fill(rect, color).corner_radii(Corners::all(px(d.radius))));
        }

        // Twinkling stars.
        let star_n = active_count(self.stars.len(), ctx.intensity);
        for star in self.stars.iter().take(star_n) {
            let twinkle = 0.55 + 0.45 * (self.elapsed * star.freq + star.phase).sin();
            let alpha = (star.base_alpha * twinkle).clamp(0.08, 0.92);
            let hue = if star.warm { 38. / 360. } else { 212. / 360. };
            let core = if dark {
                hsla(hue, 0.48, 0.88 + 0.10 * twinkle, alpha)
            } else {
                hsla(hue, 0.42, 0.42, alpha * 0.72)
            };
            let pt = point(
                bounds.left() + px(star.x * w),
                bounds.top() + px(star.y * h),
            );
            if star.halo {
                let glow = if dark {
                    hsla(hue, 0.65, 0.80, alpha * 0.45)
                } else {
                    hsla(hue, 0.45, 0.52, alpha * 0.32)
                };
                paint_glow_orb(pt, star.radius, core, glow, star.radius * 3.2, window);
            } else {
                let d = star.radius * 2.0;
                let rect = Bounds::new(
                    point(pt.x - px(star.radius), pt.y - px(star.radius)),
                    size(px(d), px(d)),
                );
                window.paint_quad(fill(rect, core).corner_radii(Corners::all(px(star.radius))));
            }
        }

        // Ionized shooting stars (`PathBuilder::fill` tapered tail + glowing head).
        for m in &self.meteors {
            if !m.active || m.delay > 0.0 {
                continue;
            }
            let p = (m.age / m.life).clamp(0.0, 1.0);
            let fade = (p * std::f32::consts::PI).sin().clamp(0.0, 1.0);
            if fade <= 0.02 {
                continue;
            }

            let head = point(bounds.left() + px(m.x * w), bounds.top() + px(m.y * h));
            let speed_mag = (m.vx * m.vx + m.vy * m.vy).sqrt().max(1.0);
            let ux = m.vx / speed_mag;
            let uy = m.vy / speed_mag;
            let nx = -uy;
            let ny = ux;
            let tail = point(head.x - px(ux * m.length), head.y - px(uy * m.length));

            let base_hue = m.tint.map(|c| c.h).unwrap_or(196. / 360.);
            let trail_color = if dark {
                hsla(base_hue, 0.78, 0.80, 0.62 * fade)
            } else {
                hsla(base_hue, 0.55, 0.42, 0.52 * fade)
            };

            let mut builder = PathBuilder::fill();
            let hw = 1.6;
            builder.move_to(point(head.x + px(nx * hw), head.y + px(ny * hw)));
            builder.line_to(point(head.x - px(nx * hw), head.y - px(ny * hw)));
            builder.line_to(tail);
            builder.close();
            if let Ok(path) = builder.build() {
                window.paint_path(path, trail_color);
            }

            let head_core = if dark {
                hsla(base_hue, 0.65, 0.96, 0.92 * fade)
            } else {
                hsla(base_hue, 0.60, 0.38, 0.80 * fade)
            };
            let head_glow = if dark {
                hsla(base_hue, 0.80, 0.78, 0.65 * fade)
            } else {
                hsla(base_hue, 0.55, 0.48, 0.45 * fade)
            };
            paint_glow_orb(head, 2.2, head_core, head_glow, 9.0, window);
        }
    }

    fn trigger_easter_egg(&mut self, accent: Hsla) {
        for i in 0..6 {
            self.spawn_meteor(i as f32 * 0.14, Some(accent));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tty7_core::core::config::AtmospherePreset;

    #[test]
    fn starfall_meteor_shower_spawns_and_expires() {
        let mut scene = StarfallScene::new();
        scene.resize(size(px(1440.), px(900.)));
        let cfg = AtmosphereConfig {
            preset: AtmospherePreset::Starfall,
            intensity: 0.65,
            static_eco: false,
        };

        scene.trigger_easter_egg(hsla(0.58, 0.75, 0.6, 1.0));
        assert!(scene.active_meteor_count() >= 5);

        for _ in 0..90 {
            scene.update(0.033, &cfg);
        }
        // Burst meteors expire cleanly within ~3s while pool size never grows.
        assert_eq!(scene.meteors.len(), METEOR_SLOTS);
        assert!(scene.active_meteor_count() <= 2);
    }
}
