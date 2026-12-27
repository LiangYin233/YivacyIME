//! Candidate routing, native geometry, and window visibility.

use crate::application::launch_settings;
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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
#[cfg(windows)]
use yivacy_ipc::UiPush;
use yivacy_ipc::engine::CandidateAction;
use yivacy_ipc::{CandidateSnapshot, CandidateStateUpdate, CandidateViewport, ScreenRect};

#[derive(Clone, Default)]
pub(crate) struct CandidateState {
    pub(crate) routing: Arc<Mutex<CandidateRouting>>,
    visibility_generation: Arc<AtomicU64>,
    display_limits: Arc<Mutex<Option<CandidateWindowLimits>>>,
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
    let changed = last_limits.is_some_and(|previous| previous != limits);
    *last_limits = Some(limits);
    Ok(changed)
}

pub(crate) fn current_display_limits(
    window: &WebviewWindow,
    state: &CandidateState,
) -> Option<CandidateWindowLimits> {
    let anchor = state
        .routing
        .lock()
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
        let routing = state
            .routing
            .lock()
            .map_err(|_| UiError::new("state_lock"))?;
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
    let (anchor, target) = {
        let routing = state
            .routing
            .lock()
            .map_err(|_| UiError::new("state_lock"))?;
        if !candidate_content_size_is_current(
            routing.snapshot(),
            routing.layout_revision(),
            routing.revision(),
            revision,
        ) {
            return Ok(false);
        }
        let snapshot = routing.snapshot().expect("current visible snapshot");
        (snapshot.anchor, snapshot.target)
    };
    let display = candidate_display(&window, anchor)?;
    let size = candidate_physical_size(width, height, display);
    apply_candidate_window_geometry(&window, display, size)?;
    let limits = candidate_window_limits_for_display(display);
    if update_display_limits(&state, limits)? {
        let _ = window.emit("candidate-display-changed", Some(limits));
    }
    #[cfg(windows)]
    if let Some(target) = target
        && let Err(error) = crate::candidate_native::bind(&window, target)
    {
        crate::candidate_menu::hide(&app);
        let _ = set_candidate_window_visible(&window, false);
        return Err(error);
    }
    show_candidate_window(&state, &window).map_err(|_| UiError::new("candidate_show_failed"))?;
    Ok(true)
}

