//! Standalone menu for candidate actions.
//!
//! The candidate window is exactly as large as its measured page, so the menu
//! lives in its own non-focusable window placed beside it. It never takes
//! focus: an outside click or pointer rest is observed by polling mouse state
//! while open, and the click still reaches the host application.
//!
//! The menu page registers its event listener asynchronously, so an opening
//! that arrives earlier waits in `MenuDispatch` and is delivered when the page
//! reports that listener through `candidate_menu_ready`.

use crate::candidate_geometry::{
    apply_popup_geometry, area_height, area_width, beside_position, candidate_surface_rect,
    menu_size_within_candidate, work_area_for_rect,
};
use crate::candidate_window::{hide_popup, show_popup};
use crate::error::UiError;
use crate::settings::UiPreferencesCache;
use crate::ui_preferences::CandidateLayout;
use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use tauri::{AppHandle, Emitter, Manager, PhysicalSize, WebviewWindow};
use yivacy_host::ui_contracts::MENU_FRAME_PADDING_PX;
use yivacy_ipc::{CandidateTag, ScreenRect};

const MENU_WINDOW_LABEL: &str = "candidate-menu";
const CANDIDATE_WINDOW_LABEL: &str = "candidate";
const MENU_EVENT: &str = "candidate-menu-open";

/// Visible space kept between the candidate surface and the menu box, in CSS pixels.
const MENU_GAP_PX: f64 = 6.0;

/// The candidate payload pushed to the menu window.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct CandidateMenuTarget {
    pub(crate) candidate_id: u32,
    pub(crate) text: String,
    pub(crate) snapshot_revision: u64,
    pub(crate) actionable: bool,
    /// True when the candidate is a user dictionary word.
    pub(crate) user_entry: bool,
    /// True while the candidate is pinned to the front of every list.
    pub(crate) pinned: bool,
    /// Longest side the menu may use, in the menu page's CSS pixels.
    pub(crate) max_width: f64,
    pub(crate) max_height: f64,
    /// Identifies this opening, so a late size report cannot show a stale menu.
    pub(crate) menu_id: u64,
}

struct PendingMenu {
    target: CandidateMenuTarget,
    /// Center of the candidate card, in the candidate window's CSS pixels.
    anchor_x: f64,
    anchor_y: f64,
}

static NEXT_MENU_ID: AtomicU64 = AtomicU64::new(0);

/// Retains an opening until a listening page measures it.
struct MenuDispatch {
    /// True once the page registered its listener.
    ready: bool,
    /// Newest opening the page has not measured and shown yet.
    pending: Option<PendingMenu>,
}

impl MenuDispatch {
    const fn new() -> Self {
        Self {
            ready: false,
            pending: None,
        }
    }

    /// Stores the newest opening; returns it when the page can receive it now.
    fn open(&mut self, pending: PendingMenu) -> Option<CandidateMenuTarget> {
        let deliver = self.ready.then(|| pending.target.clone());
        self.pending = Some(pending);
        deliver
    }

    /// Marks the page listening and returns the opening it still needs.
    fn listener_ready(&mut self) -> Option<CandidateMenuTarget> {
        self.ready = true;
        self.pending.as_ref().map(|pending| pending.target.clone())
    }

    /// Takes the opening whose measured size arrived; stale reports change nothing.
    fn claim_display(&mut self, menu_id: u64) -> Option<PendingMenu> {
        if self.pending.as_ref().map(|pending| pending.target.menu_id) != Some(menu_id) {
            return None;
        }
        self.pending.take()
    }

    /// Drops the opening, so a late readiness or size cannot show an old menu.
    fn hide(&mut self) {
        self.pending = None;
    }
}

static DISPATCH: Mutex<MenuDispatch> = Mutex::new(MenuDispatch::new());

fn dispatch() -> MutexGuard<'static, MenuDispatch> {
    DISPATCH
        .lock()
        .expect("candidate menu dispatch lock poisoned")
}

fn menu_window(app: &AppHandle) -> Result<WebviewWindow, UiError> {
    app.get_webview_window(MENU_WINDOW_LABEL)
        .ok_or_else(|| UiError::new("candidate_menu_window_missing"))
}

fn candidate_window(app: &AppHandle) -> Result<WebviewWindow, UiError> {
    app.get_webview_window(CANDIDATE_WINDOW_LABEL)
        .ok_or_else(|| UiError::new("candidate_menu_window_missing"))
}

fn window_rect(window: &WebviewWindow) -> Result<ScreenRect, UiError> {
    let position = window
        .outer_position()
        .map_err(|_| UiError::new("candidate_menu_geometry_failed"))?;
    let size = window
        .outer_size()
        .map_err(|_| UiError::new("candidate_menu_geometry_failed"))?;
    Ok(ScreenRect {
        left: position.x,
        top: position.y,
        right: position
            .x
            .saturating_add(i32::try_from(size.width).unwrap_or(i32::MAX)),
        bottom: position
            .y
            .saturating_add(i32::try_from(size.height).unwrap_or(i32::MAX)),
    })
}

