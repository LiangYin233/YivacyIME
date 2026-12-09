use crate::error::UiError;
use serde::Serialize;
use tauri::{Monitor, PhysicalPosition, PhysicalSize, WebviewWindow};
use yivacy_host::ui_contracts::{
    CANDIDATE_SHADOW_PADDING_BOTTOM_PX, CANDIDATE_SHADOW_PADDING_TOP_PX,
    CANDIDATE_SHADOW_PADDING_X_PX, CANDIDATE_SURFACE_MIN_HEIGHT_PX,
    CANDIDATE_VERTICAL_SURFACE_MIN_WIDTH_PX, CANDIDATE_WINDOW_MAX_HEIGHT_PX,
};
use yivacy_ipc::ScreenRect;

const CANDIDATE_WINDOW_MIN_WIDTH_PX: u32 =
    CANDIDATE_VERTICAL_SURFACE_MIN_WIDTH_PX + CANDIDATE_SHADOW_PADDING_X_PX * 2;
const CANDIDATE_WINDOW_MIN_HEIGHT_PX: u32 = CANDIDATE_SURFACE_MIN_HEIGHT_PX
    + CANDIDATE_SHADOW_PADDING_TOP_PX
    + CANDIDATE_SHADOW_PADDING_BOTTOM_PX
    + 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CandidateWindowLimits {
    display_bounds: ScreenRect,
    max_window_width: u32,
    max_window_height: u32,
}

pub(super) fn area_width(area: ScreenRect) -> u32 {
    (i64::from(area.right) - i64::from(area.left)).clamp(0, i64::from(u32::MAX)) as u32
}

pub(super) fn area_height(area: ScreenRect) -> u32 {
    (i64::from(area.bottom) - i64::from(area.top)).clamp(0, i64::from(u32::MAX)) as u32
}