/// Reports whether a size report still measures the page the window shows.
///
/// A report stays current for as long as its revision falls inside the open
/// layout generation. Replacing the candidates, changing presentation metadata
/// or the anchor, and switching owners all open a new generation, so a report
/// from a previous input is rejected. A tail append only extends the list, so
/// the page measured before the tail arrived keeps its validity and the window
/// opens while the bridge is still streaming the remaining rows.
pub(crate) fn candidate_content_size_is_current(
    current: Option<&CandidateSnapshot>,
    layout_revision: u64,
    current_revision: u64,
    measured_revision: u64,
) -> bool {
    layout_revision <= measured_revision
        && measured_revision <= current_revision
        && current.is_some_and(|snapshot| snapshot.visible && !snapshot.candidates.is_empty())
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

#[tauri::command]
pub(crate) fn candidate_select(
    state: State<'_, CandidateState>,
    candidate_id: u32,
    snapshot_revision: u64,
) -> Result<(), UiError> {
    state
        .routing
        .lock()
        .map_err(|_| UiError::new("state_lock"))?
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
        .routing
        .lock()
        .map_err(|_| UiError::new("state_lock"))?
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
        .routing
        .lock()
        .map_err(|_| UiError::new("state_lock"))?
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

fn snapshot_should_hide(snapshot: &CandidateSnapshot) -> bool {
    !snapshot.visible || (snapshot.selectable && snapshot.candidates.is_empty())
}

fn candidate_visibility_options(
    app: &AppHandle,
    window: &WebviewWindow,
    state: &CandidateState,
    should_hide: bool,
    anchor: ScreenRect,
) -> (Option<CandidateWindowLimits>, Option<u64>) {
    if should_hide {
        (None, Some(arm_hide_fallback(app, state)))
    } else {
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
    let _ = app.run_on_main_thread(move || {
        crate::candidate_menu::record_host_window();
        match event {
            CandidatePipeEvent::Connected(sender) => {
                let cleared = current
                    .routing
                    .lock()
                    .map(|mut routing| routing.connected(sender))
                    .unwrap_or(false);
                if cleared {
                    log::debug!("candidate window hidden reason=engine_reconnected");
                    emit_candidate_hide_current(&target, &current);
                }
            }
            CandidatePipeEvent::Push(push) => match push {
                UiPush::Append { candidates } => {
                    let revision = current
                        .routing
                        .lock()
                        .ok()
                        .and_then(|mut routing| routing.append_candidates(&candidates));
                    if let Some(native_revision) = revision {
                        #[derive(serde::Serialize, Clone)]
                        struct Append {
                            candidates: Vec<yivacy_ipc::CandidateItem>,
                            native_revision: u64,
                        }
                        if let Ok(window) = candidate_window(&target) {
                            let _ = window.emit(
                                "candidate-append",
                                Append {
                                    candidates,
                                    native_revision,
                                },
                            );
                        }
                    }
                }
                UiPush::Snapshot(snapshot) => {
                    let result = current.routing.lock().map(|mut routing| {
                        routing
                            .apply_snapshot(&snapshot)
                            .then(|| routing.snapshot_revision())
                    });
                    match result {
                        Ok(Some(revision)) => {
                            if let Err(error) =
                                render_candidate_snapshot(&target, &current, &snapshot, revision)
                            {
                                log::warn!(
                                    "failed to apply candidate snapshot code={}",
                                    error.code
                                );
                            }
                        }
                        Ok(None) => {}
                        Err(error) => {
                            log::debug!("failed to lock candidate routing state: {error}")
                        }
                    }
                }
                UiPush::State(state) => {
                    let state_update = current.routing.lock().ok().and_then(|mut routing| {
                        let native_revision = routing.apply_state(state)?;
                        let should_hide =
                            !state.visible || routing.snapshot().is_some_and(snapshot_should_hide);
                        Some((native_revision, should_hide))
                    });
                    if let Some((native_revision, should_hide)) = state_update {
                        crate::candidate_menu::hide(&target);
                        let Ok(window) = candidate_window(&target) else {
                            return;
                        };
                        let (limits, hide_generation) = if should_hide && state.immediate {
                            current.visibility_generation.fetch_add(1, Ordering::SeqCst);
                            let _ = set_candidate_window_visible(&window, false);
                            (None, None)
                        } else {
                            candidate_visibility_options(
                                &target,
                                &window,
                                &current,
                                should_hide,
                                state.anchor,
                            )
                        };
                        let _ = window.emit(
                            "candidate-state",
                            CandidateStateEvent {
                                state,
                                native_revision,
                                limits,
                                hide_generation,
                            },
                        );
                    }
                }
                UiPush::Intent(intent) => {
                    let intent = current
                        .routing
                        .lock()
                        .ok()
                        .and_then(|routing| routing.route_intent(intent));
                    if let Some(intent) = intent
                        && let Ok(window) = candidate_window(&target)
                    {
                        let _ = window.emit("candidate-intent", intent);
                    }
                }
                UiPush::OpenSettings => launch_settings("--settings"),
                UiPush::OpenGuide => launch_settings("--guide"),
                UiPush::Shutdown => {
                    log::info!("candidate UI shutdown requested");
                    target.exit(0);
                }
            },
            CandidatePipeEvent::Disconnected => {
                let cleared = current
                    .routing
                    .lock()
                    .map(|mut routing| routing.disconnected())
                    .unwrap_or(false);
                if cleared {
                    log::debug!("candidate window hidden reason=engine_disconnected");
                    emit_candidate_hide_current(&target, &current);
                }
            }
        }
    });
}

pub(crate) fn set_candidate_snapshot_inner(
    app: &AppHandle,
    state: &CandidateState,
    snapshot: CandidateSnapshot,
) -> Result<(), UiError> {
    let revision = state
        .routing
        .lock()
        .map_err(|_| UiError::new("state_lock"))?
        .set_local_snapshot(&snapshot);
    render_candidate_snapshot(app, state, &snapshot, revision)
}

fn show_candidate_window(state: &CandidateState, window: &WebviewWindow) -> tauri::Result<()> {
    state.visibility_generation.fetch_add(1, Ordering::SeqCst);
    set_candidate_window_visible(window, true)
}

#[tauri::command]
pub(crate) fn candidate_finish_exit(
    app: AppHandle,
    state: State<'_, CandidateState>,
    generation: u64,
) -> Result<(), UiError> {
    if state.visibility_generation.load(Ordering::SeqCst) != generation {
        return Ok(());
    }
    if let Ok(window) = candidate_window(&app) {
        set_candidate_window_visible(&window, false)
            .map_err(|_| UiError::new("candidate_hide_failed"))?;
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
            if current.visibility_generation.load(Ordering::SeqCst) != generation {
                return;
            }
            if let Ok(window) = candidate_window(&main_app)
                && let Err(error) = set_candidate_window_visible(&window, false)
            {
                log::debug!("candidate window hide failed after fade-out: {error}");
            }
        });
    });
    generation
}

