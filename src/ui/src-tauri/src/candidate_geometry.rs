use super::UiError;
use serde::Serialize;
use tauri::{Monitor, PhysicalPosition, PhysicalSize, Position, WebviewWindow};
use yivacy_ipc::ScreenRect;

// Keep the transparent frame padding in sync with `.candidate-frame` in style.css.
const CANDIDATE_SHADOW_PADDING_X_PX: u32 = 20;
const CANDIDATE_SHADOW_PADDING_TOP_PX: u32 = 18;
const CANDIDATE_SHADOW_PADDING_BOTTOM_PX: u32 = 28;
const CANDIDATE_SURFACE_MIN_WIDTH_PX: u32 = 280;
const CANDIDATE_WINDOW_MIN_WIDTH_PX: u32 =
    CANDIDATE_SURFACE_MIN_WIDTH_PX + CANDIDATE_SHADOW_PADDING_X_PX * 2;
const CANDIDATE_SURFACE_MIN_HEIGHT_PX: u32 = 45;
const CANDIDATE_WINDOW_MIN_HEIGHT_PX: u32 = CANDIDATE_SURFACE_MIN_HEIGHT_PX
    + CANDIDATE_SHADOW_PADDING_TOP_PX
    + CANDIDATE_SHADOW_PADDING_BOTTOM_PX
    + 1;