/// Visible surface of a candidate window, without its shadow padding.
pub(super) fn candidate_surface_rect(rect: ScreenRect, scale_factor: f64) -> ScreenRect {
    let scale = |value: u32| (f64::from(value) * scale_factor).round() as i32;
    ScreenRect {
        left: rect
            .left
            .saturating_add(scale(CANDIDATE_SHADOW_PADDING_X_PX)),
        top: rect
            .top
            .saturating_add(scale(CANDIDATE_SHADOW_PADDING_TOP_PX)),
        right: rect
            .right
            .saturating_sub(scale(CANDIDATE_SHADOW_PADDING_X_PX)),
        bottom: rect
            .bottom
            .saturating_sub(scale(CANDIDATE_SHADOW_PADDING_BOTTOM_PX)),
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct CandidateDisplay {
    work_area: ScreenRect,
    scale_factor: f64,
    anchor: ScreenRect,
}

fn candidate_window_width(width: u32, max_width: u32) -> u32 {
    let max_width = max_width.max(1);
    width.clamp(CANDIDATE_WINDOW_MIN_WIDTH_PX.min(max_width), max_width)
}

fn candidate_window_height(height: u32, max_height: u32) -> u32 {
    let max_height = max_height.clamp(1, CANDIDATE_WINDOW_MAX_HEIGHT_PX);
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

fn candidate_fallback_anchor(cursor: Option<(i32, i32)>, work_area: ScreenRect) -> ScreenRect {
    let (x, y) = cursor.unwrap_or_else(|| {
        (
            work_area
                .left
                .saturating_add((area_width(work_area) / 2) as i32),
            work_area
                .top
                .saturating_add((area_height(work_area) / 2) as i32),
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

fn area_from_bounds(x: i32, y: i32, width: u32, height: u32) -> ScreenRect {
    ScreenRect {
        left: x,
        top: y,
        right: x.saturating_add(i32::try_from(width).unwrap_or(i32::MAX)),
        bottom: y.saturating_add(i32::try_from(height).unwrap_or(i32::MAX)),
    }
}

fn candidate_work_area(monitor: &Monitor) -> ScreenRect {
    let work_area = monitor.work_area();
    let area = area_from_bounds(
        work_area.position.x,
        work_area.position.y,
        work_area.size.width,
        work_area.size.height,
    );
    if area_width(area) == 0 || area_height(area) == 0 {
        let position = monitor.position();
        let size = monitor.size();
        return area_from_bounds(position.x, position.y, size.width, size.height);
    }
    area
}

fn max_logical_extent(physical: u32, scale_factor: f64) -> u32 {
    (f64::from(physical) / scale_factor).floor().max(1.0) as u32
}

pub(super) fn candidate_display(
    window: &WebviewWindow,
    anchor: ScreenRect,
) -> Result<CandidateDisplay, UiError> {
    let monitors = window.available_monitors().unwrap_or_default();
    let anchor_monitor = candidate_anchor_is_valid(anchor)
        .then(|| candidate_anchor_center(anchor))
        .and_then(|point| {
            monitors
                .iter()
                .find(|monitor| candidate_monitor_contains_point(monitor, point))
                .cloned()
        });
    let (monitor, anchor_override, fallback_cursor) = if let Some(monitor) = anchor_monitor {
        (monitor, Some(anchor), None)
    } else {
        let cursor = window
            .cursor_position()
            .ok()
            .map(|position| (position.x.round() as i32, position.y.round() as i32));
        let cursor_monitor = cursor.and_then(|point| {
            monitors
                .iter()
                .find(|monitor| candidate_monitor_contains_point(monitor, point))
                .cloned()
        });
        let valid_cursor = cursor.filter(|_| cursor_monitor.is_some());
        let monitor = cursor_monitor
            .or_else(|| window.primary_monitor().ok().flatten())
            .or_else(|| monitors.into_iter().next())
            .ok_or_else(|| UiError::new("candidate_monitor_missing"))?;
        (monitor, None, valid_cursor)
    };
    let work_area = candidate_work_area(&monitor);
    let effective_anchor =
        anchor_override.unwrap_or_else(|| candidate_fallback_anchor(fallback_cursor, work_area));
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
        display_bounds: display.work_area,
        max_window_width: max_logical_extent(area_width(display.work_area), display.scale_factor),
        max_window_height: max_logical_extent(area_height(display.work_area), display.scale_factor),
    }
}

/// Work area of the monitor that shows `rect`.
pub(super) fn work_area_for_rect(
    window: &WebviewWindow,
    rect: ScreenRect,
) -> Result<ScreenRect, UiError> {
    let monitors = window.available_monitors().unwrap_or_default();
    let center = candidate_anchor_center(rect);
    let monitor = monitors
        .iter()
        .find(|monitor| candidate_monitor_contains_point(monitor, center))
        .cloned()
        .or_else(|| window.primary_monitor().ok().flatten())
        .ok_or_else(|| UiError::new("candidate_monitor_missing"))?;
    Ok(candidate_work_area(&monitor))
}

/// Keeps the menu's long axis within the candidate window's.
///
/// A horizontal menu is never wider than a horizontal candidate window, and a
/// vertical menu is never taller than a vertical one.
pub(super) fn menu_size_within_candidate(
    size: PhysicalSize<u32>,
    rect: ScreenRect,
    vertical: bool,
) -> PhysicalSize<u32> {
    if vertical {
        PhysicalSize::new(size.width, size.height.min(area_height(rect).max(1)))
    } else {
        PhysicalSize::new(size.width.min(area_width(rect).max(1)), size.height)
    }
}

/// Places a popup beside `rect` so it never covers it.
///
/// The popup is centered on `anchor`, the candidate card the pointer opened it
/// from: a horizontal candidate window keeps the menu above or below it, a
/// vertical one keeps it beside, `gap` offsets the popup window from `rect`
/// (negative allowed), and the result stays inside `work_area`.
pub(super) fn beside_position(
    rect: ScreenRect,
    anchor: (i32, i32),
    size: PhysicalSize<u32>,
    work_area: ScreenRect,
    vertical: bool,
    gap: i32,
) -> PhysicalPosition<i32> {
    let width = i64::from(size.width.min(area_width(work_area)).max(1));
    let height = i64::from(size.height.min(area_height(work_area)).max(1));
    let left = i64::from(work_area.left);
    let top = i64::from(work_area.top);
    let right = i64::from(work_area.right);
    let bottom = i64::from(work_area.bottom);
    let clamp_x = |x: i64| x.clamp(left, (right - width).max(left));
    let clamp_y = |y: i64| y.clamp(top, (bottom - height).max(top));
    let gap = i64::from(gap);
    if vertical {
        let right_x = i64::from(rect.right) + gap;
        let left_x = i64::from(rect.left) - gap - width;
        let fits_right = right_x + width <= right;
        let fits_left = left_x >= left;
        let x = if fits_right || !fits_left {
            right_x
        } else {
            left_x
        };
        let centered_y = i64::from(anchor.1) - height / 2;
        PhysicalPosition::new(clamp_x(x) as i32, clamp_y(centered_y) as i32)
    } else {
        let below_y = i64::from(rect.bottom) + gap;
        let above_y = i64::from(rect.top) - gap - height;
        let fits_below = below_y + height <= bottom;
        let fits_above = above_y >= top;
        let y = if fits_below || !fits_above {
            below_y
        } else {
            above_y
        };
        let centered_x = i64::from(anchor.0) - width / 2;
        PhysicalPosition::new(clamp_x(centered_x) as i32, clamp_y(y) as i32)
    }
}

/// Moves and resizes a popup without activating it.
pub(super) fn apply_popup_geometry(
    window: &WebviewWindow,
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
) -> Result<(), UiError> {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER};

        let hwnd = window
            .hwnd()
            .map_err(|_| UiError::new("candidate_geometry_failed"))?;
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                position.x,
                position.y,
                size.width as i32,
                size.height as i32,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        }
        .map_err(|_| UiError::new("candidate_geometry_failed"))?;
    }

    #[cfg(not(windows))]
    {
        window
            .set_size(size)
            .map_err(|_| UiError::new("candidate_resize_failed"))?;
        window
            .set_position(tauri::Position::Physical(position))
            .map_err(|_| UiError::new("candidate_position_failed"))?;
    }
    Ok(())
}

fn candidate_window_position(
    anchor: ScreenRect,
    work_area: ScreenRect,
    size: PhysicalSize<u32>,
    scale_factor: f64,
) -> PhysicalPosition<i32> {
    let width = size.width.min(area_width(work_area)).max(1);
    let height = size.height.min(area_height(work_area)).max(1);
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
    let x = below_x.clamp(area_left, (area_right - width).max(area_left));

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
    let width = candidate_window_width(
        width,
        max_logical_extent(area_width(display.work_area), display.scale_factor),
    );
    let height = candidate_window_height(
        height,
        max_logical_extent(area_height(display.work_area), display.scale_factor),
    );
    PhysicalSize::new(
        ((f64::from(width) * display.scale_factor).round() as u32)
            .min(area_width(display.work_area))
            .max(1),
        ((f64::from(height) * display.scale_factor).round() as u32)
            .min(area_height(display.work_area))
            .max(1),
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CandidateWindowGeometryPlan {
    target_size: PhysicalSize<u32>,
    target_position: PhysicalPosition<i32>,
    update: bool,
}

fn candidate_window_geometry_plan(
    display: CandidateDisplay,
    current_size: PhysicalSize<u32>,
    current_position: Option<PhysicalPosition<i32>>,
    requested_size: PhysicalSize<u32>,
) -> CandidateWindowGeometryPlan {
    let maximum = PhysicalSize::new(
        area_width(display.work_area).max(1),
        area_height(display.work_area).max(1),
    );
    let target_size = PhysicalSize::new(
        requested_size.width.min(maximum.width).max(1),
        requested_size.height.min(maximum.height).max(1),
    );
    let target_position = candidate_window_position(
        display.anchor,
        display.work_area,
        target_size,
        display.scale_factor,
    );

    CandidateWindowGeometryPlan {
        target_size,
        target_position,
        update: current_size != target_size || current_position != Some(target_position),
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
    if !plan.update {
        return Ok(());
    }

    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER};

        let hwnd = window
            .hwnd()
            .map_err(|_| UiError::new("candidate_geometry_failed"))?;
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                plan.target_position.x,
                plan.target_position.y,
                plan.target_size.width as i32,
                plan.target_size.height as i32,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        }
        .map_err(|_| UiError::new("candidate_geometry_failed"))?;
    }

    #[cfg(not(windows))]
    {
        window
            .set_size(plan.target_size)
            .map_err(|_| UiError::new("candidate_resize_failed"))?;
        window
            .set_position(tauri::Position::Physical(plan.target_position))
            .map_err(|_| UiError::new("candidate_position_failed"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(candidate_geometry);
}
