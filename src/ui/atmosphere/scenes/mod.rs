pub mod firefly;
pub mod rain;
pub mod snow;
pub mod starfall;

use gpui::{Bounds, Hsla, Pixels, Size, Window};
use tty7_core::core::config::AtmospherePreset;

use super::AtmosphereConfig;
use super::scene::{AtmosphereScene, SceneRenderContext};

struct OffScene;

impl AtmosphereScene for OffScene {
    fn resize(&mut self, _size: Size<Pixels>) {}
    fn update(&mut self, _dt: f32, _config: &AtmosphereConfig) {}
    fn paint(&self, _bounds: Bounds<Pixels>, _ctx: &SceneRenderContext, _window: &mut Window) {}
    fn trigger_easter_egg(&mut self, _accent: Hsla) {}
}

pub fn build_scene(preset: AtmospherePreset) -> Box<dyn AtmosphereScene> {
    match preset {
        AtmospherePreset::Off => Box::new(OffScene),
        AtmospherePreset::Rain => Box::new(rain::RainScene::new()),
        AtmospherePreset::Snow => Box::new(snow::SnowScene::new()),
        AtmospherePreset::Starfall => Box::new(starfall::StarfallScene::new()),
        AtmospherePreset::Firefly => Box::new(firefly::FireflyScene::new()),
    }
}