const CANDIDATE_WINDOW_MAX_HEIGHT_PX: u32 = 360;

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CandidateWindowLimits {
    max_window_width: u32,
    max_window_height: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CandidateWorkArea {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl CandidateWorkArea {
    fn width(self) -> u32 {
        (i64::from(self.right) - i64::from(self.left)).clamp(0, i64::from(u32::MAX)) as u32
    }

    fn height(self) -> u32 {
        (i64::from(self.bottom) - i64::from(self.top)).clamp(0, i64::from(u32::MAX)) as u32
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct CandidateDisplay {
    work_area: CandidateWorkArea,
    scale_factor: f64,
    anchor: ScreenRect,
}

fn candidate_window_width(width: u32, max_width: u32) -> u32 {
    let max_width = max_width.max(1);
    width.clamp(CANDIDATE_WINDOW_MIN_WIDTH_PX.min(max_width), max_width)
}

fn candidate_window_height(height: u32, max_height: u32) -> u32 {
    let max_height = max_height.min(CANDIDATE_WINDOW_MAX_HEIGHT_PX).max(1);
    height.clamp(CANDIDATE_WINDOW_MIN_HEIGHT_PX.min(max_height), max_height)
}

fn candidate_anchor_is_valid(anchor: ScreenRect) -> bool {
    anchor.right > anchor.left || anchor.bottom > anchor.top
}

fn candidate_anchor_center(anchor: ScreenRect) -> (i32, i32) {
    (
        ((i64::from(anchor.left) + i64::from(anchor.right)) / 2) as i32,
        ((i64::from(anchor.top) + i64::from(anchor.bottom)) / 2) as i32,
    )
}

fn candidate_fallback_anchor(
    cursor: Option<(i32, i32)>,
    work_area: CandidateWorkArea,
) -> ScreenRect {
    let (x, y) = cursor.unwrap_or_else(|| {
        (
            work_area
                .left
                .saturating_add((work_area.width() / 2) as i32),
            work_area
                .top
                .saturating_add((work_area.height() / 2) as i32),
        )
    });
    let y = if cursor.is_some() {
        y.saturating_add(20)
    } else {
        y
    };
    ScreenRect {
        left: x,
        top: y,
        right: x,
        bottom: y,
    }
}

fn candidate_monitor_contains_point(monitor: &Monitor, point: (i32, i32)) -> bool {
    let origin = monitor.position();
    let size = monitor.size();
    let right = i64::from(origin.x) + i64::from(size.width);
    let bottom = i64::from(origin.y) + i64::from(size.height);
    i64::from(point.0) >= i64::from(origin.x)
        && i64::from(point.0) < right
        && i64::from(point.1) >= i64::from(origin.y)
        && i64::from(point.1) < bottom
}

fn candidate_work_area(monitor: &Monitor) -> CandidateWorkArea {
    let work_area = monitor.work_area();
    let mut area = CandidateWorkArea {
        left: work_area.position.x,
        top: work_area.position.y,
        right: work_area
            .position
            .x
            .saturating_add(i32::try_from(work_area.size.width).unwrap_or(i32::MAX)),
        bottom: work_area
            .position
            .y
            .saturating_add(i32::try_from(work_area.size.height).unwrap_or(i32::MAX)),
    };
    if area.width() == 0 || area.height() == 0 {
        let position = monitor.position();
        let size = monitor.size();
        area = CandidateWorkArea {
            left: position.x,
            top: position.y,
            right: position
                .x
                .saturating_add(i32::try_from(size.width).unwrap_or(i32::MAX)),
            bottom: position
                .y
                .saturating_add(i32::try_from(size.height).unwrap_or(i32::MAX)),
        };
    }
    area
}

pub(super) fn candidate_display(
    window: &WebviewWindow,
    anchor: ScreenRect,
) -> Result<CandidateDisplay, UiError> {
    let monitors = window.available_monitors().unwrap_or_default();
    let cursor = window
        .cursor_position()
        .ok()
        .map(|position| (position.x.round() as i32, position.y.round() as i32));
    let anchor_point = candidate_anchor_is_valid(anchor).then(|| candidate_anchor_center(anchor));
    let anchor_monitor = anchor_point.and_then(|point| {
        monitors
            .iter()
            .find(|monitor| candidate_monitor_contains_point(monitor, point))
            .cloned()
    });
    let cursor_monitor = cursor.and_then(|point| {
        monitors
            .iter()
            .find(|monitor| candidate_monitor_contains_point(monitor, point))
            .cloned()
    });
    let anchor_monitor_is_valid = anchor_monitor.is_some();
    let cursor_monitor_is_valid = cursor_monitor.is_some();
    let monitor = anchor_monitor
        .or(cursor_monitor)
        .or_else(|| window.primary_monitor().ok().flatten())
        .or_else(|| monitors.into_iter().next())
        .ok_or_else(|| UiError::new("candidate_monitor_missing"))?;
    let work_area = candidate_work_area(&monitor);
    let effective_anchor = if candidate_anchor_is_valid(anchor) && anchor_monitor_is_valid {
        anchor
    } else {
        candidate_fallback_anchor(cursor.filter(|_| cursor_monitor_is_valid), work_area)
    };
    let scale_factor = monitor.scale_factor();
    Ok(CandidateDisplay {
        work_area,
        scale_factor: if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            window.scale_factor().unwrap_or(1.0)
        },
        anchor: effective_anchor,
    })
}

pub(super) fn candidate_window_limits_for_display(
    display: CandidateDisplay,
) -> CandidateWindowLimits {
    CandidateWindowLimits {
        max_window_width: (f64::from(display.work_area.width()) / display.scale_factor)
            .floor()
            .max(1.0) as u32,
        max_window_height: (f64::from(display.work_area.height()) / display.scale_factor)
            .floor()
            .max(1.0) as u32,
    }
}

fn candidate_window_position(
    anchor: ScreenRect,
    work_area: CandidateWorkArea,
    size: PhysicalSize<u32>,
    scale_factor: f64,
) -> PhysicalPosition<i32> {
    let width = size.width.min(work_area.width()).max(1);
    let height = size.height.min(work_area.height()).max(1);
    let x_padding = (f64::from(CANDIDATE_SHADOW_PADDING_X_PX) * scale_factor).round() as i64;
    let top_padding = (f64::from(CANDIDATE_SHADOW_PADDING_TOP_PX) * scale_factor).round() as i64;
    let bottom_padding =
        (f64::from(CANDIDATE_SHADOW_PADDING_BOTTOM_PX) * scale_factor).round() as i64;
    let area_left = i64::from(work_area.left);
    let area_top = i64::from(work_area.top);
    let area_right = i64::from(work_area.right);
    let area_bottom = i64::from(work_area.bottom);
    let width = i64::from(width);
    let height = i64::from(height);

    let below_x = i64::from(anchor.left) - x_padding;
    let shifted_left_x = i64::from(anchor.right) + x_padding - width;
    let fits_horizontally = |x: i64| x >= area_left && x + width <= area_right;
    let desired_x = if fits_horizontally(below_x) {
        below_x
    } else if fits_horizontally(shifted_left_x) {
        shifted_left_x
    } else {
        below_x
    };
    let x = desired_x.clamp(area_left, (area_right - width).max(area_left));

    let below_y = i64::from(anchor.bottom) - top_padding;
    let above_y = i64::from(anchor.top) + bottom_padding - height;
    let fits_vertically = |y: i64| y >= area_top && y + height <= area_bottom;
    let desired_y = if fits_vertically(below_y) {
        below_y
    } else if fits_vertically(above_y) {
        above_y
    } else {
        let room_below = (area_bottom - below_y).clamp(0, height);
        let room_above = (i64::from(anchor.top) - area_top).clamp(0, height);
        if room_above > room_below {
            above_y
        } else {
            below_y
        }
    };
    let y = desired_y.clamp(area_top, (area_bottom - height).max(area_top));
    PhysicalPosition::new(x as i32, y as i32)
}

pub(super) fn candidate_physical_size(
    width: u32,
    height: u32,
    display: CandidateDisplay,
) -> PhysicalSize<u32> {
    let limits = candidate_window_limits_for_display(display);
    let width = candidate_window_width(width, limits.max_window_width);
    let height = candidate_window_height(height, limits.max_window_height);
    PhysicalSize::new(
        ((f64::from(width) * display.scale_factor).round() as u32)
            .min(display.work_area.width())
            .max(1),
        ((f64::from(height) * display.scale_factor).round() as u32)
            .min(display.work_area.height())
            .max(1),
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CandidateWindowGeometryPlan {
    target_size: PhysicalSize<u32>,
    safe_initial_size: Option<PhysicalSize<u32>>,
    intermediate_position: PhysicalPosition<i32>,
    final_position: PhysicalPosition<i32>,
    resize: bool,
    move_to_intermediate: bool,
    move_to_final: bool,
}

fn candidate_window_geometry_plan(
    display: CandidateDisplay,
    current_size: PhysicalSize<u32>,
    current_position: Option<PhysicalPosition<i32>>,
    requested_size: PhysicalSize<u32>,
) -> CandidateWindowGeometryPlan {
    let maximum = PhysicalSize::new(
        display.work_area.width().max(1),
        display.work_area.height().max(1),
    );
    let target_size = PhysicalSize::new(
        requested_size.width.min(maximum.width).max(1),
        requested_size.height.min(maximum.height).max(1),
    );
    let safe_current_size = PhysicalSize::new(
        current_size.width.min(maximum.width).max(1),
        current_size.height.min(maximum.height).max(1),
    );
    let safe_initial_size = (current_size != safe_current_size).then_some(safe_current_size);
    let intermediate_size = PhysicalSize::new(
        safe_current_size.width.max(target_size.width),
        safe_current_size.height.max(target_size.height),
    );
    let intermediate_position = candidate_window_position(
        display.anchor,
        display.work_area,
        intermediate_size,
        display.scale_factor,
    );
    let final_position = candidate_window_position(
        display.anchor,
        display.work_area,
        target_size,
        display.scale_factor,
    );

    CandidateWindowGeometryPlan {
        target_size,
        safe_initial_size,
        intermediate_position,
        final_position,
        resize: safe_current_size != target_size,
        move_to_intermediate: current_position != Some(intermediate_position),
        move_to_final: intermediate_position != final_position,
    }
}

pub(super) fn apply_candidate_window_geometry(
    window: &WebviewWindow,
    display: CandidateDisplay,
    requested_size: PhysicalSize<u32>,
) -> Result<(), UiError> {
    let plan = candidate_window_geometry_plan(
        display,
        window.outer_size().unwrap_or(requested_size),
        window.outer_position().ok(),
        requested_size,
    );
    if let Some(safe_size) = plan.safe_initial_size {
        window
            .set_size(safe_size)
            .map_err(|_| UiError::new("candidate_resize_failed"))?;
    }
    let mut current_position = window.outer_position().ok();
    if plan.move_to_intermediate && current_position != Some(plan.intermediate_position) {
        window
            .set_position(Position::Physical(plan.intermediate_position))
            .map_err(|_| UiError::new("candidate_position_failed"))?;
        current_position = Some(plan.intermediate_position);
    }
    if plan.resize {
        window
            .set_size(plan.target_size)
            .map_err(|_| UiError::new("candidate_resize_failed"))?;
    }
    if plan.move_to_final && current_position != Some(plan.final_position) {
        window
            .set_position(Position::Physical(plan.final_position))
            .map_err(|_| UiError::new("candidate_position_failed"))?;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(candidate_geometry);
}
