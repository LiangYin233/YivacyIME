//! Candidate routing, native geometry, and window visibility.

use crate::application::launch_settings;
#[cfg(windows)]
use crate::candidate_geometry::candidate_surface_insets;
use crate::candidate_geometry::{
    CandidateWindowLimits, apply_candidate_window_geometry, candidate_display,
    candidate_physical_size, candidate_window_limits_for_display,
};
use crate::candidate_pipe;
#[cfg(windows)]
use crate::candidate_pipe::CandidatePipeEvent;
use crate::candidate_pipe::{CandidateRouting, RoutingError};
use crate::error::UiError;
use crate::settings::UiPreferencesCache;
use crate::ui_preferences::UiPreferences;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
#[cfg(windows)]
use yivacy_ipc::UiPush;
use yivacy_ipc::engine::CandidateAction;
use yivacy_ipc::{CandidateSnapshot, CandidateStateUpdate, CandidateViewport, ScreenRect};

#[derive(Clone, Default)]
pub(crate) struct CandidateState {
    routing: Arc<Mutex<CandidateRouting>>,
    visibility_generation: Arc<AtomicU64>,
    display_limits: Arc<Mutex<Option<CandidateWindowLimits>>>,
}

impl CandidateState {
    pub(super) fn routing(&self) -> Result<MutexGuard<'_, CandidateRouting>, UiError> {
        self.routing.lock().map_err(|error| {
            log::debug!("failed to lock candidate routing state: {error}");
            UiError::new("state_lock")
        })
    }
}

#[derive(serde::Serialize, Clone)]
pub(crate) struct CandidateView<T> {
    #[serde(flatten)]
    snapshot: T,
    native_revision: u64,
    snapshot_revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    limits: Option<CandidateWindowLimits>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hide_generation: Option<u64>,
}

#[derive(serde::Serialize, Clone)]
struct CandidateStateEvent {
    state: CandidateStateUpdate,
    native_revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    limits: Option<CandidateWindowLimits>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hide_generation: Option<u64>,
}

fn candidate_window(app: &AppHandle) -> Result<WebviewWindow, UiError> {
    app.get_webview_window("candidate")
        .ok_or_else(|| UiError::new("candidate_window_missing"))
}

fn update_display_limits(
    state: &CandidateState,
    limits: CandidateWindowLimits,
) -> Result<bool, UiError> {
    let mut last_limits = state
        .display_limits
        .lock()
        .map_err(|_| UiError::new("state_lock"))?;
    Ok(last_limits
        .replace(limits)
        .is_some_and(|previous| previous != limits))
}

pub(crate) fn current_display_limits(
    window: &WebviewWindow,
    state: &CandidateState,
) -> Option<CandidateWindowLimits> {
    let anchor = state
        .routing()
        .ok()
        .and_then(|routing| routing.snapshot().map(|snapshot| snapshot.anchor))
        .unwrap_or_default();
    inline_limits(window, state, anchor)
}

#[tauri::command]
pub(crate) fn get_candidate_snapshot(
    app: AppHandle,
    state: State<'_, CandidateState>,
) -> Result<Option<CandidateView<CandidateSnapshot>>, UiError> {
    let (snapshot, native_revision, snapshot_revision) = {
        let routing = state.routing()?;
        let Some(snapshot) = routing.snapshot().cloned() else {
            return Ok(None);
        };
        (snapshot, routing.revision(), routing.snapshot_revision())
    };
    let limits = if snapshot_should_hide(&snapshot) {
        None
    } else {
        candidate_window(&app)
            .ok()
            .and_then(|window| inline_limits(&window, &state, snapshot.anchor))
    };
    Ok(Some(CandidateView {
        snapshot,
        native_revision,
        snapshot_revision,
        limits,
        hide_generation: None,
    }))
}

#[tauri::command]
pub(crate) fn candidate_content_size(
    app: AppHandle,
    state: State<'_, CandidateState>,
    revision: u64,
    width: u32,
    height: u32,
) -> Result<bool, UiError> {
    let window = candidate_window(&app)?;
    let anchor = {
        let routing = state.routing()?;
        let Some(snapshot) = measured_snapshot(
            routing.snapshot(),
            routing.layout_revision(),
            routing.revision(),
            revision,
        ) else {
            return Ok(false);
        };
        snapshot.anchor
    };
    let display = candidate_display(&window, anchor)?;
    let size = candidate_physical_size(width, height, display);
    apply_candidate_window_geometry(&window, display, size)?;
    let limits = candidate_window_limits_for_display(display);
    if update_display_limits(&state, limits)? {
        let _ = window.emit("candidate-display-changed", Some(limits));
    }
    #[cfg(windows)]
    {
        let (left, top, right, bottom) = candidate_surface_insets(display.scale_factor());
        crate::candidate_native::set_surface_insets(
            crate::candidate_native::Popup::Candidate,
            left,
            top,
            right,
            bottom,
        );
    }
    show_candidate_window(&state, &window).map_err(|_| UiError::new("candidate_show_failed"))?;
    Ok(true)
}

