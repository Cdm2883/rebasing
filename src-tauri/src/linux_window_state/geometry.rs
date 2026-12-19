use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Size(pub(super) u32, pub(super) u32);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Mode {
    pub(super) maximized: bool,
    pub(super) fullscreen: bool,
    pub(super) minimized: bool,
}

impl Mode {
    pub(super) fn normal(self) -> bool {
        !self.maximized && !self.fullscreen && !self.minimized
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ModeHistory(pub(super) Mode);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NormalTransition {
    Stable,
    WaitForResize,
    Restore,
}

impl ModeHistory {
    pub(super) fn observe(&mut self, current: Mode, can_restore: bool) -> NormalTransition {
        let returned = !self.0.normal() && current.normal();
        if returned && !can_restore {
            return NormalTransition::WaitForResize;
        }
        self.0 = current;
        if returned { NormalTransition::Restore } else { NormalTransition::Stable }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Limits {
    pub(super) min: (f64, f64),
    pub(super) max: (Option<f64>, Option<f64>),
}

impl Limits {
    pub(super) fn in_work_area(self, area: Option<Size>, scale: f64) -> Self {
        let Some(Size(width, height)) = area.filter(|s| s.0 > 0 && s.1 > 0) else { return self };
        Self {
            max: (
                Some(self.max.0.unwrap_or(f64::INFINITY).min((f64::from(width) / scale).floor())),
                Some(self.max.1.unwrap_or(f64::INFINITY).min((f64::from(height) / scale).floor())),
            ),
            ..self
        }
    }
}

pub(super) fn restore_size(saved: Size, scale: f64, limits: Limits) -> Size {
    let dimension = |pixels: u32, min: f64, max: Option<f64>| {
        let logical = (f64::from(pixels) / scale).max(min).max(1.0);
        // gtk_window_resize takes integer logical dimensions.
        (logical.min(max.unwrap_or(f64::INFINITY).max(min)).round() * scale).round() as u32
    };
    Size(dimension(saved.0, limits.min.0, limits.max.0), dimension(saved.1, limits.min.1, limits.max.1))
}

/// The share of the work area whose excess maximizes a window on its first map
/// (Mutter `window-private.h`, `MAX_UNMAXIMIZED_WINDOW_AREA`).
pub(super) const MAX_UNMAXIMIZED_AREA: f64 = 0.8;

/// The first-map size hint and the scale to request it at, for a window whose
/// output the compositor picks (Wayland has no primary monitor and assigns the
/// output, and its scale, only after mapping). Mutter maximizes a window whose
/// first mapped area exceeds `MAX_UNMAXIMIZED_AREA` of its work area, so convert
/// the saved pixels with the largest output scale — the fewest logical points —
/// and shrink them proportionally when their mapped area would exceed the
/// tightest output's share. The whole logical points keep the mapped area at or
/// under the share once GTK maps its integer size (rounding could tip a shrunk
/// hint back over it). `None` when no output is known: mapped geometry is
/// authoritative and the caller keeps its configured size.
pub(super) fn compositor_first_map_hint(saved: Size, limits: Limits, outputs: &[(f64, Size)]) -> Option<(Size, f64)> {
    let scale = outputs.iter().map(|output| output.0).reduce(f64::max)?;
    // The share compares areas, which are scale-free: one budget covers every output.
    let budget = outputs
        .iter()
        .filter(|(_, area)| area.0 > 0 && area.1 > 0)
        .map(|(output_scale, area)| {
            MAX_UNMAXIMIZED_AREA * (f64::from(area.0) / output_scale) * (f64::from(area.1) / output_scale)
        })
        .reduce(f64::min);
    let (mut width, mut height) = (f64::from(saved.0) / scale, f64::from(saved.1) / scale);
    let area = width * height;
    if let Some(budget) = budget
        && area > budget
    {
        let shrink = (budget / area).sqrt();
        (width, height) = (width * shrink, height * shrink);
    }
    let (width, height) = (width.floor(), height.floor());
    let hinted = Size((width * scale).round() as u32, (height * scale).round() as u32);
    Some((restore_size(hinted, scale, limits), scale))
}

pub(super) fn remember_size(previous: Size, current: Size, restoring: bool, mode: Mode) -> Size {
    if restoring || !mode.normal() || current.0 == 0 || current.1 == 0 { previous } else { current }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ModeAction {
    Request,
    Wait,
    Track,
}

pub(super) fn mode_action(reached: bool, requested: bool, timed_out: bool) -> ModeAction {
    if reached {
        ModeAction::Track
    } else if !requested {
        ModeAction::Request
    } else if timed_out {
        ModeAction::Track
    } else {
        ModeAction::Wait
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct Geometry {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) prev_x: i32,
    pub(super) prev_y: i32,
    pub(super) maximized: bool,
    pub(super) fullscreen: bool,
    pub(super) visible: bool,
    pub(super) decorated: bool,
}

impl Geometry {
    pub(super) fn set_normal_size(&mut self, size: Size) {
        (self.width, self.height) = (size.0, size.1);
        self.maximized = false;
        self.fullscreen = false;
    }
}

impl Default for Geometry {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            x: 0,
            y: 0,
            prev_x: 0,
            prev_y: 0,
            maximized: false,
            fullscreen: false,
            visible: true,
            decorated: true,
        }
    }
}

