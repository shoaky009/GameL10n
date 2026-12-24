//! Local window preferences, independent of the selected game data directory.

use gamel10n_core::projects::application_directory;
use gamel10n_translation::files::{FileError, read_json, write_json};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
};

const UI_STATE_FILENAME: &str = "ui-state.json";
const DEFAULT_FRAME_WIDTH: f64 = 16.0;
const DEFAULT_FRAME_HEIGHT: f64 = 39.0;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Geometry {
    pub x: i32,
    pub y: i32,
    // Logical client dimensions keep the interface size stable across DPI changes.
    pub width: f64,
    pub height: f64,
    pub maximized: bool,
}

impl Geometry {
    fn valid(&self) -> bool {
        self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.0
            && self.height > 0.0
            && self.width <= f64::from(f32::MAX)
            && self.height <= f64::from(f32::MAX)
    }

    fn fit(&self, monitors: &[Monitor], primary: usize, frame: [f64; 2]) -> Self {
        let overlap = |monitor: &Monitor| {
            let right = f64::from(self.x) + (self.width + frame[0]) * monitor.scale;
            let bottom = f64::from(self.y) + (self.height + frame[1]) * monitor.scale;
            (right.min(monitor.right()) - f64::from(self.x.max(monitor.x))).max(0.0)
                * (bottom.min(monitor.bottom()) - f64::from(self.y.max(monitor.y))).max(0.0)
        };
        let Some(monitor) = monitors
            .iter()
            .max_by(|left, right| overlap(left).total_cmp(&overlap(right)))
        else {
            return *self;
        };
        let visible = overlap(monitor) > 0.0;
        let monitor = if visible {
            monitor
        } else {
            monitors.get(primary).unwrap_or(monitor)
        };
        let width = self
            .width
            .min((f64::from(monitor.width) / monitor.scale - frame[0]).max(1.0));
        let height = self
            .height
            .min((f64::from(monitor.height) / monitor.scale - frame[1]).max(1.0));
        let outer_width = (width + frame[0]) * monitor.scale;
        let outer_height = (height + frame[1]) * monitor.scale;
        let x = if visible {
            f64::from(self.x)
        } else {
            f64::from(monitor.x) + (f64::from(monitor.width) - outer_width) / 2.0
        };
        let y = if visible {
            f64::from(self.y)
        } else {
            f64::from(monitor.y) + (f64::from(monitor.height) - outer_height) / 2.0
        };
        Self {
            x: x.clamp(
                f64::from(monitor.x),
                (monitor.right() - outer_width).max(f64::from(monitor.x)),
            )
            .round() as i32,
            y: y.clamp(
                f64::from(monitor.y),
                (monitor.bottom() - outer_height).max(f64::from(monitor.y)),
            )
            .round() as i32,
            width,
            height,
            ..*self
        }
    }
}

struct Monitor {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale: f64,
}

impl Monitor {
    fn work_area(screen: &cpui::Monitor) -> Self {
        let scale = f64::from(screen.scale.max(1.0));
        let area = screen.work_area;
        Self {
            x: (f64::from(area.x) * scale).round() as i32,
            y: (f64::from(area.y) * scale).round() as i32,
            width: (f64::from(area.w) * scale).round().max(1.0) as u32,
            height: (f64::from(area.h) * scale).round().max(1.0) as u32,
            scale,
        }
    }

    fn right(&self) -> f64 {
        f64::from(self.x) + f64::from(self.width)
    }
    fn bottom(&self) -> f64 {
        f64::from(self.y) + f64::from(self.height)
    }
}

#[derive(Clone)]
pub struct WindowState {
    path: PathBuf,
    // The UI and the caller saving after cpui::run share the last geometry on one thread.
    geometry: Rc<Cell<Option<Geometry>>>,
    restored: bool,
}

impl WindowState {
    pub fn load_default() -> Self {
        Self::at(application_directory().join(UI_STATE_FILENAME))
    }

    pub(crate) fn at(path: PathBuf) -> Self {
        let saved = load(&path);
        Self {
            path,
            geometry: Rc::new(Cell::new(saved)),
            restored: false,
        }
    }

    pub fn apply_to_options(&self, mut options: cpui::Options) -> cpui::Options {
        if let Some(geometry) = self.geometry.get() {
            options = options
                .size(geometry.width as f32, geometry.height as f32)
                .maximized(geometry.maximized);
        }
        options
    }

    fn restore(&self, current: Geometry, monitors: &[Monitor], primary: usize) -> Option<Geometry> {
        if monitors.is_empty() {
            return None;
        }
        let initial = self.geometry.get().unwrap_or(current);
        let fitted = initial.fit(
            monitors,
            primary,
            [DEFAULT_FRAME_WIDTH, DEFAULT_FRAME_HEIGHT],
        );
        self.geometry.set(Some(fitted));
        (fitted != current).then_some(fitted)
    }

    pub fn sync_from_ui(&mut self, ui: &mut cpui::Ui<'_>) {
        let (width, height) = ui.window_size();
        let scale = f64::from(ui.scale_factor().max(1.0));
        let (x, y) = ui
            .window_position()
            .map(|(px, py)| {
                (
                    (f64::from(px) * scale).round() as i32,
                    (f64::from(py) * scale).round() as i32,
                )
            })
            .unwrap_or_else(|| self.geometry.get().map_or((0, 0), |g| (g.x, g.y)));
        let current = Geometry {
            x,
            y,
            width: f64::from(width),
            height: f64::from(height),
            maximized: ui.window_maximized(),
        };
        if self.restored {
            let mut saved = self.geometry.get();
            let minimized = width <= 0.0 || height <= 0.0;
            record(&mut saved, current, minimized);
            self.geometry.set(saved);
            return;
        }

        self.restored = true;
        let screens = ui.monitors();
        let primary = screens
            .iter()
            .position(|screen| screen.primary)
            .unwrap_or(0);
        let monitors: Vec<_> = screens.iter().map(Monitor::work_area).collect();
        if let Some(fitted) = self.restore(current, &monitors, primary) {
            ui.set_window_position(
                (f64::from(fitted.x) / scale) as f32,
                (f64::from(fitted.y) / scale) as f32,
            );
            ui.set_window_size(fitted.width as f32, fitted.height as f32);
            ui.set_window_maximized(fitted.maximized);
        }
    }

