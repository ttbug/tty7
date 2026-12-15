use gpui::{
    Bounds, Corners, Hsla, PathBuilder, Pixels, Point, Size, Window, fill, hsla, point, px, size,
};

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

const LIGHTNING_DURATION: f32 = 0.46;
const LEADER_REVEAL_DURATION: f32 = 0.06;
const BOLT_SEGMENT_CAPACITY: usize = 96;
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

#[derive(Clone, Copy, Debug)]
struct BoltSegment {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    w0: f32,
    w1: f32,
    reveal_start: f32,
    reveal_end: f32,
    is_branch: bool,
}

pub struct RainScene {
    rng: Rng,
    size: Size<Pixels>,
    far: Vec<RainDrop>,
    mid: Vec<RainDrop>,
    near: Vec<RainDrop>,
    ripples: Vec<Ripple>,
    glass_drops: Vec<GlassDrop>,
    bolt_segments: Vec<BoltSegment>,
    bolt_origin: (f32, f32),
    bolt_mid: (f32, f32),
    last_bolt_x: f32,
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
            bolt_segments: Vec::with_capacity(BOLT_SEGMENT_CAPACITY),
            bolt_origin: (0.5, 0.0),
            bolt_mid: (0.5, 0.35),
            last_bolt_x: -1.0,
            flash_elapsed: 0.0,
            flash_active: false,
            flash_tint: None,
            elapsed: 0.0,
        }
    }

    /// Dual-peak lightning curve:
    /// fast leader strike -> brief dip -> restrike surge -> smooth decay.
    pub fn flash_intensity(&self) -> f32 {
        if !self.flash_active {
            return 0.0;
        }
        let t = self.flash_elapsed;
        if t <= 0.0 || t >= LIGHTNING_DURATION {
            return 0.0;
        }
        if t < 0.025 {
            t / 0.025
        } else if t < 0.095 {
            1.0 - (t - 0.025) / 0.070 * 0.18
        } else if t < 0.155 {
            0.82 - (t - 0.095) / 0.060 * 0.58
        } else if t < 0.205 {
            0.24 + (t - 0.155) / 0.050 * 0.58
        } else {
            let k = (t - 0.205) / (LIGHTNING_DURATION - 0.205);
            0.82 * (1.0 - k) * (1.0 - k)
        }
    }

    fn subdivide_chain(
        start: (f32, f32),
        end: (f32, f32),
        depth: usize,
        initial_jitter: f32,
        rng: &mut Rng,
    ) -> ([(f32, f32); 17], usize) {
        let depth = depth.clamp(1, 4);
        let count = (1usize << depth) + 1;
        let mut pts = [(0.0f32, 0.0f32); 17];
        pts[0] = start;
        pts[count - 1] = end;

        let mut jitter = initial_jitter;
        for level in 0..depth {
            let step = 1usize << (depth - level);
            let half = step >> 1;
            let mut i = 0;
            while i + step < count {
                let a = pts[i];
                let b = pts[i + step];
                let mx = 0.5 * (a.0 + b.0);
                let my = 0.5 * (a.1 + b.1);
                let vx = b.0 - a.0;
                let vy = b.1 - a.1;
                let len = (vx * vx + vy * vy).sqrt().max(1e-5);
                let nx = -vy / len;
                let ny = vx / len;
                let offset = rng.range(-1.0, 1.0) * jitter;
                let x = (mx + nx * offset).clamp(0.02, 0.98);
                let y = if (b.1 - a.1).abs() > 0.004 {
                    let lo = a.1.min(b.1) + 0.002;
                    let hi = a.1.max(b.1) - 0.002;
                    if lo <= hi {
                        (my + ny * offset).clamp(lo, hi)
                    } else {
                        my
                    }
                } else {
                    my
                };
                pts[i + half] = (x, y);
                i += step;
            }
            jitter *= 0.54;
        }

        (pts, count)
    }

    fn spawn_bolt(&mut self, tint: Option<Hsla>) {
        self.flash_active = true;
        self.flash_elapsed = 0.0;
        self.flash_tint = tint;
        self.bolt_segments.clear();

        let mut origin_x = self.rng.range(0.14, 0.86);
        if self.last_bolt_x >= 0.0 && (origin_x - self.last_bolt_x).abs() < 0.16 {
            origin_x = if origin_x < 0.5 {
                (origin_x + 0.24).clamp(0.14, 0.86)
            } else {
                (origin_x - 0.24).clamp(0.14, 0.86)
            };
        }
        self.last_bolt_x = origin_x;

        let end_x = (origin_x + self.rng.range(-0.18, 0.18)).clamp(0.08, 0.92);
        let end_y = self.rng.range(0.58, 0.90);
        let (trunk, trunk_count) =
            Self::subdivide_chain((origin_x, 0.0), (end_x, end_y), 4, 0.065, &mut self.rng);
        let trunk_segs = trunk_count - 1;
        self.bolt_origin = trunk[0];
        self.bolt_mid = trunk[6];

        for i in 0..trunk_segs {
            let t0 = i as f32 / trunk_segs as f32;
            let t1 = (i + 1) as f32 / trunk_segs as f32;
            self.bolt_segments.push(BoltSegment {
                x0: trunk[i].0,
                y0: trunk[i].1,
                x1: trunk[i + 1].0,
                y1: trunk[i + 1].1,
                w0: 1.0 - 0.58 * t0,
                w1: 1.0 - 0.58 * t1,
                reveal_start: t0,
                reveal_end: t1,
                is_branch: false,
            });
        }

        let branch_count = 2 + (self.rng.next_u64() % 3) as usize;
        let twig_branches = 1 + (self.rng.next_u64() % 2) as usize;
        let initial_dir: f32 = if self.rng.next_u64() % 2 == 0 {
            1.0
        } else {
            -1.0
        };

        for b in 0..branch_count {
            let band_start = 3 + (b * 9) / branch_count;
            let band_end = (3 + ((b + 1) * 9) / branch_count)
                .saturating_sub(1)
                .max(band_start);
            let span = band_end - band_start + 1;
            let idx = band_start + (self.rng.next_u64() as usize % span);
            let dir = if b % 2 == 0 {
                initial_dir
            } else {
                -initial_dir
            };

            let base_pt = trunk[idx];
            let base_t = idx as f32 / trunk_segs as f32;
            let br_end_x = (base_pt.0 + dir * self.rng.range(0.06, 0.16)).clamp(0.03, 0.97);
            let br_end_y = (base_pt.1 + self.rng.range(0.14, 0.30)).min(0.96);
            let (br_pts, br_count) =
                Self::subdivide_chain(base_pt, (br_end_x, br_end_y), 3, 0.032, &mut self.rng);
            let br_segs = br_count - 1;
            let w_start = 0.56 * (1.0 - 0.35 * base_t);
            let w_end = 0.14;

            for j in 0..br_segs {
                let u0 = j as f32 / br_segs as f32;
                let u1 = (j + 1) as f32 / br_segs as f32;
                let rs = (base_t + u0 * 0.28).min(1.0);
                let re = (base_t + u1 * 0.28).min(1.0);
                self.bolt_segments.push(BoltSegment {
                    x0: br_pts[j].0,
                    y0: br_pts[j].1,
                    x1: br_pts[j + 1].0,
                    y1: br_pts[j + 1].1,
                    w0: w_start + (w_end - w_start) * u0,
                    w1: w_start + (w_end - w_start) * u1,
                    reveal_start: rs,
                    reveal_end: re,
                    is_branch: true,
                });
            }

            if b < twig_branches {
                let twig_idx = 3 + (self.rng.next_u64() as usize % 2);
                let twig_base = br_pts[twig_idx];
                let twig_base_t = (base_t + (twig_idx as f32 / br_segs as f32) * 0.28).min(0.95);
                let tw_end_x = (twig_base.0 + dir * self.rng.range(0.03, 0.08)).clamp(0.03, 0.97);
                let tw_end_y = (twig_base.1 + self.rng.range(0.05, 0.11)).min(0.97);
                let (tw_pts, tw_count) =
                    Self::subdivide_chain(twig_base, (tw_end_x, tw_end_y), 2, 0.015, &mut self.rng);
                let tw_segs = tw_count - 1;

                for k in 0..tw_segs {
                    let v0 = k as f32 / tw_segs as f32;
                    let v1 = (k + 1) as f32 / tw_segs as f32;
                    let rs = (twig_base_t + v0 * 0.14).min(1.0);
                    let re = (twig_base_t + v1 * 0.14).min(1.0);
                    self.bolt_segments.push(BoltSegment {
                        x0: tw_pts[k].0,
                        y0: tw_pts[k].1,
                        x1: tw_pts[k + 1].0,
                        y1: tw_pts[k + 1].1,
                        w0: 0.26 + (0.08 - 0.26) * v0,
                        w1: 0.26 + (0.08 - 0.26) * v1,
                        reveal_start: rs,
                        reveal_end: re,
                        is_branch: true,
                    });
                }
            }
        }
    }

    fn push_tapered_segment(
        builder: &mut PathBuilder,
        p0: Point<Pixels>,
        p1: Point<Pixels>,
        hw0: f32,
        hw1: f32,
    ) {
        let dx = (p1.x - p0.x).as_f32();
        let dy = (p1.y - p0.y).as_f32();
        let len = (dx * dx + dy * dy).sqrt();
        if len < 0.1 || (hw0 <= 0.05 && hw1 <= 0.05) {
            return;
        }
        let ux = dx / len;
        let uy = dy / len;
        let nx = -uy;
        let ny = ux;
        let cap0 = hw0 * 0.42;
        let cap1 = hw1 * 0.42;
        let sx0 = p0.x.as_f32() - ux * cap0;
        let sy0 = p0.y.as_f32() - uy * cap0;
        let sx1 = p1.x.as_f32() + ux * cap1;
        let sy1 = p1.y.as_f32() + uy * cap1;

        builder.move_to(point(px(sx0 + nx * hw0), px(sy0 + ny * hw0)));
        builder.line_to(point(px(sx1 + nx * hw1), px(sy1 + ny * hw1)));
        builder.line_to(point(px(sx1 - nx * hw1), px(sy1 - ny * hw1)));
        builder.line_to(point(px(sx0 - nx * hw0), px(sy0 - ny * hw0)));
        builder.close();
    }

    fn paint_bolt_pass(
        &self,
        bounds: Bounds<Pixels>,
        reveal: f32,
        base_hw: f32,
        width_mult: f32,
        branch_only: bool,
        color: Hsla,
        window: &mut Window,
    ) {
        if color.a <= 0.002 {
            return;
        }
        let w = bounds.size.width.as_f32();
        let h = bounds.size.height.as_f32();
        let mut builder = PathBuilder::fill();
        let mut any = false;

        for seg in &self.bolt_segments {
            if seg.is_branch != branch_only || reveal <= seg.reveal_start {
                continue;
            }
            let span = (seg.reveal_end - seg.reveal_start).max(1e-4);
            let frac = ((reveal - seg.reveal_start) / span).clamp(0.0, 1.0);
            let x1 = seg.x0 + (seg.x1 - seg.x0) * frac;
            let y1 = seg.y0 + (seg.y1 - seg.y0) * frac;
            let w1 = seg.w0 + (seg.w1 - seg.w0) * frac;

            let p0 = point(
                bounds.left() + px(seg.x0 * w),
                bounds.top() + px(seg.y0 * h),
            );
            let p1 = point(bounds.left() + px(x1 * w), bounds.top() + px(y1 * h));
            Self::push_tapered_segment(
                &mut builder,
                p0,
                p1,
                seg.w0 * base_hw * width_mult,
                w1 * base_hw * width_mult,
            );
            any = true;
        }

        if any {
            if let Ok(path) = builder.build() {
                window.paint_path(path, color);
            }
        }
    }

    fn paint_lightning(&self, bounds: Bounds<Pixels>, dark: bool, flash: f32, window: &mut Window) {
        if self.bolt_segments.is_empty() || flash <= 0.002 {
            return;
        }
        let w = bounds.size.width.as_f32();
        let h = bounds.size.height.as_f32();
        let min_dim = w.min(h);
        let scale = (min_dim / 900.0).clamp(0.75, 1.35);
        let base_hw = 1.65 * scale;
        let reveal = (self.flash_elapsed / LEADER_REVEAL_DURATION).clamp(0.0, 1.0);
        let hue = self.flash_tint.map(|c| c.h).unwrap_or(210. / 360.);

        // Localized cloud-break glow near the strike origin and upper-mid scatter.
        let (origin_glow, mid_glow) = if dark {
            (
                hsla(hue, 0.72, 0.76, 0.24 * flash),
                hsla(hue, 0.68, 0.72, 0.11 * flash),
            )
        } else {
            (
                hsla(hue, 0.62, 0.56, 0.14 * flash),
                hsla(hue, 0.58, 0.52, 0.07 * flash),
            )
        };
        paint_ambient_blob(
            point(
                bounds.left() + px(self.bolt_origin.0 * w),
                bounds.top() + px(self.bolt_origin.1 * h),
            ),
            min_dim * 0.12,
            origin_glow,
            min_dim * 0.16,
            window,
        );
        paint_ambient_blob(
            point(
                bounds.left() + px(self.bolt_mid.0 * w),
                bounds.top() + px(self.bolt_mid.1 * h),
            ),
            min_dim * 0.07,
            mid_glow,
            min_dim * 0.13,
            window,
        );

        let branch_flash = flash.powf(1.35) * 0.78;
        let passes = [(true, branch_flash), (false, flash)];
        for (branch_only, a) in passes {
            let (outer, mid, core) = if dark {
                (
                    hsla(hue, 0.82, 0.66, 0.14 * a),
                    hsla(hue, 0.85, 0.80, 0.38 * a),
                    hsla(hue, 0.32, 0.98, 0.96 * a),
                )
            } else {
                (
                    hsla(hue, 0.70, 0.48, 0.13 * a),
                    hsla(hue, 0.78, 0.44, 0.42 * a),
                    hsla(hue, 0.28, 0.96, 0.92 * a),
                )
            };
            self.paint_bolt_pass(bounds, reveal, base_hw, 5.5, branch_only, outer, window);
            self.paint_bolt_pass(bounds, reveal, base_hw, 2.6, branch_only, mid, window);
            self.paint_bolt_pass(bounds, reveal, base_hw, 1.0, branch_only, core, window);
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
            if self.flash_elapsed >= LIGHTNING_DURATION {
                self.flash_active = false;
                self.flash_elapsed = 0.0;
                self.flash_tint = None;
                self.bolt_segments.clear();
            }
        } else {
            self.next_natural_flash -= dt * (0.7 + 0.6 * intensity);
            if self.next_natural_flash <= 0.0 {
                self.spawn_bolt(None);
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
            hsla(214. / 360., 0.55, 0.36, 0.09)
        } else {
            hsla(212. / 360., 0.36, 0.52, 0.06)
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
            hsla(206. / 360., 0.60, 0.84, 0.32)
        } else {
            hsla(215. / 360., 0.42, 0.34, 0.28)
        };

        Self::paint_layer(
            &self.far,
            active_count(self.far.len(), intensity),
            bounds,
            0.45,
            far_color,
            window,
        );
        if flash > 0.002 && !ctx.static_eco {
            self.paint_lightning(bounds, dark, flash, window);
        }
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
                hsla(205. / 360., 0.55, 0.88, 0.32)
            } else {
                hsla(215. / 360., 0.40, 0.36, 0.30)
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
    }

    fn trigger_easter_egg(&mut self, accent: Hsla) {
        self.spawn_bolt(Some(accent));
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
        assert!(scene.bolt_segments.is_empty());

        scene.trigger_easter_egg(hsla(0.55, 0.8, 0.6, 1.0));
        assert!(!scene.bolt_segments.is_empty());
        let trunk: Vec<_> = scene
            .bolt_segments
            .iter()
            .filter(|s| !s.is_branch)
            .collect();
        let branches: Vec<_> = scene.bolt_segments.iter().filter(|s| s.is_branch).collect();
        assert!(!trunk.is_empty());
        assert!(!branches.is_empty());
        assert_eq!(trunk[0].y0, 0.0);
        assert!(trunk.last().unwrap().y1 > 0.5);
        for seg in &scene.bolt_segments {
            assert!(seg.x0.is_finite() && seg.y0.is_finite());
            assert!(seg.x1.is_finite() && seg.y1.is_finite());
            assert!((0.0..=1.0).contains(&seg.x0));
            assert!((0.0..=1.0).contains(&seg.y0));
            assert!((0.0..=1.0).contains(&seg.x1));
            assert!((0.0..=1.0).contains(&seg.y1));
            assert!(seg.w0 > 0.0 && seg.w1 > 0.0);
        }

        scene.update(0.033, &cfg);
        assert!(scene.flash_intensity() > 0.5);

        for _ in 0..20 {
            scene.update(0.033, &cfg);
        }
        assert_eq!(scene.flash_intensity(), 0.0);
        assert!(scene.bolt_segments.is_empty());

        for drop in scene.far.iter().chain(&scene.mid).chain(&scene.near) {
            assert!(drop.x.is_finite() && drop.y.is_finite());
            assert!((-0.1..=1.15).contains(&drop.x));
            assert!((-0.1..=1.15).contains(&drop.y));
        }
    }

    #[test]
    fn rain_natural_lightning_spawns_distinct_forked_bolts() {
        let mut scene = RainScene::new();
        scene.resize(size(px(1440.), px(900.)));
        let cfg = AtmosphereConfig {
            preset: AtmospherePreset::Rain,
            intensity: 0.7,
            static_eco: false,
        };

        let mut spawned_first = false;
        for _ in 0..400 {
            scene.update(0.05, &cfg);
            if scene.flash_intensity() > 0.0 {
                spawned_first = true;
                break;
            }
        }
        assert!(spawned_first);
        assert!(scene.flash_tint.is_none());
        assert!(scene.bolt_segments.iter().any(|s| !s.is_branch));
        assert!(scene.bolt_segments.iter().any(|s| s.is_branch));
        for seg in &scene.bolt_segments {
            assert!((0.0..=1.0).contains(&seg.x0) && (0.0..=1.0).contains(&seg.y0));
            assert!((0.0..=1.0).contains(&seg.x1) && (0.0..=1.0).contains(&seg.y1));
        }
        let first_x = scene.bolt_origin.0;

        for _ in 0..20 {
            scene.update(0.05, &cfg);
        }
        assert_eq!(scene.flash_intensity(), 0.0);

        let mut spawned_second = false;
        for _ in 0..400 {
            scene.update(0.05, &cfg);
            if scene.flash_intensity() > 0.0 {
                spawned_second = true;
                break;
            }
        }
        assert!(spawned_second);
        assert!(scene.bolt_segments.iter().any(|s| !s.is_branch));
        assert!(scene.bolt_segments.iter().any(|s| s.is_branch));
        assert!((scene.bolt_origin.0 - first_x).abs() >= 0.01);
    }

    #[test]
    fn rain_flash_curve_has_dual_peak_and_zero_at_boundaries() {
        let mut scene = RainScene::new();
        scene.trigger_easter_egg(hsla(0.55, 0.8, 0.6, 1.0));
        assert_eq!(scene.flash_intensity(), 0.0);

        scene.flash_elapsed = 0.03;
        assert!(scene.flash_intensity() > 0.9);

        scene.flash_elapsed = 0.15;
        assert!(scene.flash_intensity() < 0.4);

        scene.flash_elapsed = 0.20;
        assert!(scene.flash_intensity() > 0.7);

        scene.flash_elapsed = LIGHTNING_DURATION;
        assert_eq!(scene.flash_intensity(), 0.0);
    }
}
