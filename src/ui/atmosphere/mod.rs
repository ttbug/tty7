mod controller;
mod scene;
mod scenes;

pub use controller::{AtmosphereConfig, AtmosphereView};

use gpui::{Background, Hsla, linear_color_stop, linear_gradient};
use tty7_core::core::config::AtmospherePreset;

/// Subtle diagonal gradient used on the Appearance settings preset cards
/// (and as a very faint tint behind active atmosphere overlays).
pub fn preset_card_gradient(preset: AtmospherePreset, dark: bool) -> Background {
    let (a, b) = match (preset, dark) {
        (AtmospherePreset::Off, true) => (
            Hsla::from(gpui::rgb(0x1e2024)),
            Hsla::from(gpui::rgb(0x16181c)),
        ),
        (AtmospherePreset::Off, false) => (
            Hsla::from(gpui::rgb(0xf4f4f2)),
            Hsla::from(gpui::rgb(0xe8e8e4)),
        ),
        (AtmospherePreset::Rain, true) => (
            Hsla::from(gpui::rgb(0x152236)),
            Hsla::from(gpui::rgb(0x0d1522)),
        ),
        (AtmospherePreset::Rain, false) => (
            Hsla::from(gpui::rgb(0xd9e3ef)),
            Hsla::from(gpui::rgb(0xc3d1e2)),
        ),
        (AtmospherePreset::Snow, true) => (
            Hsla::from(gpui::rgb(0x1c2536)),
            Hsla::from(gpui::rgb(0x131a28)),
        ),
        (AtmospherePreset::Snow, false) => (
            Hsla::from(gpui::rgb(0xe3ebf5)),
            Hsla::from(gpui::rgb(0xcfdceb)),
        ),
        (AtmospherePreset::Starfall, true) => (
            Hsla::from(gpui::rgb(0x1a1832)),
            Hsla::from(gpui::rgb(0x0d0e1e)),
        ),
        (AtmospherePreset::Starfall, false) => (
            Hsla::from(gpui::rgb(0xe2e0f2)),
            Hsla::from(gpui::rgb(0xcecae6)),
        ),
        (AtmospherePreset::Firefly, true) => (
            Hsla::from(gpui::rgb(0x19281d)),
            Hsla::from(gpui::rgb(0x101a14)),
        ),
        (AtmospherePreset::Firefly, false) => (
            Hsla::from(gpui::rgb(0xe7edd8)),
            Hsla::from(gpui::rgb(0xd7e1bf)),
        ),
    };
    linear_gradient(135., linear_color_stop(a, 0.), linear_color_stop(b, 1.))
}

/// Non-destructive subtle tint layered over the window's existing background,
/// keeping user themes, wallpapers, and window opacity intact.
pub(super) fn subtle_overlay_gradient(preset: AtmospherePreset, dark: bool) -> Background {
    let (top, bottom) = match (preset, dark) {
        (AtmospherePreset::Off, _) => (gpui::transparent_black(), gpui::transparent_black()),
        (AtmospherePreset::Rain, true) => (
            gpui::hsla(214. / 360., 0.45, 0.16, 0.18),
            gpui::hsla(220. / 360., 0.42, 0.08, 0.06),
        ),
        (AtmospherePreset::Rain, false) => (
            gpui::hsla(212. / 360., 0.34, 0.56, 0.10),
            gpui::hsla(214. / 360., 0.25, 0.72, 0.04),
        ),
        (AtmospherePreset::Snow, true) => (
            gpui::hsla(215. / 360., 0.36, 0.22, 0.14),
            gpui::hsla(222. / 360., 0.30, 0.12, 0.05),
        ),
        (AtmospherePreset::Snow, false) => (
            gpui::hsla(212. / 360., 0.36, 0.68, 0.09),
            gpui::hsla(215. / 360., 0.28, 0.80, 0.03),
        ),
        (AtmospherePreset::Starfall, true) => (
            gpui::hsla(246. / 360., 0.42, 0.16, 0.18),
            gpui::hsla(228. / 360., 0.45, 0.08, 0.06),
        ),
        (AtmospherePreset::Starfall, false) => (
            gpui::hsla(242. / 360., 0.30, 0.62, 0.08),
            gpui::hsla(230. / 360., 0.24, 0.74, 0.03),
        ),
        (AtmospherePreset::Firefly, true) => (
            gpui::hsla(142. / 360., 0.32, 0.14, 0.15),
            gpui::hsla(95. / 360., 0.30, 0.09, 0.05),
        ),
        (AtmospherePreset::Firefly, false) => (
            gpui::hsla(84. / 360., 0.28, 0.64, 0.08),
            gpui::hsla(52. / 360., 0.30, 0.76, 0.03),
        ),
    };
    linear_gradient(
        135.,
        linear_color_stop(top, 0.),
        linear_color_stop(bottom, 1.),
    )
}