    pub fn save(&self) -> Result<(), FileError> {
        if let Some(geometry) = self.geometry.get() {
            write_json(&self.path, &geometry)?;
        }
        Ok(())
    }
}

fn load(path: &Path) -> Option<Geometry> {
    read_json::<Geometry>(path).ok().filter(Geometry::valid)
}

fn record(saved: &mut Option<Geometry>, current: Geometry, minimized: bool) {
    if minimized || !current.valid() {
        return;
    }
    if current.maximized {
        if let Some(saved) = saved {
            saved.maximized = true;
        }
    } else {
        *saved = Some(current);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geometry() -> Geometry {
        Geometry {
            x: 120,
            y: 80,
            width: 1420.0,
            height: 900.0,
            maximized: false,
        }
    }

    fn monitor(x: i32, y: i32, width: u32, height: u32, scale: f64) -> Monitor {
        Monitor {
            x,
            y,
            width,
            height,
            scale,
        }
    }

    #[test]
    fn visible_geometry_and_negative_monitor_positions_are_preserved() {
        let saved = Geometry {
            x: -1800,
            y: 100,
            ..geometry()
        };
        let monitors = [
            monitor(0, 0, 2560, 1440, 1.0),
            monitor(-1920, 0, 1920, 1080, 1.0),
        ];
        assert_eq!(saved.fit(&monitors, 0, [16.0, 39.0]), saved);
    }

    #[test]
    fn disconnected_monitor_returns_the_window_to_the_primary_monitor() {
        let saved = Geometry {
            x: 4000,
            y: -1500,
            ..geometry()
        };
        let fitted = saved.fit(&[monitor(0, 0, 1920, 1080, 1.0)], 0, [16.0, 39.0]);
        assert_eq!(
            (fitted.x, fitted.y, fitted.width, fitted.height),
            (242, 71, 1420.0, 900.0)
        );
    }

    #[test]
    fn higher_dpi_and_smaller_resolution_limit_the_restored_geometry() {
        let saved = Geometry {
            x: 1700,
            y: 900,
            ..geometry()
        };
        let fitted = saved.fit(&[monitor(0, 0, 1920, 1080, 1.5)], 0, [16.0, 40.0]);
        assert_eq!(
            (fitted.x, fitted.y, fitted.width, fitted.height),
            (0, 0, 1264.0, 680.0)
        );
    }

    #[test]
    fn maximized_and_minimized_windows_keep_the_normal_geometry() {
        let normal = geometry();
        let mut saved = Some(normal);
        record(
            &mut saved,
            Geometry {
                x: 0,
                y: 0,
                width: 1920.0,
                height: 1080.0,
                maximized: true,
            },
            false,
        );
        record(
            &mut saved,
            Geometry {
                x: -32000,
                y: -32000,
                width: 0.0,
                height: 0.0,
                maximized: false,
            },
            true,
        );
        assert_eq!(
            saved,
            Some(Geometry {
                maximized: true,
                ..normal
            })
        );
        record(&mut saved, normal, false);
        assert_eq!(saved, Some(normal));
    }

    #[test]
    fn window_state_round_trips_without_other_settings() {
        let root = tempfile::tempdir().unwrap();
        let state = WindowState::at(root.path().join("ui-state.json"));
        state.geometry.set(Some(geometry()));
        state.save().unwrap();
        assert_eq!(read_json::<Geometry>(&state.path).unwrap(), geometry());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn restored_window_position_is_saved_on_exit() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("ui-state.json");
        let saved = Geometry {
            x: 4000,
            y: -1500,
            ..geometry()
        };
        write_json(&path, &saved).unwrap();
        let state = WindowState::at(path.clone());
        let window = state.clone();
        let fitted = window
            .restore(geometry(), &[monitor(0, 0, 1920, 1080, 1.0)], 0)
            .unwrap();
        assert_eq!((fitted.x, fitted.y), (242, 71));
        state.save().unwrap();
        assert_eq!(load(&path), Some(fitted));
    }

    #[test]
    fn first_launch_fits_the_default_window_to_the_work_area() {
        let root = tempfile::tempdir().unwrap();
        let state = WindowState::at(root.path().join("ui-state.json"));
        let work_area = [monitor(0, 0, 2304, 1338, 2.0)];
        let fitted = state.restore(geometry(), &work_area, 0).unwrap();
        assert_eq!(
            (fitted.x, fitted.y, fitted.width, fitted.height),
            (0, 0, 1136.0, 630.0)
        );
        assert_eq!(state.restore(fitted, &work_area, 0), None);
    }

    #[test]
    fn missing_corrupt_and_invalid_window_state_use_defaults() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("ui-state.json");
        assert!(load(&path).is_none());
        std::fs::write(&path, b"{\"x\":120,").unwrap();
        assert!(load(&path).is_none());
        for width in [0.0, -1.0, f64::MAX] {
            write_json(
                &path,
                &Geometry {
                    width,
                    ..geometry()
                },
            )
            .unwrap();
            assert!(load(&path).is_none());
        }
    }
}