/// Returns the visible snapshot if this size report still measures its layout.
///
/// A report stays current for as long as its revision falls inside the open
/// layout generation. Replacing the candidates or changing presentation
/// metadata or the anchor opens a new generation, so a report from a previous
/// input is rejected. A tail append only extends the list, so the page measured
/// before the tail arrived keeps its validity and the window opens while the
/// bridge is still streaming the remaining rows.
fn measured_snapshot(
    current: Option<&CandidateSnapshot>,
    layout_revision: u64,
    current_revision: u64,
    measured_revision: u64,
) -> Option<&CandidateSnapshot> {
    current.filter(|snapshot| {
        (layout_revision..=current_revision).contains(&measured_revision)
            && snapshot.visible
            && !snapshot.candidates.is_empty()
    })
}

/// Reports whether the window should send timing marks for a host comparison.
#[tauri::command]
pub(crate) fn candidate_timing_enabled() -> bool {
    log::log_enabled!(log::Level::Debug)
}

/// Records one window timing mark beside the native lines that share its revision.
#[tauri::command]
pub(crate) fn candidate_timing_mark(mark: String, native_revision: u64) {
    log::debug!("candidate timing mark={mark} native_revision={native_revision}");
}

/// Updates the native cursor shape for a candidate popup window.
#[tauri::command]
pub(crate) fn candidate_popup_cursor(window: WebviewWindow, pointer: bool) {
    #[cfg(windows)]
    {
        let popup = match window.label() {
            "candidate" => crate::candidate_native::Popup::Candidate,
            "candidate-menu" => crate::candidate_native::Popup::Menu,
            _ => return,
        };
        let _ = window.run_on_main_thread(move || {
            crate::candidate_native::set_hand_cursor(popup, pointer);
        });
    }
    #[cfg(not(windows))]
    {
        let _ = (window, pointer);
    }
}

#[tauri::command]
pub(crate) fn candidate_select(
    state: State<'_, CandidateState>,
    candidate_id: u32,
    snapshot_revision: u64,
) -> Result<(), UiError> {
    state
        .routing()?
        .send_candidate_select(candidate_id, snapshot_revision)
        .map_err(routing_error)
}

/// Reports the page and highlight the window currently shows.
///
/// The window owns pagination, so the bridge caches this to resolve numbered and
/// Enter commits without a round trip.
#[tauri::command]
pub(crate) fn candidate_viewport(
    state: State<'_, CandidateState>,
    viewport: CandidateViewport,
) -> Result<(), UiError> {
    state
        .routing()?
        .send_candidate_viewport(viewport)
        .map_err(routing_error)
}

/// Applies one user action to a displayed candidate and closes the menu.
#[tauri::command]
pub(crate) fn candidate_action(
    app: AppHandle,
    state: State<'_, CandidateState>,
    candidate_id: u32,
    snapshot_revision: u64,
    action: CandidateAction,
) -> Result<(), UiError> {
    let sent = state
        .routing()?
        .send_candidate_action(candidate_id, snapshot_revision, action)
        .map_err(routing_error);
    crate::candidate_menu::hide(&app);
    sent
}

fn routing_error(error: RoutingError) -> UiError {
    UiError::new(match error {
        RoutingError::Invalid => "candidate_message_invalid",
        RoutingError::Unavailable => "candidate_channel_unavailable",
        RoutingError::Stale => "stale_candidate_action",
        RoutingError::Full => "candidate_channel_full",
        RoutingError::Disconnected => "candidate_channel_closed",
    })
}

fn inline_limits(
    window: &WebviewWindow,
    state: &CandidateState,
    anchor: ScreenRect,
) -> Option<CandidateWindowLimits> {
    let display = candidate_display(window, anchor).ok()?;
    let limits = candidate_window_limits_for_display(display);
    let _ = update_display_limits(state, limits);
    Some(limits)
}

#[tauri::command]
pub(crate) fn candidate_get_preferences(
    preferences: State<'_, UiPreferencesCache>,
) -> UiPreferences {
    preferences.snapshot()
}

fn snapshot_should_hide(snapshot: &CandidateSnapshot) -> bool {
    !snapshot.visible || snapshot.candidates.is_empty()
}

