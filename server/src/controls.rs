use std::sync::Arc;

use tokio::sync::RwLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Home,
    Controls,
    Schedule,
}

impl Page {
    pub fn from_nav_id(id: &str) -> Option<Self> {
        match id {
            "nav:home" => Some(Self::Home),
            "nav:controls" => Some(Self::Controls),
            "nav:schedule" => Some(Self::Schedule),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Controls => "controls",
            Self::Schedule => "schedule",
        }
    }
}

#[derive(Debug, Clone)]
pub struct LightDevice {
    pub id: String,
    pub name: String,
    pub is_on: bool,
    pub brightness: u8, // 0..=100
}

#[derive(Debug, Clone)]
pub struct ScenePreset {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct ControlState {
    pub lights: Vec<LightDevice>,
    pub scenes: Vec<ScenePreset>,
    pub active_scene: Option<String>,
    pub is_demo: bool,
}

pub type SharedControls = Arc<RwLock<ControlState>>;

impl ControlState {
    /// Local stateful smart-home controls used when Home Assistant is not yet configured.
    pub fn demo_default() -> Self {
        Self {
            lights: vec![
                LightDevice {
                    id: "light.desk_lamp".to_string(),
                    name: "Desk lamp".to_string(),
                    is_on: true,
                    brightness: 72,
                },
                LightDevice {
                    id: "light.monitor_bar".to_string(),
                    name: "Monitor bar".to_string(),
                    is_on: true,
                    brightness: 85,
                },
                LightDevice {
                    id: "light.overhead".to_string(),
                    name: "Overhead".to_string(),
                    is_on: false,
                    brightness: 60,
                },
            ],
            scenes: vec![
                ScenePreset {
                    id: "scene.focus".to_string(),
                    name: "Focus".to_string(),
                },
                ScenePreset {
                    id: "scene.evening".to_string(),
                    name: "Evening".to_string(),
                },
                ScenePreset {
                    id: "scene.all_off".to_string(),
                    name: "All off".to_string(),
                },
            ],
            active_scene: None,
            is_demo: true,
        }
    }

    /// Handles a tap on a light toggle (`toggle:<id>`) or scene (`scene:<id>`).
    /// Returns `true` if state changed.
    pub fn handle_tap(&mut self, control_id: &str) -> bool {
        if let Some(light_id) = control_id.strip_prefix("toggle:") {
            if let Some(light) = self.lights.iter_mut().find(|l| l.id == light_id) {
                light.is_on = !light.is_on;
                if light.is_on && light.brightness == 0 {
                    light.brightness = 50;
                }
                self.active_scene = None;
                return true;
            }
        }

        if let Some(scene_id) = control_id.strip_prefix("scene:") {
            match scene_id {
                "scene.focus" => {
                    self.set_light("light.desk_lamp", true, 85);
                    self.set_light("light.monitor_bar", true, 100);
                    self.set_light("light.overhead", true, 70);
                    self.active_scene = Some(scene_id.to_string());
                    return true;
                }
                "scene.evening" => {
                    self.set_light("light.desk_lamp", true, 40);
                    self.set_light("light.monitor_bar", true, 30);
                    self.set_light("light.overhead", false, 60);
                    self.active_scene = Some(scene_id.to_string());
                    return true;
                }
                "scene.all_off" => {
                    for light in &mut self.lights {
                        light.is_on = false;
                    }
                    self.active_scene = Some(scene_id.to_string());
                    return true;
                }
                _ => {}
            }
        }

        false
    }

    /// Handles a brightness slider change (`slider:<id>`). Returns `true` if state changed.
    pub fn handle_slider(&mut self, control_id: &str, value: i32) -> bool {
        if let Some(light_id) = control_id.strip_prefix("slider:") {
            if let Some(light) = self.lights.iter_mut().find(|l| l.id == light_id) {
                let clamped = value.clamp(0, 100) as u8;
                let next_on = clamped > 0;
                if light.brightness == clamped && light.is_on == next_on {
                    return false;
                }
                light.brightness = clamped;
                light.is_on = next_on;
                self.active_scene = None;
                return true;
            }
        }
        false
    }

    fn set_light(&mut self, id: &str, is_on: bool, brightness: u8) {
        if let Some(light) = self.lights.iter_mut().find(|l| l.id == id) {
            light.is_on = is_on;
            light.brightness = brightness;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggles_lights_and_applies_scenes() {
        let mut state = ControlState::demo_default();
        assert!(state.lights[0].is_on);

        assert!(state.handle_tap("toggle:light.desk_lamp"));
        assert!(!state.lights[0].is_on);

        assert!(state.handle_tap("scene:scene.focus"));
        assert!(state.lights.iter().all(|l| l.is_on));
        assert_eq!(state.active_scene.as_deref(), Some("scene.focus"));

        assert!(state.handle_tap("scene:scene.all_off"));
        assert!(state.lights.iter().all(|l| !l.is_on));
    }

    #[test]
    fn slider_updates_brightness_and_power_state() {
        let mut state = ControlState::demo_default();
        assert!(state.handle_slider("slider:light.overhead", 45));
        let overhead = state.lights.iter().find(|l| l.id == "light.overhead").unwrap();
        assert!(overhead.is_on);
        assert_eq!(overhead.brightness, 45);

        assert!(state.handle_slider("slider:light.overhead", 0));
        let overhead = state.lights.iter().find(|l| l.id == "light.overhead").unwrap();
        assert!(!overhead.is_on);
        assert_eq!(overhead.brightness, 0);
    }
}
