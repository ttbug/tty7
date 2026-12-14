use gpui::{
    BorderStyle, Bounds, BoxShadow, Corners, Edges, Hsla, PathBuilder, Pixels, Point, Size, Window,
    fill, point, px, quad, size,
};

use super::AtmosphereConfig;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SceneTone {
    Dark,
    Light,
}

impl SceneTone {
    pub fn from_dark(dark: bool) -> Self {
        if dark { Self::Dark } else { Self::Light }
    }

    pub fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SceneRenderContext {
    pub tone: SceneTone,
    pub intensity: f32,
    #[allow(dead_code)]
    pub static_eco: bool,
}

pub trait AtmosphereScene: Send + 'static {
    fn resize(&mut self, size: Size<Pixels>);
    fn update(&mut self, dt: f32, config: &AtmosphereConfig);
    fn paint(&self, bounds: Bounds<Pixels>, ctx: &SceneRenderContext, window: &mut Window);
    fn trigger_easter_egg(&mut self, accent: Hsla);
}

/// Minimal deterministic xorshift64* PRNG so the atmosphere module requires no
/// external random-number crate.
#[derive(Clone, Debug)]
pub(super) struct Rng(u64);

impl Rng {
    pub(super) fn new(seed: u64) -> Self {
        Self(if seed == 0 {
            0x9e37_79b9_7f4a_7c15
        } else {
            seed
        })
    }

    pub(super) fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// Returns a uniform float in `[0.0, 1.0)`.
    pub(super) fn next_f32(&mut self) -> f32 {
        let bits = (self.next_u64() >> 40) as u32;
        (bits as f32) / ((1u32 << 24) as f32)
    }

    pub(super) fn range(&mut self, min: f32, max: f32) -> f32 {
        min + (max - min) * self.next_f32()
    }
}

/// Compute how many particles out of a pre-allocated pool are active for the
/// current intensity (`0.2..=1.0`), avoiding runtime heap allocations.
pub(super) fn active_count(max_len: usize, intensity: f32) -> usize {
    if max_len == 0 {
        return 0;
    }
    let ratio = intensity.clamp(0.2, 1.0);
    ((max_len as f32 * ratio).round() as usize).clamp(1, max_len)
}

/// Append a slanted parallelogram into a shared `PathBuilder::fill()` so an
/// entire depth layer draws in a single `window.paint_path` call.
pub(super) fn push_slanted_quad(
    builder: &mut PathBuilder,
    origin: Point<Pixels>,
    dx: f32,
    dy: f32,
    half_width: f32,
) {
    let hw = px(half_width);
    let dx = px(dx);
    let dy = px(dy);
    builder.move_to(point(origin.x - hw, origin.y));
    builder.line_to(point(origin.x + hw, origin.y));
    builder.line_to(point(origin.x + dx + hw, origin.y + dy));
    builder.line_to(point(origin.x + dx - hw, origin.y + dy));
    builder.close();
}

/// Paint a circular soft glow using GPUI's native analytical Gaussian shadow
/// shader plus a crisp core quad.
pub(super) fn paint_glow_orb(
    center: Point<Pixels>,
    radius: f32,
    core: Hsla,
    glow: Hsla,
    blur: f32,
    window: &mut Window,
) {
    if radius <= 0. || (core.a <= 0.001 && glow.a <= 0.001) {
        return;
    }
    let d = radius * 2.;
    let rect = Bounds::new(
        point(center.x - px(radius), center.y - px(radius)),
        size(px(d), px(d)),
    );
    let radii = Corners::all(px(radius));
    if glow.a > 0.001 && blur > 0. {
        let shadow = BoxShadow::new(px(0.), px(0.), glow).blur_radius(px(blur));
        window.paint_drop_shadows(rect, radii, std::slice::from_ref(&shadow));
    }
    if core.a > 0.001 {
        window.paint_quad(fill(rect, core).corner_radii(radii));
    }
}

/// Paint a large soft radial blob without hard edges using `paint_drop_shadows`.
pub(super) fn paint_ambient_blob(
    center: Point<Pixels>,
    radius: f32,
    color: Hsla,
    blur: f32,
    window: &mut Window,
) {
    if radius <= 0. || color.a <= 0.001 {
        return;
    }
    let d = radius * 2.;
    let rect = Bounds::new(
        point(center.x - px(radius), center.y - px(radius)),
        size(px(d), px(d)),
    );
    let shadow = BoxShadow::new(px(0.), px(0.), color).blur_radius(px(blur));
    window.paint_drop_shadows(
        rect,
        Corners::all(px(radius)),
        std::slice::from_ref(&shadow),
    );
}

/// Paint a hollow elliptical ripple ring via GPUI's SDF rounded quad border.
pub(super) fn paint_hollow_ellipse(
    center: Point<Pixels>,
    rx: f32,
    ry: f32,
    border_color: Hsla,
    border_w: f32,
    window: &mut Window,
) {
    if rx <= 0.5 || ry <= 0.5 || border_color.a <= 0.001 {
        return;
    }
    let rect = Bounds::new(
        point(center.x - px(rx), center.y - px(ry)),
        size(px(rx * 2.), px(ry * 2.)),
    );
    window.paint_quad(quad(
        rect,
        Corners::all(px(ry)),
        gpui::transparent_black(),
        Edges::all(px(border_w)),
        border_color,
        BorderStyle::Solid,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rng_is_deterministic_and_within_bounds() {
        let mut a = Rng::new(42);
        let mut b = Rng::new(42);
        for _ in 0..200 {
            assert_eq!(a.next_u64(), b.next_u64());
            let v = a.range(-5.0, 12.5);
            let _ = b.range(-5.0, 12.5);
            assert!((-5.0..=12.5).contains(&v));
        }
    }

    #[test]
    fn active_count_clamps_within_pool() {
        assert_eq!(active_count(0, 0.5), 0);
        assert_eq!(active_count(200, 0.2), 40);
        assert_eq!(active_count(200, 1.0), 200);
        assert_eq!(active_count(200, 5.0), 200);
        assert_eq!(active_count(3, 0.1), 1);
    }
}