fn candidate_visibility_options(
    app: &AppHandle,
    window: &WebviewWindow,
    state: &CandidateState,
    should_hide: bool,
    anchor: ScreenRect,
) -> (Option<CandidateWindowLimits>, Option<u64>) {
    if should_hide {
        #[cfg(windows)]
        crate::candidate_native::set_passthrough(crate::candidate_native::Popup::Candidate, true);
        (None, Some(arm_hide_fallback(app, state)))
    } else {
        #[cfg(windows)]
        crate::candidate_native::set_passthrough(crate::candidate_native::Popup::Candidate, false);
        state.visibility_generation.fetch_add(1, Ordering::SeqCst);
        (inline_limits(window, state, anchor), None)
    }
}

#[cfg(windows)]
pub(crate) fn start_candidate_client(app: AppHandle, state: CandidateState) {
    if let Err(error) = candidate_pipe::start_client(move |event| {
        route_candidate_event(&app, &state, event);
    }) {
        log::debug!("candidate client failed: {error}");
    }
}

#[cfg(not(windows))]
pub(crate) fn start_candidate_client(_app: AppHandle, _state: CandidateState) {}

#[cfg(windows)]
fn route_candidate_event(app: &AppHandle, state: &CandidateState, event: CandidatePipeEvent) {
    let target = app.clone();
    let current = state.clone();
    let _ = app.run_on_main_thread(move || match event {
        CandidatePipeEvent::Connection(sender) => {
            let reconnected = sender.is_some();
            let reason = if reconnected {
                "engine_reconnected"
            } else {
                "engine_disconnected"
            };
            let revision = current
                .routing()
                .ok()
                .and_then(|mut routing| routing.set_server(sender));
            if let Some(revision) = revision {
                log::debug!("candidate window hidden reason={reason}");
                emit_candidate_hide(&target, &current, revision, true);
            }
            if reconnected {
                crate::application::reload_preferences(&target);
            }
        }
        CandidatePipeEvent::Push(push) => route_candidate_push(&target, &current, push),
    });
}

#[cfg(windows)]
fn route_candidate_push(app: &AppHandle, state: &CandidateState, push: UiPush) {
    match push {
        UiPush::Append { candidates } => {
            #[derive(serde::Serialize, Clone)]
            struct Append {
                candidates: Vec<yivacy_ipc::CandidateItem>,
                native_revision: u64,
            }
            let revision = state
                .routing()
                .ok()
                .and_then(|mut routing| routing.append_candidates(&candidates));
            if let Some(native_revision) = revision
                && let Ok(window) = candidate_window(app)
            {
                let _ = window.emit(
                    "candidate-append",
                    Append {
                        candidates,
                        native_revision,
                    },
                );
            }
        }
        UiPush::Snapshot(snapshot) => {
            let revision = state
                .routing()
                .ok()
                .and_then(|mut routing| routing.apply_snapshot(&snapshot));
            if let Some(revision) = revision
                && let Err(error) = render_candidate_snapshot(app, state, &snapshot, revision)
            {
                log::warn!("failed to apply candidate snapshot code={}", error.code);
            }
        }
        UiPush::State(update) => {
            let state_update = state.routing().ok().and_then(|mut routing| {
                let native_revision = routing.apply_state(update)?;
                Some((native_revision, snapshot_should_hide(routing.snapshot()?)))
            });
            if let Some((native_revision, should_hide)) = state_update {
                emit_candidate_state(app, state, update, native_revision, should_hide);
            }
        }
        UiPush::Intent(intent) => {
            let intent = state
                .routing()
                .ok()
                .and_then(|routing| routing.route_intent(intent));
            if let Some(intent) = intent
                && let Ok(window) = candidate_window(app)
            {
                let _ = window.emit("candidate-intent", intent);
            }
        }
        UiPush::OpenSettings => launch_settings("--settings"),
        UiPush::OpenGuide => launch_settings("--guide"),
        UiPush::ReloadPreferences => crate::application::reload_preferences(app),
        UiPush::Shutdown => {
            log::info!("candidate UI shutdown requested");
            app.exit(0);
        }
    }
}

pub(crate) fn set_candidate_snapshot_inner(
    app: &AppHandle,
    state: &CandidateState,
    snapshot: CandidateSnapshot,
) -> Result<(), UiError> {
    let revision = state.routing()?.publish_snapshot(&snapshot);
    render_candidate_snapshot(app, state, &snapshot, revision)
}

fn show_candidate_window(state: &CandidateState, window: &WebviewWindow) -> tauri::Result<()> {
    #[cfg(windows)]
    crate::candidate_native::set_passthrough(crate::candidate_native::Popup::Candidate, false);
    state.visibility_generation.fetch_add(1, Ordering::SeqCst);
    show_popup(window)
}