#[cfg(windows)]
fn emit_candidate_hide_current(app: &AppHandle, state: &CandidateState) {
    if let Ok(window) = candidate_window(app) {
        let _ = set_candidate_window_visible(&window, false);
    }
    let native_revision = state
        .routing
        .lock()
        .map(|routing| routing.revision())
        .expect("candidate routing lock");
    emit_candidate_hide(app, state, native_revision);
}

pub(crate) fn emit_candidate_hide(app: &AppHandle, state: &CandidateState, native_revision: u64) {
    crate::candidate_menu::hide(app);
    let generation = arm_hide_fallback(app, state);
    if let Ok(window) = candidate_window(app)
        && let Err(error) = window.emit(
            "candidate-state",
            CandidateStateEvent {
                state: CandidateStateUpdate {
                    immediate: false,
                    visible: false,
                    selectable: false,
                    anchor: ScreenRect::default(),
                },
                native_revision,
                limits: None,
                hide_generation: Some(generation),
            },
        )
    {
        log::debug!("candidate hide state event failed: {error}");
    }
}

/// Controls the candidate surface while keeping keyboard focus in the host.
pub(crate) fn set_candidate_window_visible(
    window: &WebviewWindow,
    visible: bool,
) -> tauri::Result<()> {
    // Keep Tao's visibility state synchronized with the native window. Calling
    // ShowWindow directly leaves Tao's cached state hidden, allowing a later
    // window update to hide the candidate surface again.
    let current = window.is_visible().ok();
    #[cfg(windows)]
    if !visible && let Ok(hwnd) = window.hwnd() {
        crate::candidate_native::release_when_hidden(hwnd);
    }
    if current == Some(visible) {
        return Ok(());
    }
    log::debug!("changing candidate window visibility current={current:?} requested={visible}");
    let result = if visible {
        window.show()
    } else {
        window.hide()
    };
    if let Err(error) = &result {
        log::debug!("failed to change candidate window visibility requested={visible}: {error}");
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
    #[cfg(windows)]
    if let Some(target) = snapshot.target
        && let Ok(hwnd) = window.hwnd()
        && !crate::candidate_native::matches_target(hwnd, target)
    {
        set_candidate_window_visible(&window, false)
            .map_err(|_| UiError::new("candidate_hide_failed"))?;
    }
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