fn window_scale(window: &WebviewWindow) -> f64 {
    let scale = window.scale_factor().unwrap_or(1.0);
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

fn can_open(
    app: &AppHandle,
    candidate: &WebviewWindow,
    candidate_id: u32,
    snapshot_revision: u64,
) -> bool {
    let state = app.state::<crate::candidate_window::CandidateState>();
    let Ok(routing) = state.routing() else {
        return false;
    };
    if routing
        .active_candidate_snapshot(candidate_id, snapshot_revision)
        .is_err()
    {
        return false;
    }
    drop(routing);
    candidate.is_visible().unwrap_or(false)
}

/// Queues an opening until the menu page can receive and measure it.
#[tauri::command]
pub(crate) fn candidate_menu_open(
    app: AppHandle,
    candidate_id: u32,
    snapshot_revision: u64,
    anchor_x: f64,
    anchor_y: f64,
) -> Result<(), UiError> {
    menu_window(&app)?;
    let candidate = candidate_window(&app)?;
    let state = app.state::<crate::candidate_window::CandidateState>();
    let item = {
        let Ok(routing) = state.routing() else {
            return Ok(());
        };
        let Ok((_, item)) = routing.active_candidate_snapshot(candidate_id, snapshot_revision)
        else {
            return Ok(());
        };
        item.clone()
    };
    if !candidate.is_visible().unwrap_or(false) {
        return Ok(());
    }
    let scale = window_scale(&candidate);
    let rect = window_rect(&candidate)?;
    // The menu page bounds its layout with the candidate window's size, so the
    // measured menu already fits before the window is clamped to the same size.
    let target = CandidateMenuTarget {
        candidate_id: item.id,
        text: item.text,
        snapshot_revision,
        actionable: item.actionable,
        user_entry: item.tags.contains(&CandidateTag::User),
        pinned: item.pinned,
        max_width: f64::from(area_width(rect)) / scale,
        max_height: f64::from(area_height(rect)) / scale,
        menu_id: NEXT_MENU_ID.fetch_add(1, Ordering::Relaxed) + 1,
    };
    let delivered = dispatch().open(PendingMenu {
        target,
        anchor_x,
        anchor_y,
    });
    if let Some(delivered) = delivered {
        emit_target(&app, &delivered)?;
    }
    Ok(())
}

/// Delivers the waiting opening once the page registered its listener.
#[tauri::command]
pub(crate) fn candidate_menu_ready(app: AppHandle) -> Result<(), UiError> {
    let Some(target) = dispatch().listener_ready() else {
        return Ok(());
    };
    emit_target(&app, &target)
}

fn emit_target(app: &AppHandle, target: &CandidateMenuTarget) -> Result<(), UiError> {
    app.emit_to(MENU_WINDOW_LABEL, MENU_EVENT, target)
        .map_err(|_| UiError::new("candidate_menu_emit_failed"))
}

/// Places the menu beside the candidate window and shows it.
#[tauri::command]
pub(crate) fn candidate_menu_size(
    app: AppHandle,
    menu_id: u64,
    width: u32,
    height: u32,
) -> Result<(), UiError> {
    let Some(pending) = dispatch().claim_display(menu_id) else {
        return Ok(());
    };
    let window = menu_window(&app)?;
    let candidate = candidate_window(&app)?;
    let scale = window_scale(&candidate);
    let scale_extent = |value: f64| ((value * scale).round() as u32).max(1);
    let rect = window_rect(&candidate)?;
    let vertical =
        app.state::<UiPreferencesCache>().candidate_layout() == CandidateLayout::Vertical;
    let size = menu_size_within_candidate(
        PhysicalSize::new(
            scale_extent(f64::from(width)),
            scale_extent(f64::from(height)),
        ),
        rect,
        vertical,
    );
    let anchor = (
        rect.left
            .saturating_add((pending.anchor_x * scale).round() as i32),
        rect.top
            .saturating_add((pending.anchor_y * scale).round() as i32),
    );
    let work_area = work_area_for_rect(&window, rect)?;
    // The menu window carries transparent padding, so the surface-relative gap
    // shrinks by that padding to keep the visible boxes `MENU_GAP_PX` apart.
    let gap = ((MENU_GAP_PX - f64::from(MENU_FRAME_PADDING_PX)) * scale).round() as i32;
    apply_popup_geometry(
        &window,
        beside_position(
            candidate_surface_rect(rect, scale),
            anchor,
            size,
            work_area,
            vertical,
            gap,
        ),
        size,
    )?;
    if !can_open(
        &app,
        &candidate,
        pending.target.candidate_id,
        pending.target.snapshot_revision,
    ) {
        return Ok(());
    }
    #[cfg(windows)]
    {
        let pad = (f64::from(MENU_FRAME_PADDING_PX) * scale).round() as i32;
        crate::candidate_native::set_surface_insets(
            crate::candidate_native::Popup::Menu,
            pad,
            pad,
            pad,
            pad,
        );
    }
    show_popup(&window).map_err(|_| UiError::new("candidate_menu_show_failed"))?;
    #[cfg(windows)]
    outside_click::watch(&window, &candidate);
    Ok(())
}

/// Hides the menu and stops watching for the click that dismisses it.
pub(crate) fn hide(app: &AppHandle) {
    dispatch().hide();
    if let Ok(window) = menu_window(app) {
        let _ = hide_popup(&window);
    }
    #[cfg(windows)]
    outside_click::unwatch();
}

#[cfg(windows)]
mod outside_click;

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(candidate_menu);
}