#[tauri::command]
pub(crate) fn candidate_finish_exit(
    app: AppHandle,
    state: State<'_, CandidateState>,
    generation: u64,
) -> Result<(), UiError> {
    finish_exit(&app, &state, generation).map_err(|_| UiError::new("candidate_hide_failed"))
}

fn finish_exit(app: &AppHandle, state: &CandidateState, generation: u64) -> tauri::Result<()> {
    if state.visibility_generation.load(Ordering::SeqCst) == generation
        && let Ok(window) = candidate_window(app)
    {
        hide_popup(&window)?;
    }
    Ok(())
}

fn arm_hide_fallback(app: &AppHandle, state: &CandidateState) -> u64 {
    let generation = state.visibility_generation.fetch_add(1, Ordering::SeqCst) + 1;
    let delay = u64::from(app.state::<UiPreferencesCache>().candidate_exit_ms());
    let target = app.clone();
    let current = state.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(delay + 60)).await;
        let main_app = target.clone();
        let _ = target.run_on_main_thread(move || {
            if let Err(error) = finish_exit(&main_app, &current, generation) {
                log::debug!("candidate window hide failed after fade-out: {error}");
            }
        });
    });
    generation
}

pub(crate) fn emit_candidate_hide(
    app: &AppHandle,
    state: &CandidateState,
    native_revision: u64,
    immediate: bool,
) {
    let update = CandidateStateUpdate {
        immediate,
        visible: false,
        selectable: false,
        anchor: ScreenRect::default(),
    };
    emit_candidate_state(app, state, update, native_revision, true);
}

fn emit_candidate_state(
    app: &AppHandle,
    state: &CandidateState,
    update: CandidateStateUpdate,
    native_revision: u64,
    should_hide: bool,
) {
    crate::candidate_menu::hide(app);
    let Ok(window) = candidate_window(app) else {
        return;
    };
    let (limits, hide_generation) = if should_hide && update.immediate {
        state.visibility_generation.fetch_add(1, Ordering::SeqCst);
        let _ = hide_popup(&window);
        (None, None)
    } else {
        candidate_visibility_options(app, &window, state, should_hide, update.anchor)
    };
    let event = CandidateStateEvent {
        state: update,
        native_revision,
        limits,
        hide_generation,
    };
    if let Err(error) = window.emit("candidate-state", event) {
        log::debug!("candidate state event failed: {error}");
    }
}

/// Shows the candidate or its menu while leaving keyboard focus in the host.
pub(super) fn show_popup(window: &WebviewWindow) -> tauri::Result<()> {
    #[cfg(windows)]
    let result = crate::candidate_native::show(window.hwnd()?)
        .map_err(|error| tauri::Error::Io(error.into()));
    #[cfg(not(windows))]
    let result = window.show();
    if let Err(error) = &result {
        log::debug!("failed to show popup: {error}");
    }
    result
}

/// Hides the candidate or its menu while leaving keyboard focus in the host.
pub(super) fn hide_popup(window: &WebviewWindow) -> tauri::Result<()> {
    #[cfg(windows)]
    let result = crate::candidate_native::hide(window.hwnd()?)
        .map_err(|error| tauri::Error::Io(error.into()));
    #[cfg(not(windows))]
    let result = window.hide();
    if let Err(error) = &result {
        log::debug!("failed to hide popup: {error}");
    }
    result
}

fn render_candidate_snapshot(
    app: &AppHandle,
    state: &CandidateState,
    snapshot: &CandidateSnapshot,
    revision: u64,
) -> Result<(), UiError> {
    crate::candidate_menu::hide(app);
    let window = candidate_window(app)?;
    let was_visible = window.is_visible().ok();
    let should_hide = snapshot_should_hide(snapshot);
    let (limits, hide_generation) =
        candidate_visibility_options(app, &window, state, should_hide, snapshot.anchor);
    let emit_result = window.emit(
        "candidate-snapshot",
        CandidateView {
            snapshot,
            native_revision: revision,
            snapshot_revision: revision,
            limits,
            hide_generation,
        },
    );
    match &emit_result {
        Err(error) => log::debug!(
            "failed to send candidate snapshot visible={} selectable={} candidates={}: {error}",
            snapshot.visible,
            snapshot.selectable,
            snapshot.candidates.len()
        ),
        Ok(()) => log::debug!(
            "queued candidate snapshot previous_visible={was_visible:?} visible={} selectable={} candidates={}",
            snapshot.visible,
            snapshot.selectable,
            snapshot.candidates.len()
        ),
    }
    emit_result.map_err(|_| UiError::new("snapshot_emit_failed"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(candidate_window);
}
