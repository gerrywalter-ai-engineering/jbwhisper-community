//! Overlay windows.
//!
//! Two transparent, frameless, always-on-top windows sit above whatever the user
//! is actually doing — a video call, an IDE, a terminal. They are created on
//! demand rather than at startup so that an unused overlay costs nothing.
//!
//! Three things make them behave like an overlay rather than an ordinary window:
//!
//! * `transparent` + `decorations(false)` so only the drawn glass is visible;
//! * `set_ignore_cursor_events` when locked, so clicks pass straight through to
//!   the application underneath;
//! * native acrylic, because `backdrop-filter` inside a transparent window has
//!   nothing behind it to blur.
//!
//! Geometry is remembered per display. Moving the ticker to a second monitor and
//! back restores where it used to sit on each.
//!
//! And when a display disappears — somebody undocks mid-interview — an overlay
//! pinned to it would be drawn at coordinates no monitor covers: not hidden,
//! but on nothing, with no window to drag back. [`rescue_offscreen_overlays`]
//! is what stops that from being unrecoverable without editing a file.

pub mod placement;

pub use placement::Bounds;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use tauri::{
    AppHandle, Emitter, Manager, Monitor, PhysicalPosition, PhysicalSize, WebviewUrl,
    WebviewWindow, WebviewWindowBuilder, WindowEvent,
};

use crate::config::{AppConfig, OverlayKind, OverlayWindowConfig, Placement};
use crate::error::{AppError, Result};
use crate::state::{AppState, OverlayRuntimeGeometry};

/// Event carrying overlay appearance to the window that draws it.
pub const OVERLAY_SETTINGS_EVENT: &str = "overlay://settings";

/// How long the window must sit still before its geometry is written to disk.
const PLACEMENT_DEBOUNCE: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayInfo {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
    pub primary: bool,
}

#[derive(Clone)]
struct AttachedDisplay {
    name: String,
    monitor: Monitor,
    bounds: Bounds,
    primary: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WindowGeometry {
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct NativeOverlayState {
    geometry: WindowGeometry,
    visible: bool,
    locked: bool,
    blur: bool,
    /// Part of the native state because the acrylic tint scales with it.
    opacity: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum NativeMutation {
    Geometry(WindowGeometry),
    Visibility(bool),
    CursorEventsIgnored(bool),
    /// Blur and opacity together, because they are one native layer.
    ///
    /// The acrylic behind the webview is a single tinted sheet. Its alpha has
    /// to follow the opacity setting, so neither value can be applied without
    /// knowing the other.
    Backdrop {
        blur: bool,
        opacity: f64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum OverlayPropertyMutation {
    Visibility(bool),
    Locked(bool),
    Opacity(f64),
    Blur(bool),
}

impl OverlayPropertyMutation {
    fn apply_to(self, settings: &mut OverlayWindowConfig) {
        match self {
            Self::Visibility(visible) => settings.visible = visible,
            Self::Locked(locked) => settings.locked = locked,
            Self::Opacity(opacity) => settings.opacity = opacity,
            Self::Blur(blur) => settings.blur = blur,
        }
    }

    /// What this change means for the native window.
    ///
    /// Takes the previous settings because the backdrop needs both blur and
    /// opacity, and a mutation only carries one of them.
    fn requested_native(self, previous: &OverlayWindowConfig) -> NativeMutation {
        match self {
            Self::Visibility(visible) => NativeMutation::Visibility(visible),
            Self::Locked(locked) => NativeMutation::CursorEventsIgnored(locked),
            Self::Blur(blur) => NativeMutation::Backdrop {
                blur,
                opacity: previous.opacity,
            },
            // Opacity used to be renderer-only, and that was the bug. The
            // renderer can fade its own content, but the acrylic sheet behind
            // the webview is not its to fade — leaving it at a fixed tint made
            // lowering opacity look like the colour deepening rather than the
            // overlay becoming see-through.
            Self::Opacity(opacity) => NativeMutation::Backdrop {
                blur: previous.blur,
                opacity,
            },
        }
    }

    fn previous_native(
        self,
        window: &WebviewWindow,
        previous: &OverlayWindowConfig,
    ) -> Result<NativeMutation> {
        Ok(match self {
            // Visibility is observable, so rollback the actual native state
            // rather than assuming configuration and the platform agree.
            Self::Visibility(_) => {
                NativeMutation::Visibility(window.is_visible().map_err(tauri_error)?)
            }
            Self::Locked(_) => NativeMutation::CursorEventsIgnored(previous.locked),
            Self::Blur(_) | Self::Opacity(_) => NativeMutation::Backdrop {
                blur: previous.blur,
                opacity: previous.opacity,
            },
        })
    }
}

trait OverlayGeometry {
    /// Size used the first time an overlay appears on a display.
    fn default_size(self) -> (u32, u32);
    fn title(self) -> &'static str;
}

impl OverlayGeometry for OverlayKind {
    fn default_size(self) -> (u32, u32) {
        match self {
            // Wide enough for a whole spoken sentence. 900px cut most of them
            // in half, and the half it kept was the beginning — the part the
            // reader had already heard.
            OverlayKind::Ticker => (1400, 96),
            OverlayKind::Answer => (720, 460),
        }
    }

    fn title(self) -> &'static str {
        match self {
            OverlayKind::Ticker => "Transcript",
            OverlayKind::Answer => "Answer",
        }
    }
}

// ---------------------------------------------------------------------------
// Displays
// ---------------------------------------------------------------------------

/// Enumerate the monitors currently attached.
///
/// Monitors are queried through a window rather than the app handle because
/// that is the API guaranteed to exist on every platform Tauri supports.
pub fn list_displays(app: &AppHandle) -> Result<Vec<DisplayInfo>> {
    Ok(attached_displays(app)?
        .into_iter()
        .map(|display| {
            let position = display.monitor.position();
            let size = display.monitor.size();
            DisplayInfo {
                primary: display.primary,
                name: display.name,
                x: position.x,
                y: position.y,
                width: size.width,
                height: size.height,
                scale_factor: display.monitor.scale_factor(),
            }
        })
        .collect())
}

fn display_name(monitor: &Monitor, index: usize) -> String {
    monitor
        .name()
        .cloned()
        .unwrap_or_else(|| format!("Display {}", index + 1))
}

fn attached_displays(app: &AppHandle) -> Result<Vec<AttachedDisplay>> {
    let window = any_window(app)?;
    let primary = window
        .primary_monitor()
        .map_err(tauri_error)?
        .map(|monitor| (monitor.name().cloned(), bounds_of(&monitor)));

    Ok(window
        .available_monitors()
        .map_err(tauri_error)?
        .into_iter()
        .enumerate()
        .map(|(index, monitor)| {
            let name = display_name(&monitor, index);
            let bounds = bounds_of(&monitor);
            let is_primary = primary
                .as_ref()
                .is_some_and(|(primary_name, primary_bounds)| {
                    primary_name.as_deref() == monitor.name().map(String::as_str)
                        && *primary_bounds == bounds
                });
            AttachedDisplay {
                name,
                monitor,
                bounds,
                primary: is_primary,
            }
        })
        .collect())
}

fn monitor_identifier(displays: &[AttachedDisplay], monitor: &Monitor) -> Option<String> {
    let bounds = bounds_of(monitor);
    displays
        .iter()
        .find(|display| {
            display.bounds == bounds
                && display.monitor.name().map(String::as_str) == monitor.name().map(String::as_str)
        })
        .or_else(|| displays.iter().find(|display| display.bounds == bounds))
        .map(|display| display.name.clone())
}

fn find_monitor(app: &AppHandle, name: &str) -> Result<Option<Monitor>> {
    Ok(attached_displays(app)?
        .into_iter()
        .find(|display| display.name == name)
        .map(|display| display.monitor))
}

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

/// Return the overlay, creating it if this is the first time it is needed.
pub async fn ensure_overlay(app: &AppHandle, kind: OverlayKind) -> Result<WebviewWindow> {
    if let Some(window) = app.get_webview_window(kind.as_str()) {
        return Ok(window);
    }

    let settings = overlay_settings(app, kind).await;
    let (width, height) = kind.default_size();

    let window = WebviewWindowBuilder::new(
        app,
        kind.as_str(),
        // The renderer routes on this query parameter.
        WebviewUrl::App(format!("index.html?window={}", kind.as_str()).into()),
    )
    .title(kind.title())
    .inner_size(f64::from(width), f64::from(height))
    .decorations(false)
    .transparent(true)
    .always_on_top(true)
    .skip_taskbar(true)
    .shadow(false)
    .resizable(true)
    // Never resized into an unreadable sliver.
    .min_inner_size(
        f64::from(minimum_size(kind).0),
        f64::from(minimum_size(kind).1),
    )
    // Placed before it is shown, so it never flashes in the wrong corner.
    .visible(false)
    .build()
    .map_err(tauri_error)?;

    restore_placement(app, &window, kind, &settings)?;
    app.state::<AppState>().remember_overlay_runtime_geometry(
        kind.as_str(),
        runtime_geometry(window_geometry(&window)?),
    );
    apply_appearance(&window, &settings);
    watch_placement(app, &window, kind);
    // Registered here rather than at startup: the window does not exist until
    // something asks for it, and a handler attached at startup would have been
    // attached to nothing.
    supervise_overlay_raise(app, kind);

    // Remembered as visible is not the same as allowed on screen.
    //
    // This is the deeper half of the sign-in gate for overlays, and the one
    // that actually put a ticker in front of a signed-out user. Creating the
    // window is not only done by "show it" — `set_opacity`, `set_locked`,
    // `set_blur`, `set_display` and the top-pin all call `ensure_overlay`
    // first, and every one of them would have surfaced a window that
    // configuration happened to remember as visible.
    if settings.visible && app.state::<AppState>().auth.is_signed_in().await {
        window.show().map_err(tauri_error)?;
    }

    tracing::info!(overlay = kind.as_str(), "overlay window created");
    Ok(window)
}

/// Position and size the overlay from what was remembered for its display.
/// Park an overlay against the top edge of its display, centred.
///
/// The position somebody wants when they are sharing a screen or looking past
/// the overlay at a call: hard against the top, horizontally centred, entirely
/// on the display rather than half off it.
///
/// Returns the position it moved to, so the caller can tell the window it is
/// pinned. Unpinning is just dragging it, which the existing placement watcher
/// already records — there is nothing to restore and nothing to remember.
pub async fn pin_to_top_centre(app: &AppHandle, kind: OverlayKind) -> Result<()> {
    let window = ensure_overlay(app, kind).await?;
    let size = window.outer_size().map_err(tauri_error)?;

    let settings = app
        .state::<AppState>()
        .config()
        .await
        .overlay
        .slot(kind)
        .clone();
    let monitor = match settings.display.as_deref() {
        Some(name) => find_monitor(app, name)?,
        None => window.current_monitor().map_err(tauri_error)?,
    };
    let Some(monitor) = monitor else {
        return Err(AppError::internal(
            "no display was found to pin the overlay to",
        ));
    };

    let area = monitor.position();
    let width = i32::try_from(monitor.size().width).unwrap_or(i32::MAX);
    let overlay_width = i32::try_from(size.width).unwrap_or(0);
    // Clamped so an overlay wider than the display starts at the left edge
    // rather than at a negative offset that puts its left half off-screen.
    let x = area.x + ((width - overlay_width) / 2).max(0);

    window
        .set_position(PhysicalPosition::new(x, area.y))
        .map_err(tauri_error)?;
    tracing::info!(target: "windows", overlay = kind.as_str(), x, y = area.y, "pinned to the top");
    Ok(())
}

/// The smallest an overlay may be and still be read: below this a remembered
/// size is a mistake, not a choice. The answer window once came back at
/// 160 × 28 px, a sliver hidden under the ticker, and looked like it had not
/// opened at all.
const fn minimum_size(kind: OverlayKind) -> (u32, u32) {
    match kind {
        OverlayKind::Ticker => (300, 60),
        OverlayKind::Answer => (300, 120),
    }
}

/// Whether a remembered size is big enough to show this overlay.
const fn usable_size(kind: OverlayKind, width: u32, height: u32) -> bool {
    let (min_width, min_height) = minimum_size(kind);
    width >= min_width && height >= min_height
}

fn restore_placement(
    app: &AppHandle,
    window: &WebviewWindow,
    kind: OverlayKind,
    settings: &OverlayWindowConfig,
) -> Result<()> {
    let display = settings.display.clone();
    let remembered = display
        .as_deref()
        .and_then(|name| settings.placement(name))
        .copied()
        .filter(|placement| {
            let usable = usable_size(kind, placement.width, placement.height);
            if !usable {
                tracing::warn!(
                    target: "windows",
                    overlay = kind.as_str(),
                    width = placement.width,
                    height = placement.height,
                    "remembered overlay size is too small to read; using the default size and place"
                );
            }
            usable
        });

    if let Some(placement) = remembered {
        window
            .set_size(PhysicalSize::new(placement.width, placement.height))
            .map_err(tauri_error)?;
        window
            .set_position(PhysicalPosition::new(placement.x, placement.y))
            .map_err(tauri_error)?;
        return Ok(());
    }

    // No memory for this display: fall back to a sensible first position.
    let monitor = match display.as_deref() {
        Some(name) => find_monitor(app, name)?,
        None => window.primary_monitor().map_err(tauri_error)?,
    };

    if let Some(monitor) = monitor {
        let position = default_position(kind, &monitor, window.inner_size().map_err(tauri_error)?);
        window.set_position(position).map_err(tauri_error)?;
    }

    Ok(())
}

/// Ticker near the top of the display, answer directly beneath it.
fn default_position(
    kind: OverlayKind,
    monitor: &Monitor,
    window_size: PhysicalSize<u32>,
) -> PhysicalPosition<i32> {
    default_position_in_bounds(kind, bounds_of(monitor), window_size)
}

fn default_position_in_bounds(
    kind: OverlayKind,
    monitor: Bounds,
    window_size: PhysicalSize<u32>,
) -> PhysicalPosition<i32> {
    let x =
        monitor.x + i32::try_from(monitor.width.saturating_sub(window_size.width)).unwrap_or(0) / 2;
    let top = monitor
        .y
        .saturating_add(i32::try_from(monitor.height / 12).unwrap_or(0));
    let y = match kind {
        OverlayKind::Ticker => top,
        // Sits directly under the ticker by default.
        OverlayKind::Answer => {
            let (_, ticker_height) = OverlayKind::Ticker.default_size();
            top.saturating_add(i32::try_from(ticker_height + 16).unwrap_or(0))
        }
    };

    // Keep the full window on-screen when that is possible. If it is larger
    // than the display, anchoring at the display origin is the least-surprising
    // recoverable position and matches the rescue policy.
    let maximum_y = monitor.y.saturating_add(
        i32::try_from(monitor.height.saturating_sub(window_size.height)).unwrap_or(0),
    );

    PhysicalPosition::new(x, y.clamp(monitor.y, maximum_y))
}

/// Click-through and the backdrop are native; the renderer fades its content.
///
/// Opacity is both: the renderer fades what it draws, and the acrylic sheet
/// behind the webview has to thin out by the same amount or the overlay just
/// gets darker as it is made more transparent.
fn apply_appearance(window: &WebviewWindow, settings: &OverlayWindowConfig) {
    if let Err(error) = window.set_ignore_cursor_events(settings.locked) {
        tracing::warn!(%error, "could not set click-through");
    }

    apply_backdrop(window, settings.blur, settings.opacity);

    if let Err(error) = window.emit(OVERLAY_SETTINGS_EVENT, settings) {
        tracing::warn!(%error, "could not publish overlay settings");
    }
}

/// The tint of the acrylic sheet at full opacity.
///
/// Dark, so a bright desktop behind the overlay does not wash out the text.
const BACKDROP_TINT: (u8, u8, u8) = (10, 14, 28);
/// Its alpha at opacity 1.0. Everything below scales from here.
const BACKDROP_ALPHA: f64 = 130.0;

/// Paint the native backdrop for a given blur setting and opacity.
///
/// The acrylic is a real sheet of colour behind the webview, not something the
/// renderer can see or fade. If its alpha stays fixed while the CSS opacity
/// falls, the content fades away to reveal a constant dark rectangle — the
/// overlay gets *darker and flatter* as you make it more transparent, which is
/// the opposite of what the control says it does.
///
/// Scaling the alpha with opacity makes the two layers thin out together, so
/// what shows through at low opacity is the desktop rather than the tint.
fn apply_backdrop(window: &WebviewWindow, enabled: bool, opacity: f64) {
    #[cfg(target_os = "windows")]
    {
        use window_vibrancy::{apply_acrylic, clear_acrylic};

        let result = if enabled {
            let (red, green, blue) = BACKDROP_TINT;
            result_alpha(opacity).map_or_else(
                || clear_acrylic(window),
                |alpha| apply_acrylic(window, Some((red, green, blue, alpha))),
            )
        } else {
            clear_acrylic(window)
        };

        // Acrylic is unavailable in some remote sessions, and an overlay with
        // no blur is still a usable overlay — the glass fill carries it. This
        // must not fail a settings change.
        if let Err(error) = result {
            tracing::debug!(%error, "the native backdrop could not be applied");
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (window, enabled, opacity);
    }
}

/// The acrylic alpha for an opacity, or `None` when there should be no sheet.
///
/// Separated so it can be tested without a window. Below roughly a fifth of
/// full tint the sheet contributes nothing but a faint grey cast, and clearing
/// it entirely is what lets the overlay reach genuinely see-through.
fn result_alpha(opacity: f64) -> Option<u8> {
    let scaled = BACKDROP_ALPHA * opacity.clamp(0.0, 1.0);
    if scaled < 24.0 {
        return None;
    }
    Some(scaled.round().clamp(0.0, 255.0) as u8)
}

/// Persist geometry once the user stops dragging or resizing.
fn watch_placement(app: &AppHandle, window: &WebviewWindow, kind: OverlayKind) {
    let generation = Arc::new(AtomicU64::new(0));
    let handle = app.clone();

    window.on_window_event(move |event| {
        if !matches!(event, WindowEvent::Moved(_) | WindowEvent::Resized(_)) {
            return;
        }

        // Each event supersedes the one before it; only the last one writes.
        let ticket = generation.fetch_add(1, Ordering::SeqCst) + 1;
        let generation = Arc::clone(&generation);
        let handle = handle.clone();

        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(PLACEMENT_DEBOUNCE).await;
            if generation.load(Ordering::SeqCst) != ticket {
                return;
            }
            if let Err(error) = persist_placement(&handle, kind).await {
                tracing::warn!(%error, overlay = kind.as_str(), "could not save overlay placement");
            }
        });
    });
}

async fn persist_placement(app: &AppHandle, kind: OverlayKind) -> Result<()> {
    let state = app.state::<AppState>();
    // Global lock order is overlay placement -> configuration authority.
    // No overlay path may acquire these in the opposite order.
    let _placement_transaction = state.lock_overlay_placement_mutation().await;
    let _config_transaction = state.lock_config_mutation().await;
    let Some(window) = app.get_webview_window(kind.as_str()) else {
        return Ok(());
    };

    // The rollback target comes from configuration authority, not from the
    // already-dragged native window. In particular, a ticker dragged across
    // monitors must return to both the old monitor and old geometry if the
    // authority/runtime commit fails.
    let previous_config = state.config().await;
    let previous = authoritative_rollback_geometry(
        previous_config.overlay.slot(kind),
        state.overlay_runtime_geometry(kind.as_str()),
    )
    .ok_or_else(|| {
        AppError::internal("no authoritative overlay geometry exists for drag rollback")
    })?;
    let position = window.outer_position().map_err(tauri_error)?;
    let size = window.inner_size().map_err(tauri_error)?;
    if !usable_size(kind, size.width, size.height) {
        // Never remembered: the next launch would open it as an unreadable
        // sliver (see `minimum_size`).
        tracing::debug!(target: "windows", overlay = kind.as_str(), width = size.width, height = size.height, "overlay size too small to remember");
        return Ok(());
    }
    let monitor = window.current_monitor().map_err(tauri_error)?;
    let displays = attached_displays(app)?;
    let display = monitor
        .as_ref()
        .and_then(|monitor| monitor_identifier(&displays, monitor));

    let Some(display) = display else {
        // Windows briefly reports no monitor while displays are being
        // reconfigured. Skipping is better than filing the geometry under a
        // guessed display name.
        return Ok(());
    };

    let mut next = previous_config;
    remember_overlay_placement(&mut next, kind, display, WindowGeometry { position, size });
    let config = finish_geometry_transaction(
        state
            .replace_config_with_runtime_barriers_locked(app, next)
            .await,
        || restore_window_geometry(&window, previous),
    )?;
    state.remember_overlay_runtime_geometry(
        kind.as_str(),
        runtime_geometry(WindowGeometry { position, size }),
    );
    publish_overlay_settings(app, kind, config.overlay.slot(kind));
    Ok(())
}

// ---------------------------------------------------------------------------
// Controls
// ---------------------------------------------------------------------------

/// Apply the full settings document while keeping configured overlay geometry
/// and the native windows in one transaction. This is the generic `set_config`
/// path, so it must use the same overlay -> config lock order as drag
/// persistence, display selection, and rescue.
pub async fn set_config(app: &AppHandle, mut next_config: AppConfig) -> Result<AppConfig> {
    next_config.validate()?;
    let state = app.state::<AppState>();
    let _placement_transaction = state.lock_overlay_placement_mutation().await;
    let _config_transaction = state.lock_config_mutation().await;
    // Resolve every requested selected display before changing any window. A
    // typo or an unplug during the transaction therefore leaves both native
    // geometry and configuration untouched.
    let displays = attached_displays(app)?;
    let attached_names: Vec<String> = displays
        .iter()
        .map(|display| display.name.clone())
        .collect();
    validate_requested_overlay_displays(&next_config, &attached_names)?;

    let previous_config = state.config().await;
    let mut updates: Vec<(
        OverlayKind,
        WebviewWindow,
        NativeOverlayState,
        NativeOverlayState,
    )> = Vec::new();
    for kind in OverlayKind::ALL {
        let Some(window) = app.get_webview_window(kind.as_str()) else {
            continue;
        };
        let previous_settings = previous_config.overlay.slot(*kind);
        let previous_geometry = window_geometry(&window)?;
        let previous = NativeOverlayState {
            geometry: previous_geometry,
            visible: window.is_visible().map_err(tauri_error)?,
            locked: previous_settings.locked,
            blur: previous_settings.blur,
            opacity: previous_settings.opacity,
        };
        let selected_display = next_config.overlay.slot(*kind).display.clone();
        let lacked_selected_placement = selected_display
            .as_deref()
            .is_some_and(|display| next_config.overlay.slot(*kind).placement(display).is_none());
        let requested = generic_config_geometry(
            *kind,
            next_config.overlay.slot(*kind),
            &displays,
            previous_geometry.size,
        )?
        .unwrap_or(previous_geometry);
        if next_config.overlay.slot(*kind).display.is_some() {
            // A display-only full-config update still has a concrete native
            // result. Persist that exact result in the same transaction so
            // config and window cannot disagree after restart.
            if lacked_selected_placement {
                remember_overlay_placement(
                    &mut next_config,
                    *kind,
                    selected_display.expect("selected display was checked"),
                    requested,
                );
            }
        }
        let requested_settings = next_config.overlay.slot(*kind);
        updates.push((
            *kind,
            window,
            previous,
            NativeOverlayState {
                geometry: requested,
                visible: requested_settings.visible,
                locked: requested_settings.locked,
                blur: requested_settings.blur,
                opacity: requested_settings.opacity,
            },
        ));
    }

    let mut applied: Vec<(WebviewWindow, NativeOverlayState)> = Vec::new();
    for (_, window, previous, requested) in &updates {
        // Record the rollback target before the first native mutation because
        // a failure can occur after only part of this window was changed.
        applied.push((window.clone(), *previous));
        if let Err(error) = apply_native_overlay_state(window, *requested) {
            return finish_geometry_transaction(Err(error), || restore_native_states(&applied));
        }
    }

    let config =
        commit_overlay_config_locked(app, &state, next_config, || restore_native_states(&applied))
            .await?;

    for (kind, _, _, requested) in updates {
        state
            .remember_overlay_runtime_geometry(kind.as_str(), runtime_geometry(requested.geometry));
    }
    for kind in OverlayKind::ALL {
        publish_overlay_settings(app, *kind, config.overlay.slot(*kind));
    }
    Ok(config)
}

fn validate_requested_overlay_displays(config: &AppConfig, attached: &[String]) -> Result<()> {
    for kind in OverlayKind::ALL {
        let Some(display_name) = config.overlay.slot(*kind).display.as_deref() else {
            continue;
        };
        if !attached.iter().any(|attached| attached == display_name) {
            return Err(AppError::validation(format!(
                "no display named `{display_name}` is attached"
            )));
        }
    }
    Ok(())
}

/// Geometry implied by a full settings replacement for an already-live
/// window. An absent selected display means the caller is not making a native
/// geometry decision. A selected attached display uses its remembered
/// placement, or the same safe default used by set_display.
fn generic_config_geometry(
    kind: OverlayKind,
    settings: &OverlayWindowConfig,
    displays: &[AttachedDisplay],
    current_size: PhysicalSize<u32>,
) -> Result<Option<WindowGeometry>> {
    let Some(display_name) = settings.display.as_deref() else {
        return Ok(None);
    };
    let display = displays
        .iter()
        .find(|display| display.name == display_name)
        .ok_or_else(|| {
            AppError::validation(format!("no display named `{display_name}` is attached"))
        })?;
    if let Some(placement) = settings.placement(display_name) {
        return Ok(Some(WindowGeometry {
            position: PhysicalPosition::new(placement.x, placement.y),
            size: PhysicalSize::new(placement.width, placement.height),
        }));
    }
    Ok(Some(WindowGeometry {
        position: default_position(kind, &display.monitor, current_size),
        size: current_size,
    }))
}

/// Show or hide an overlay.
///
/// **Showing is gated on being signed in, and hiding never is.** The overlays
/// are always-on-top windows that sit over whatever the user is sharing, so an
/// overlay belonging to a session nobody has been admitted to is the worst kind
/// of stray window: it is on screen during somebody else's call, and it
/// announces that this application is running.
///
/// The check is here rather than at the call sites because there are several —
/// the launch restore, the settings panel, a global hotkey, and the offscreen
/// rescue — and a gate that each of them has to remember is a gate that one of
/// them will not.
pub async fn set_visible(app: &AppHandle, kind: OverlayKind, visible: bool) -> Result<()> {
    if visible && !app.state::<AppState>().auth.is_signed_in().await {
        return Err(AppError::NotSignedIn);
    }
    set_overlay_property(app, kind, OverlayPropertyMutation::Visibility(visible)).await
}

/// Put the overlays where the sign-in state says they belong.
///
/// Level-triggered, and called on every change of the auth status rather than
/// at the two or three places a session can start or end. Sign-in, sign-out, a
/// revoked refresh token and the launch check-in all end up here, so none of
/// them needs to remember to do this itself.
pub async fn reconcile_for_auth(app: &AppHandle) {
    if app.state::<AppState>().auth.is_signed_in().await {
        restore_remembered(app).await;
    } else {
        hide_all_without_forgetting(app);
    }
}

/// The ticker's unfolded height in logical pixels (`EXPANDED_HEIGHT` in
/// `Ticker.tsx`). Opened pinned, it grows itself to this.
pub(crate) const TICKER_EXPANDED_HEIGHT: u32 = 520;

/// One window's place: x, y, width, height in physical pixels.
pub(crate) type Rect = (i32, i32, u32, u32);

/// The launch layout inside a display's work area: the app on the left (40 %,
/// at least 480 px), the ticker over the answer on the right — the ticker a
/// third of the height but never less than `ticker_min` (its unfolded height:
/// opened pinned, it grows itself to that and would cover the answer), the
/// answer the rest. Never smaller than the overlays' readable minimum.
pub(crate) fn startup_layout(area: Rect, ticker_min: u32) -> (Rect, Rect, Rect) {
    let (x, y, width, height) = area;
    let main_width = (width * 2 / 5)
        .max(480)
        .min(width.saturating_sub(minimum_size(OverlayKind::Answer).0));
    let right_x = x.saturating_add(i32::try_from(main_width).unwrap_or(0));
    let right_width = width.saturating_sub(main_width);
    let ticker_height = (height / 3)
        .max(160)
        .max(ticker_min)
        .min(height.saturating_sub(minimum_size(OverlayKind::Answer).1));
    let answer_y = y.saturating_add(i32::try_from(ticker_height).unwrap_or(0));
    let answer_height = height.saturating_sub(ticker_height);
    (
        (x, y, main_width, height),
        (right_x, y, right_width, ticker_height),
        (right_x, answer_y, right_width, answer_height),
    )
}

fn place(window: &WebviewWindow, rect: Rect) -> Result<()> {
    let (x, y, width, height) = rect;
    window
        .set_size(PhysicalSize::new(width, height))
        .map_err(tauri_error)?;
    window
        .set_position(PhysicalPosition::new(x, y))
        .map_err(tauri_error)
}

/// Lay the windows out for an interview: the app left, ticker and answer
/// right, filling the work area of the display the app is on. The overlays'
/// placement watcher remembers where they went.
pub async fn arrange_for_interview(app: &AppHandle) -> Result<()> {
    let Some(main) = app.get_webview_window("main") else {
        return Ok(());
    };
    let monitor = match main.current_monitor().map_err(tauri_error)? {
        Some(monitor) => Some(monitor),
        None => main.primary_monitor().map_err(tauri_error)?,
    };
    let Some(monitor) = monitor else {
        return Ok(());
    };
    let area = monitor.work_area();
    // The ticker's unfolded height, in physical pixels on this display.
    let ticker_min = (f64::from(TICKER_EXPANDED_HEIGHT) * monitor.scale_factor()).round() as u32;
    let (main_rect, ticker_rect, answer_rect) = startup_layout(
        (
            area.position.x,
            area.position.y,
            area.size.width,
            area.size.height,
        ),
        ticker_min,
    );
    if main.is_maximized().unwrap_or(false) {
        main.unmaximize().map_err(tauri_error)?;
    }
    place(&main, main_rect)?;
    let ticker = ensure_overlay(app, OverlayKind::Ticker).await?;
    place(&ticker, ticker_rect)?;
    let answer = ensure_overlay(app, OverlayKind::Answer).await?;
    place(&answer, answer_rect)?;
    tracing::info!(target: "windows", ?main_rect, ?ticker_rect, ?answer_rect, "windows arranged: app left, ticker and answer right");
    Ok(())
}

/// At launch: once the session is signed in, show the overlays remembered as
/// visible, then check that they really are on screen and show any that are
/// not.
///
/// Showing them only on a sign-in status event left them hidden whenever the
/// launch check-in finished before the listener was attached, and always in
/// offline admin mode, which emits no status at all: somebody had to click
/// "visible" again before the ticker or the answer window appeared.
pub async fn restore_on_launch(app: &AppHandle) {
    let mut signed_in = false;
    // The launch check-in runs in the background; give it two minutes.
    for _ in 0..240 {
        if app.state::<AppState>().auth.is_signed_in().await {
            signed_in = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    if !signed_in {
        return;
    }
    if app
        .state::<AppState>()
        .config()
        .await
        .overlay
        .arrange_at_start
    {
        if let Err(error) = arrange_for_interview(app).await {
            tracing::warn!(target: "windows", %error, "could not arrange the windows at launch");
        }
    }
    for attempt in 1..=3 {
        restore_remembered(app).await;
        tokio::time::sleep(std::time::Duration::from_millis(1_500)).await;
        let mut missing = Vec::new();
        for kind in OverlayKind::ALL {
            if !overlay_settings(app, *kind).await.visible {
                continue;
            }
            let shown = app
                .get_webview_window(kind.as_str())
                .is_some_and(|window| window.is_visible().unwrap_or(false));
            if !shown {
                missing.push(kind.as_str());
            }
        }
        if missing.is_empty() {
            tracing::info!(target: "windows", attempt, "remembered overlays are on screen");
            return;
        }
        tracing::warn!(target: "windows", attempt, ?missing, "remembered overlays are not on screen yet; showing them again");
    }
}

/// Show the overlays the configuration remembers as visible.
async fn restore_remembered(app: &AppHandle) {
    for kind in OverlayKind::ALL {
        if !overlay_settings(app, *kind).await.visible {
            continue;
        }
        if let Err(error) = set_visible(app, *kind, true).await {
            tracing::warn!(%error, overlay = kind.as_str(), "could not restore overlay");
        }
    }
}

/// Take every overlay off the screen **without** changing what is remembered.
///
/// Deliberately not `set_visible(false)`: that persists, and signing out would
/// then quietly erase the user's overlay layout. Somebody who signs back in
/// should find their windows where they left them, so this hides the native
/// window and leaves the configuration alone.
fn hide_all_without_forgetting(app: &AppHandle) {
    for kind in OverlayKind::ALL {
        if let Some(window) = app.get_webview_window(kind.as_str()) {
            if let Err(error) = window.hide() {
                tracing::warn!(%error, overlay = kind.as_str(), "could not hide overlay");
            }
        }
    }
}

/// Locked overlays are click-through: the mouse reaches whatever is underneath.
pub async fn set_locked(app: &AppHandle, kind: OverlayKind, locked: bool) -> Result<()> {
    set_overlay_property(app, kind, OverlayPropertyMutation::Locked(locked)).await
}

pub async fn set_opacity(app: &AppHandle, kind: OverlayKind, opacity: f64) -> Result<()> {
    if !(0.15..=1.0).contains(&opacity) {
        return Err(AppError::validation(
            "opacity must be between 0.15 and 1.0 to stay both visible and readable",
        ));
    }
    set_overlay_property(app, kind, OverlayPropertyMutation::Opacity(opacity)).await
}

pub async fn set_blur(app: &AppHandle, kind: OverlayKind, blur: bool) -> Result<()> {
    set_overlay_property(app, kind, OverlayPropertyMutation::Blur(blur)).await
}

/// Move an overlay to another monitor, restoring where it last sat there.
pub async fn set_display(app: &AppHandle, kind: OverlayKind, display: &str) -> Result<()> {
    let state = app.state::<AppState>();
    // Lock ordering is shared by set, drag persistence, and rescue. Holding
    // configuration authority across the native move prevents set_config from
    // interleaving a stale selected-display/placement snapshot.
    let _placement_transaction = state.lock_overlay_placement_mutation().await;
    let _config_transaction = state.lock_config_mutation().await;
    // Resolve the monitor only after entering the transaction. Otherwise a
    // concurrent move (or an undock) can make the geometry/config pair stale
    // before this command becomes authoritative.
    let monitor = attached_displays(app)?
        .into_iter()
        .find(|candidate| candidate.name == display)
        .map(|candidate| candidate.monitor)
        .ok_or_else(|| AppError::validation(format!("no display named `{display}` is attached")))?;
    let window = ensure_overlay(app, kind).await?;
    let previous_config = state.config().await;
    let settings = previous_config.overlay.slot(kind).clone();
    let previous = window_geometry(&window)?;

    let next_size = settings
        .placement(display)
        .map_or(previous.size, |placement| {
            PhysicalSize::new(placement.width, placement.height)
        });
    let position = settings.placement(display).map_or_else(
        || default_position(kind, &monitor, next_size),
        |placement| PhysicalPosition::new(placement.x, placement.y),
    );
    let next = WindowGeometry {
        position,
        size: next_size,
    };

    let physical_move = (|| {
        if let Some(placement) = settings.placement(display) {
            window
                .set_size(PhysicalSize::new(placement.width, placement.height))
                .map_err(tauri_error)?;
        }
        window.set_position(position).map_err(tauri_error)
    })();
    finish_geometry_transaction(physical_move, || restore_window_geometry(&window, previous))?;

    let mut next_config = previous_config;
    remember_overlay_placement(&mut next_config, kind, display.to_owned(), next);
    let config = finish_geometry_transaction(
        state
            .replace_config_with_runtime_barriers_locked(app, next_config)
            .await,
        || restore_window_geometry(&window, previous),
    )?;
    state.remember_overlay_runtime_geometry(kind.as_str(), runtime_geometry(next));
    publish_overlay_settings(app, kind, config.overlay.slot(kind));
    Ok(())
}

/// Apply one overlay property as a native/config authority transaction.
///
/// The shared overlay gate deliberately covers even renderer-only opacity:
/// otherwise a property setter could clone an old document while a full
/// `set_config` call is moving a native window, then overwrite that full
/// document after the move completes. Native mutations are applied only after
/// both gates are held and are restored if persistence or a runtime barrier
/// rejects the matching configuration.
async fn set_overlay_property(
    app: &AppHandle,
    kind: OverlayKind,
    mutation: OverlayPropertyMutation,
) -> Result<()> {
    let state = app.state::<AppState>();
    // Global order: overlay authority first, then configuration authority.
    let _placement_transaction = state.lock_overlay_placement_mutation().await;
    let _config_transaction = state.lock_config_mutation().await;
    let previous_config = state.config().await;
    let previous_settings = previous_config.overlay.slot(kind).clone();

    // Every overlay property now has a native consequence — opacity included,
    // because the acrylic tint scales with it — so the window is always needed
    // and the snapshot is always taken while authority is held.
    let requested = mutation.requested_native(&previous_settings);
    let window = ensure_overlay(app, kind).await?;
    let rollback = mutation.previous_native(&window, &previous_settings)?;
    finish_geometry_transaction(apply_native_mutation(&window, requested), || {
        apply_native_mutation(&window, rollback)
    })?;

    // Clone only after both gates are held so this is a merge into the latest
    // full document, never a stale read/clone/write replacement.
    let mut next_config = previous_config;
    mutation.apply_to(next_config.overlay.slot_mut(kind));
    let config = commit_overlay_config_locked(app, &state, next_config, || {
        apply_native_mutation(&window, rollback)
    })
    .await?;

    // Publish only after native state, persisted state, in-memory authority,
    // and runtime barriers all agree.
    publish_overlay_settings(app, kind, config.overlay.slot(kind));

    Ok(())
}

fn publish_overlay_settings(app: &AppHandle, kind: OverlayKind, settings: &OverlayWindowConfig) {
    if let Err(error) = app.emit_to(kind.as_str(), OVERLAY_SETTINGS_EVENT, settings) {
        tracing::warn!(%error, "could not publish overlay settings");
    }
}

fn window_geometry(window: &WebviewWindow) -> Result<WindowGeometry> {
    Ok(WindowGeometry {
        position: window.outer_position().map_err(tauri_error)?,
        size: window.inner_size().map_err(tauri_error)?,
    })
}

fn restore_window_geometry(window: &WebviewWindow, geometry: WindowGeometry) -> Result<()> {
    window.set_size(geometry.size).map_err(tauri_error)?;
    window.set_position(geometry.position).map_err(tauri_error)
}

fn apply_native_overlay_state(window: &WebviewWindow, state: NativeOverlayState) -> Result<()> {
    for mutation in native_mutation_plan(state) {
        apply_native_mutation(window, mutation)?;
    }
    Ok(())
}

fn native_mutation_plan(state: NativeOverlayState) -> [NativeMutation; 4] {
    [
        NativeMutation::Geometry(state.geometry),
        NativeMutation::Visibility(state.visible),
        NativeMutation::CursorEventsIgnored(state.locked),
        NativeMutation::Backdrop {
            blur: state.blur,
            opacity: state.opacity,
        },
    ]
}

fn apply_native_mutation(window: &WebviewWindow, mutation: NativeMutation) -> Result<()> {
    match mutation {
        NativeMutation::Geometry(geometry) => restore_window_geometry(window, geometry),
        NativeMutation::Visibility(visible) => set_native_visibility(window, visible),
        NativeMutation::CursorEventsIgnored(ignored) => window
            .set_ignore_cursor_events(ignored)
            .map_err(tauri_error),
        NativeMutation::Backdrop { blur, opacity } => {
            apply_backdrop(window, blur, opacity);
            Ok(())
        }
    }
}

fn set_native_visibility(window: &WebviewWindow, visible: bool) -> Result<()> {
    if visible {
        window.show().map_err(tauri_error)?;
        window.set_always_on_top(true).map_err(tauri_error)
    } else {
        window.hide().map_err(tauri_error)
    }
}

/// Restore every native property even when an earlier restoration step fails.
/// This is intentionally more exhaustive than the forward apply path: rollback
/// is the last chance to recover a coherent overlay after a partial mutation.
fn restore_native_state(window: &WebviewWindow, state: NativeOverlayState) -> Result<()> {
    let mut failures = Vec::new();
    for mutation in native_mutation_plan(state) {
        if let Err(error) = apply_native_mutation(window, mutation) {
            failures.push(format!("{mutation:?}: {error}"));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(AppError::internal(failures.join("; ")))
    }
}

fn restore_native_states(windows: &[(WebviewWindow, NativeOverlayState)]) -> Result<()> {
    let mut failures = Vec::new();
    for (window, state) in windows.iter().rev() {
        if let Err(error) = restore_native_state(window, *state) {
            failures.push(format!("{}: {error}", window.label()));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(AppError::internal(format!(
            "could not restore native overlay state: {}",
            failures.join("; ")
        )))
    }
}

fn configured_geometry(settings: &OverlayWindowConfig) -> Option<WindowGeometry> {
    let placement = settings
        .display
        .as_deref()
        .and_then(|display| settings.placement(display))?;
    Some(WindowGeometry {
        position: PhysicalPosition::new(placement.x, placement.y),
        size: PhysicalSize::new(placement.width, placement.height),
    })
}

fn authoritative_rollback_geometry(
    settings: &OverlayWindowConfig,
    runtime: Option<OverlayRuntimeGeometry>,
) -> Option<WindowGeometry> {
    configured_geometry(settings).or_else(|| runtime.map(window_geometry_from_runtime))
}

fn runtime_geometry(geometry: WindowGeometry) -> OverlayRuntimeGeometry {
    OverlayRuntimeGeometry {
        x: geometry.position.x,
        y: geometry.position.y,
        width: geometry.size.width,
        height: geometry.size.height,
    }
}

fn window_geometry_from_runtime(geometry: OverlayRuntimeGeometry) -> WindowGeometry {
    WindowGeometry {
        position: PhysicalPosition::new(geometry.x, geometry.y),
        size: PhysicalSize::new(geometry.width, geometry.height),
    }
}

fn restore_window_geometries(windows: &[(WebviewWindow, WindowGeometry)]) -> Result<()> {
    let mut failures = Vec::new();
    for (window, geometry) in windows.iter().rev() {
        if let Err(error) = restore_window_geometry(window, *geometry) {
            failures.push(error.to_string());
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(AppError::internal(format!(
            "could not restore overlay geometry: {}",
            failures.join("; ")
        )))
    }
}

/// Publish overlay configuration through the runtime barrier while the caller
/// owns both overlay/config mutation gates. Generic full-document updates and
/// focused property setters share this commit/rollback boundary.
async fn commit_overlay_config_locked(
    app: &AppHandle,
    state: &AppState,
    next: AppConfig,
    rollback: impl FnOnce() -> Result<()>,
) -> Result<AppConfig> {
    finish_geometry_transaction(
        state
            .replace_config_with_runtime_barriers_locked(app, next)
            .await,
        rollback,
    )
}

/// Complete a native geometry/config transaction. A failed authority commit
/// restores the physical state; if restoration itself fails, return both
/// errors so callers never mistake an inconsistent recovery for success.
fn finish_geometry_transaction<T>(
    result: Result<T>,
    rollback: impl FnOnce() -> Result<()>,
) -> Result<T> {
    match result {
        Ok(value) => Ok(value),
        Err(error) => match rollback() {
            Ok(()) => Err(error),
            Err(rollback_error) => Err(AppError::internal(format!(
                "{error}; physical window rollback also failed: {rollback_error}"
            ))),
        },
    }
}

pub async fn overlay_settings(app: &AppHandle, kind: OverlayKind) -> OverlayWindowConfig {
    app.state::<AppState>()
        .with_config(|config| config.overlay.slot(kind).clone())
        .await
}

// ---------------------------------------------------------------------------
// Display loss
// ---------------------------------------------------------------------------

/// How often the display layout is checked.
///
/// A dock or undock is a thing somebody does deliberately and then looks at the
/// screen, so a couple of seconds is soon enough. Polling is used because Tauri
/// surfaces no monitor-change event, and enumerating monitors is cheap.
const MONITOR_POLL: Duration = Duration::from_secs(2);

/// Move any overlay that is no longer on a screen back onto one.
///
/// Returns the overlays it had to rescue. An empty result is the ordinary case.
pub async fn rescue_offscreen_overlays(app: &AppHandle) -> Result<Vec<OverlayKind>> {
    let state = app.state::<AppState>();
    // One rescue pass is one authority transaction. This excludes both other
    // placement operations and ordinary set_config writers from the initial
    // snapshot through all moves, persistence/runtime barriers, and rollback.
    let _placement_transaction = state.lock_overlay_placement_mutation().await;
    let _config_transaction = state.lock_config_mutation().await;
    let previous_config = state.config().await;
    let mut next_config = previous_config.clone();
    let displays = attached_displays(app)?;
    let monitors: Vec<placement::Bounds> = displays.iter().map(|display| display.bounds).collect();

    if monitors.is_empty() {
        // Every display asleep. Moving windows now would put them somewhere
        // arbitrary and they would need moving again when a screen returns.
        return Ok(Vec::new());
    }

    let primary = displays
        .iter()
        .find(|display| display.primary)
        .map(|display| display.bounds);
    let Some(target) = placement::rescue_target(&monitors, primary) else {
        return Ok(Vec::new());
    };
    let target_display = displays
        .iter()
        .find(|display| display.bounds == target)
        .ok_or_else(|| AppError::internal("display rescue target disappeared"))?;

    let mut rescued = Vec::new();
    let mut physical_rollbacks: Vec<(WebviewWindow, WindowGeometry)> = Vec::new();
    let mut decisions = Vec::new();

    let planning_result: Result<()> = (|| {
        for kind in OverlayKind::ALL {
            let settings = previous_config.overlay.slot(*kind);
            let selected_missing = settings
                .display
                .as_ref()
                .is_some_and(|selected| !displays.iter().any(|display| &display.name == selected));
            let window = app.get_webview_window(kind.as_str());
            let physical = window.as_ref().and_then(|window| {
                let geometry = window_geometry(window).ok()?;
                let outer_size = window.outer_size().ok()?;
                let bounds = Bounds::new(
                    geometry.position.x,
                    geometry.position.y,
                    outer_size.width,
                    outer_size.height,
                );
                Some((geometry, bounds))
            });
            let visible = window
                .as_ref()
                .is_some_and(|window| window.is_visible().unwrap_or(false));
            // Hidden windows keep their remembered geometry unless the selected
            // display itself vanished. In that case leaving the native window on
            // the removed coordinates would strand it the next time it is shown.
            let needs_physical_rescue = physical.as_ref().is_some_and(|(_, bounds)| {
                !placement::is_reachable(*bounds, &monitors) && (visible || selected_missing)
            });

            if !selected_missing && !needs_physical_rescue {
                continue;
            }

            let actual_display = window
                .as_ref()
                .and_then(|window| window.current_monitor().ok().flatten())
                .as_ref()
                .and_then(|monitor| monitor_identifier(&displays, monitor));
            let destination = if needs_physical_rescue {
                target_display.name.clone()
            } else {
                actual_display.unwrap_or_else(|| target_display.name.clone())
            };

            let previous = physical.map(|(geometry, _)| geometry);
            let moved_geometry = if needs_physical_rescue {
                let Some(window) = window.as_ref() else {
                    return Err(AppError::internal(
                        "overlay geometry vanished during rescue",
                    ));
                };
                let Some((geometry, _current)) = physical else {
                    return Err(AppError::internal(
                        "overlay geometry vanished during rescue",
                    ));
                };
                let position = default_position_in_bounds(*kind, target, geometry.size);
                let next = WindowGeometry {
                    position,
                    size: geometry.size,
                };
                physical_rollbacks.push((window.clone(), geometry));
                window.set_position(next.position).map_err(tauri_error)?;
                Some(next)
            } else {
                previous
            };

            if let Some(geometry) = moved_geometry {
                remember_overlay_placement(&mut next_config, *kind, destination.clone(), geometry);
            } else {
                select_overlay_display(&mut next_config, *kind, destination.clone());
            }
            decisions.push((*kind, destination, needs_physical_rescue));
            rescued.push(*kind);
        }
        Ok(())
    })();
    finish_geometry_transaction(planning_result, || {
        restore_window_geometries(&physical_rollbacks)
    })?;

    if rescued.is_empty() {
        return Ok(rescued);
    }

    let config = finish_geometry_transaction(
        state
            .replace_config_with_runtime_barriers_locked(app, next_config)
            .await,
        || restore_window_geometries(&physical_rollbacks),
    )?;

    for (kind, destination, physically_moved) in decisions {
        publish_overlay_settings(app, kind, config.overlay.slot(kind));
        tracing::warn!(
            target: "windows",
            overlay = kind.as_str(),
            display = %destination,
            physically_moved,
            "removed or unreachable overlay display was replaced with an attached display"
        );
    }

    Ok(rescued)
}

/// Watch for displays coming and going.
/// Make closing the main window close the application.
///
/// The overlays are real windows, and Tauri runs until the last one closes. So
/// closing the main window left the ticker and the answer panel on screen with
/// no way back to them, a microphone still open, and a process still running —
/// the application looked shut down while it was still listening.
///
/// Closing the main window is the person saying they are done. Capture and
/// understanding are stopped first, because a recording deserves an orderly
/// end rather than being killed with the process, and only then do the
/// overlays go and the event loop exit.
pub fn supervise_shutdown(app: &AppHandle) {
    let Some(main) = app.get_webview_window("main") else {
        return;
    };
    let handle = app.clone();
    main.on_window_event(move |event| {
        let WindowEvent::CloseRequested { api, .. } = event else {
            return;
        };
        // The close is refused and re-issued by `handle.exit(0)` once the
        // shutdown below has finished. Letting the default close proceed left
        // the cleanup running on a detached task in a race with Tauri tearing
        // the process down — and the losing side of that race is a recording
        // that never got merged.
        api.prevent_close();
        let handle = handle.clone();
        tauri::async_runtime::spawn(async move {
            close_everything(&handle).await;
            handle.exit(0);
        });
    });
}

/// Stop what is running, then take the overlays down.
async fn close_everything(app: &AppHandle) {
    let state = app.state::<crate::state::AppState>();
    // Everything paid ends through the one termination path first.
    crate::ipc::terminate_session(app, crate::lifecycle::EndReason::User).await;

    if state.conversation.is_running().await {
        if let Err(error) = crate::ipc::stop_conversation(app.clone(), state.clone()).await {
            tracing::warn!(target: "windows", %error, "understanding did not stop cleanly");
        }
    }
    if state.transcription.is_running().await {
        if let Err(error) = crate::ipc::stop_transcription(state.clone()).await {
            tracing::warn!(target: "windows", %error, "capture did not stop cleanly");
        }
    }

    // The recording is the one thing here that is not recoverable by starting
    // the application again. `Recorder::stop` is what runs the merge, and
    // without it a closed window leaves the interview as raw segment files with
    // no WAV and no completion marker — and there is no later stop to repair it.
    if state.recorder.is_recording().await {
        match state.recorder.stop().await {
            Ok(completion) => {
                tracing::info!(
                    target: "windows",
                    tracks = completion.tracks.len(),
                    "recording merged on close"
                );
            }
            Err(error) => {
                tracing::warn!(target: "windows", %error, "recording did not merge on close");
            }
        }
    }

    // Last, because both of the above tap it. Stopping capture first would
    // leave the transcription sockets uploading silence, which is the same
    // order the renderer's stop button uses.
    if state.audio.is_running().await {
        state.audio.stop().await;
    }

    // The Kaggle avatar worker ends with JBWhisper, so its GPU is free and the
    // next start does not queue behind it. Here and not only on the event
    // loop's exit: closing the main window ended the process without the
    // stop ever being sent (seen 2026-11-21). Bounded to a few seconds.
    crate::avatar::kaggle::stop_worker(&state.paths.data_dir).await;
    crate::avatar::kaggle::spawn_stop_helper(&state.paths.data_dir);
    // The own cloud GPU is stopped, never destroyed: its data stays and only
    // the disk is billed until JBWhisper opens again.
    let avatar = state.config().await.live.avatar;
    if crate::avatar::cloud::cloud_mode(&avatar) {
        crate::avatar::cloud::stop(&avatar).await;
    }

    for kind in OverlayKind::ALL {
        if let Some(window) = app.get_webview_window(kind.as_str()) {
            if let Err(error) = window.close() {
                tracing::warn!(
                    target: "windows",
                    overlay = kind.as_str(),
                    %error,
                    "overlay did not close"
                );
            }
        }
    }

    tracing::info!(target: "windows", "shut down on main window close");
}

// ---------------------------------------------------------------------------
// Layering
// ---------------------------------------------------------------------------

/// Let the main window come to the front, and let a click on an overlay send it
/// back.
///
/// Always-on-top is right for ninety-nine minutes out of a hundred: the overlay
/// exists to sit over a video call. It is wrong for the hundredth, which is
/// whenever somebody deliberately goes back to the application itself — to
/// change a setting, read a report, attach a vault. The overlays would sit on
/// top of the window the person just asked for, over the exact controls they
/// went there to press, and no amount of dragging the main window helps because
/// the overlay follows it up the stack.
///
/// So the rule is: **the last window you touched is the one in front.**
///
/// * Focusing the main window — clicking it, or restoring it from the taskbar —
///   drops every overlay out of always-on-top. They stay visible and stay where
///   they are; they simply stop winning.
/// * Clicking an overlay puts *that* overlay back on top. Only that one: if you
///   went to the answers you did not necessarily ask for the ticker as well.
/// * Minimising the main window puts them all back on top, because that is
///   somebody clearing the desk to look at the call — and an overlay left
///   behind a browser at that moment is an overlay that has stopped working.
///
/// A locked overlay is click-through and can never be focused, so it can never
/// raise itself. That is why minimise restores everything rather than only what
/// was raised by hand: without it, locking both overlays and then touching the
/// main window would strand them behind it for the rest of the session.
pub fn supervise_layering(app: &AppHandle) {
    if let Some(main) = app.get_webview_window("main") {
        let handle = app.clone();
        main.on_window_event(move |event| {
            match event {
                WindowEvent::Focused(true) => set_overlays_on_top(&handle, false),
                // `Focused(false)` also fires when an overlay is clicked, which
                // must not raise the others. Minimised is the narrower question
                // and the one actually being asked here.
                WindowEvent::Focused(false) => {
                    let minimised = handle
                        .get_webview_window("main")
                        .and_then(|main| main.is_minimized().ok())
                        .unwrap_or(false);
                    // During a run (interview, live, training) the overlays
                    // float whenever the main window is left — switching to a
                    // browser tab or the call included, not only minimising.
                    let running = handle.state::<AppState>().lifecycle.is_active();
                    if minimised || running {
                        set_overlays_on_top(&handle, true);
                    }
                }
                _ => {}
            }
        });
    }
}

/// While a run is on (interview, live, training), keep the overlays in front
/// of everything whenever the main window is not the one in use: checked every
/// two seconds, so another window that took the top — another always-on-top
/// app included — never keeps the ticker and the answer hidden for longer.
/// Outside a run nothing changes: the last window touched stays in front.
pub fn keep_overlays_in_front_during_runs(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
        loop {
            tick.tick().await;
            if !app.state::<AppState>().lifecycle.is_active() {
                continue;
            }
            let main_in_use = app
                .get_webview_window("main")
                .is_some_and(|main| main.is_focused().unwrap_or(false));
            if !main_in_use {
                set_overlays_on_top(&app, true);
            }
        }
    });
}

/// Raise one overlay when it is clicked.
///
/// Called from [`ensure_overlay`] rather than from [`supervise_layering`],
/// because overlays are created on demand: the window does not exist when the
/// application starts, and a handler attached then would be attached to
/// nothing.
fn supervise_overlay_raise(app: &AppHandle, kind: OverlayKind) {
    let Some(window) = app.get_webview_window(kind.as_str()) else {
        return;
    };
    let handle = app.clone();
    window.on_window_event(move |event| {
        if !matches!(event, WindowEvent::Focused(true)) {
            return;
        }
        if let Some(window) = handle.get_webview_window(kind.as_str()) {
            if let Err(error) = window.set_always_on_top(true) {
                tracing::debug!(
                    target: "windows",
                    overlay = kind.as_str(),
                    %error,
                    "overlay could not be raised"
                );
            }
        }
    });
}

/// Minimise the main window.
///
/// The overlays are left exactly as they are. They are separate top-level
/// windows with `skip_taskbar`, so minimising this one does not touch them —
/// which is the whole point: the interview keeps its ticker and its answers
/// while the window that configured it gets out of the way.
///
/// Minimising also fires `Focused(false)` on the main window, and
/// [`supervise_layering`] reads that as "put the overlays back on top". That is
/// the behaviour we want here and it is not a coincidence: both are the same
/// rule, which is that the overlays float whenever the main window is not the
/// thing being used.
pub fn minimise_main(app: &AppHandle) -> Result<()> {
    let main = app
        .get_webview_window("main")
        .ok_or_else(|| AppError::internal("the main window is not open"))?;
    main.minimize().map_err(tauri_error)
}

fn set_overlays_on_top(app: &AppHandle, on_top: bool) {
    for kind in OverlayKind::ALL {
        let Some(window) = app.get_webview_window(kind.as_str()) else {
            continue;
        };
        // A hidden overlay is left alone. Whatever it is, it is not in anyone's
        // way, and `set_native_visibility` puts it back on top when it returns.
        if !window.is_visible().unwrap_or(false) {
            continue;
        }
        if let Err(error) = window.set_always_on_top(on_top) {
            tracing::debug!(
                target: "windows",
                overlay = kind.as_str(),
                on_top,
                %error,
                "overlay layering could not be changed"
            );
        }
    }
}

pub fn supervise_displays(app: &AppHandle) -> tauri::async_runtime::JoinHandle<()> {
    let handle = app.clone();

    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(MONITOR_POLL).await;

            // A failure here is not worth stopping the watch for: the next tick
            // will try again, and the alternative is that one transient error
            // leaves overlays unrescuable for the rest of the session.
            if let Err(error) = rescue_offscreen_overlays(&handle).await {
                tracing::debug!(target: "windows", %error, "display check failed");
            }
        }
    })
}

fn bounds_of(monitor: &Monitor) -> placement::Bounds {
    let position = monitor.position();
    let size = monitor.size();

    placement::Bounds::new(position.x, position.y, size.width, size.height)
}

fn remember_overlay_placement(
    config: &mut AppConfig,
    kind: OverlayKind,
    display: String,
    geometry: WindowGeometry,
) {
    config.overlay.slot_mut(kind).remember(
        display,
        Placement {
            x: geometry.position.x,
            y: geometry.position.y,
            width: geometry.size.width,
            height: geometry.size.height,
        },
    );
}

fn select_overlay_display(config: &mut AppConfig, kind: OverlayKind, display: String) {
    config.overlay.slot_mut(kind).display = Some(display);
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn any_window(app: &AppHandle) -> Result<WebviewWindow> {
    app.get_webview_window("main")
        .or_else(|| app.webview_windows().into_values().next())
        .ok_or_else(|| AppError::internal("no window is open to query displays from"))
}

fn tauri_error(error: tauri::Error) -> AppError {
    AppError::internal(error.to_string())
}

#[cfg(test)]
// Opacity assertions compare against the exact literal that was just written
// into the configuration. These are round-trips, not computed values: an
// epsilon would weaken the check into "roughly the setting we asked for".
#[allow(clippy::float_cmp)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn geometry(x: i32, y: i32, width: u32, height: u32) -> WindowGeometry {
        WindowGeometry {
            position: PhysicalPosition::new(x, y),
            size: PhysicalSize::new(width, height),
        }
    }

    #[test]
    fn failed_authority_commit_rolls_physical_geometry_back() {
        let rolled_back = Cell::new(false);
        let result: Result<()> =
            finish_geometry_transaction(Err(AppError::validation("save failed")), || {
                rolled_back.set(true);
                Ok(())
            });

        assert!(result.is_err());
        assert!(rolled_back.get());
    }

    #[test]
    fn rollback_failure_is_surfaced_with_original_error() {
        let result: Result<()> =
            finish_geometry_transaction(Err(AppError::validation("save failed")), || {
                Err(AppError::internal("move failed"))
            });

        let message = result.expect_err("transaction should fail").to_string();
        assert!(message.contains("save failed"));
        assert!(message.contains("rollback also failed"));
        assert!(message.contains("move failed"));
    }

    #[test]
    fn drag_persistence_updates_actual_display_and_its_geometry() {
        let mut config = AppConfig::default();
        config.overlay.ticker.display = Some("removed".into());
        let expected = geometry(-1280, 40, 900, 96);

        remember_overlay_placement(
            &mut config,
            OverlayKind::Ticker,
            "attached".into(),
            expected,
        );

        let ticker = &config.overlay.ticker;
        assert_eq!(ticker.display.as_deref(), Some("attached"));
        assert_eq!(
            ticker.placement("attached"),
            Some(&Placement {
                x: expected.position.x,
                y: expected.position.y,
                width: expected.size.width,
                height: expected.size.height,
            })
        );
    }

    #[test]
    fn drag_rollback_snapshot_comes_from_configured_display() {
        let mut config = AppConfig::default();
        let authoritative = geometry(-1400, 28, 1200, 90);
        let unrelated = geometry(20, 40, 700, 400);
        remember_overlay_placement(
            &mut config,
            OverlayKind::Ticker,
            "old-monitor".into(),
            authoritative,
        );
        config.overlay.ticker.placements.insert(
            "new-monitor".into(),
            Placement {
                x: unrelated.position.x,
                y: unrelated.position.y,
                width: unrelated.size.width,
                height: unrelated.size.height,
            },
        );

        assert_eq!(
            configured_geometry(&config.overlay.ticker),
            Some(authoritative)
        );
    }

    #[test]
    fn failed_drag_commit_restores_prior_authoritative_geometry() {
        let mut config = AppConfig::default();
        let authoritative = geometry(-1400, 28, 1200, 90);
        remember_overlay_placement(
            &mut config,
            OverlayKind::Ticker,
            "old-monitor".into(),
            authoritative,
        );
        let rollback_target = configured_geometry(&config.overlay.ticker)
            .expect("configured placement is the rollback authority");
        let physical = Cell::new(geometry(2000, 50, 900, 96));

        let result: Result<()> =
            finish_geometry_transaction(Err(AppError::internal("runtime restart failed")), || {
                physical.set(rollback_target);
                Ok(())
            });

        assert!(result.is_err());
        assert_eq!(physical.get(), authoritative);
        assert_eq!(
            config.overlay.ticker.display.as_deref(),
            Some("old-monitor")
        );
    }

    #[test]
    fn first_drag_uses_created_runtime_geometry_when_no_placement_exists() {
        let config = AppConfig::default();
        assert!(configured_geometry(&config.overlay.ticker).is_none());
        let created = OverlayRuntimeGeometry {
            x: 260,
            y: 90,
            width: 1_400,
            height: 96,
        };
        let rollback = authoritative_rollback_geometry(&config.overlay.ticker, Some(created))
            .expect("window creation always records rollback geometry");
        assert_eq!(rollback, geometry(260, 90, 1_400, 96));

        let physical = Cell::new(geometry(2_200, 70, 1_000, 96));
        let result: Result<()> =
            finish_geometry_transaction(Err(AppError::internal("save failed")), || {
                physical.set(rollback);
                Ok(())
            });
        assert!(result.is_err());
        assert_eq!(physical.get(), rollback);
    }

    #[test]
    fn rescuing_removed_ticker_display_triggers_screen_authority_barrier() {
        let mut current = AppConfig::default();
        current.overlay.ticker.display = Some("removed".into());
        let mut rescued = current.clone();

        select_overlay_display(&mut rescued, OverlayKind::Ticker, "primary".into());

        assert_eq!(rescued.overlay.ticker.display.as_deref(), Some("primary"));
        assert!(crate::state::screen_authority_changed(&current, &rescued));
    }

    #[test]
    fn rescue_updates_answer_display_without_changing_screen_authority() {
        let mut current = AppConfig::default();
        current.overlay.ticker.display = Some("ticker".into());
        current.overlay.answer.display = Some("removed".into());
        let mut rescued = current.clone();

        select_overlay_display(&mut rescued, OverlayKind::Answer, "primary".into());

        assert_eq!(rescued.overlay.answer.display.as_deref(), Some("primary"));
        assert!(!crate::state::screen_authority_changed(&current, &rescued));
    }

    /// Both ways an overlay can reach the screen are gated on being signed in.
    ///
    /// Checked against the source, because the alternative needs a running
    /// Tauri app and a real session. It is worth checking at all because the
    /// bug it guards had exactly this shape: `set_visible` looks like the only
    /// way to show an overlay, and it is not — `ensure_overlay` shows the
    /// window on creation whenever configuration remembers it as visible, and
    /// five other functions create windows.
    #[test]
    fn nothing_can_put_an_overlay_on_screen_while_signed_out() {
        let source = include_str!("mod.rs");
        for (marker, why) in [
            ("pub async fn set_visible", "showing an overlay directly"),
            (
                "pub async fn ensure_overlay",
                "creating a window that configuration remembers as visible",
            ),
        ] {
            let body = source
                .split(marker)
                .nth(1)
                .unwrap_or_else(|| panic!("missing {marker}"))
                .split(
                    "
pub ",
                )
                .next()
                .unwrap_or_default();
            let show = body
                .find("window.show()")
                .or_else(|| body.find("OverlayPropertyMutation::Visibility"))
                .unwrap_or_else(|| panic!("{marker} no longer shows anything"));
            let gate = body.find("is_signed_in").unwrap_or_else(|| {
                panic!("{marker} has no sign-in gate, so {why} would work signed out")
            });
            assert!(
                gate < show,
                "{marker} shows the overlay before checking the gate"
            );
        }
    }

    /// The layering rule: the last window you touched is the one in front.
    ///
    /// Checked against the source for the same reason as the sign-in gate
    /// above — the alternative needs a running Tauri app, two real windows and
    /// a way to click them. It is worth checking at all because every one of
    /// these is a silent failure: an overlay that stops floating is not an
    /// error, it is just a window somebody can no longer find, and they find
    /// out about it in the middle of an interview.
    #[test]
    fn touching_the_main_window_yields_the_top_and_touching_an_overlay_takes_it_back() {
        let source = include_str!("mod.rs");
        let supervisor = source
            .split("pub fn supervise_layering")
            .nth(1)
            .expect("supervise_layering is missing")
            .split("\n/// Raise one overlay")
            .next()
            .expect("supervise_layering has no end");

        // Focusing the main window drops the overlays. Restoring from the
        // taskbar focuses too, which is why there is no separate case for it.
        assert!(
            supervisor
                .contains("WindowEvent::Focused(true) => set_overlays_on_top(&handle, false)"),
            "focusing the main window no longer yields the top"
        );
        // Minimising puts them back. `Focused(false)` alone would not do:
        // clicking an overlay also unfocuses the main window, and reading that
        // as "raise everything" would raise the overlay nobody asked for.
        assert!(
            supervisor.contains("is_minimized()")
                && supervisor.contains("set_overlays_on_top(&handle, true)"),
            "minimising the main window no longer restores the overlays"
        );

        // Registered where the window is actually created. Attached in
        // `supervise_layering` instead, it would be attached to nothing:
        // overlays are built on demand and do not exist at startup.
        let ensure = source
            .split("pub async fn ensure_overlay")
            .nth(1)
            .expect("ensure_overlay is missing");
        assert!(
            ensure.contains("supervise_overlay_raise(app, kind);"),
            "a newly created overlay can no longer raise itself when clicked"
        );

        // A hidden overlay is nobody's problem, and `set_native_visibility`
        // puts it back on top when it returns.
        let layering = source
            .split("fn set_overlays_on_top")
            .nth(1)
            .expect("set_overlays_on_top is missing");
        assert!(
            layering.contains("is_visible()"),
            "layering no longer skips hidden overlays"
        );
    }

    #[test]
    fn every_overlay_transaction_uses_overlay_then_config_lock_order() {
        let source = include_str!("mod.rs");
        for marker in [
            "async fn persist_placement",
            "pub async fn set_config",
            "async fn set_overlay_property",
            "pub async fn set_display",
            "pub async fn rescue_offscreen_overlays",
        ] {
            let transaction = source
                .split(marker)
                .nth(1)
                .unwrap_or_else(|| panic!("missing transaction {marker}"));
            let overlay = transaction
                .find("lock_overlay_placement_mutation")
                .unwrap_or_else(|| panic!("missing overlay gate in {marker}"));
            let config = transaction
                .find("lock_config_mutation")
                .unwrap_or_else(|| panic!("missing config gate in {marker}"));
            assert!(overlay < config, "wrong lock order in {marker}");
        }
    }

    #[test]
    fn every_property_setter_routes_through_the_shared_transaction() {
        let source = include_str!("mod.rs");
        for (marker, mutation) in [
            (
                "pub async fn set_visible",
                "OverlayPropertyMutation::Visibility",
            ),
            ("pub async fn set_locked", "OverlayPropertyMutation::Locked"),
            (
                "pub async fn set_opacity",
                "OverlayPropertyMutation::Opacity",
            ),
            ("pub async fn set_blur", "OverlayPropertyMutation::Blur"),
        ] {
            let setter = source
                .split(marker)
                .nth(1)
                .unwrap_or_else(|| panic!("missing setter {marker}"));
            let body = setter
                .split("\n}")
                .next()
                .unwrap_or_else(|| panic!("missing body for {marker}"));
            assert!(body.contains("set_overlay_property"), "{marker}");
            assert!(body.contains(mutation), "{marker}");
        }
    }

    #[test]
    fn property_mutations_merge_without_touching_other_settings() {
        let baseline = OverlayWindowConfig {
            visible: false,
            locked: false,
            opacity: 0.91,
            blur: true,
            display: Some("primary".into()),
            placements: std::collections::BTreeMap::default(),
        };

        for (mutation, verify) in [
            (
                OverlayPropertyMutation::Visibility(true),
                [true, false, false, true],
            ),
            (
                OverlayPropertyMutation::Locked(true),
                [false, true, false, true],
            ),
            (
                OverlayPropertyMutation::Opacity(0.55),
                [false, false, true, true],
            ),
            (
                OverlayPropertyMutation::Blur(false),
                [false, false, false, false],
            ),
        ] {
            let mut next = baseline.clone();
            mutation.apply_to(&mut next);
            assert_eq!(next.visible, verify[0]);
            assert_eq!(next.locked, verify[1]);
            assert_eq!(next.opacity == 0.55, verify[2]);
            assert_eq!(next.blur, verify[3]);
            assert_eq!(next.display, baseline.display);
            assert_eq!(next.placements, baseline.placements);
        }
    }

    #[test]
    fn failed_native_property_commits_restore_each_prior_value() {
        for (prior, requested) in [
            (
                NativeMutation::Visibility(false),
                NativeMutation::Visibility(true),
            ),
            (
                NativeMutation::CursorEventsIgnored(false),
                NativeMutation::CursorEventsIgnored(true),
            ),
            (
                NativeMutation::Backdrop {
                    blur: true,
                    opacity: 1.0,
                },
                NativeMutation::Backdrop {
                    blur: false,
                    opacity: 0.5,
                },
            ),
        ] {
            let physical = Cell::new(requested);
            let result: Result<()> = finish_geometry_transaction(
                Err(AppError::internal("runtime restart failed")),
                || {
                    physical.set(prior);
                    Ok(())
                },
            );

            assert!(result.is_err());
            assert_eq!(physical.get(), prior);
        }
    }

    #[test]
    fn opacity_failure_leaves_authoritative_config_unchanged() {
        let current = AppConfig::default();
        let mut proposed = current.clone();
        OverlayPropertyMutation::Opacity(0.55)
            .apply_to(proposed.overlay.slot_mut(OverlayKind::Answer));

        let result: Result<AppConfig> = finish_geometry_transaction(
            Err(AppError::internal("configuration save failed")),
            || Ok(()),
        );

        assert!(result.is_err());
        assert_eq!(current.overlay.answer.opacity, 0.92);
        assert_eq!(proposed.overlay.answer.opacity, 0.55);
    }

    #[test]
    fn full_config_geometry_failure_restores_all_already_moved_windows() {
        let ticker_before = geometry(10, 20, 1_400, 96);
        let answer_before = geometry(10, 132, 720, 460);
        let ticker = Cell::new(geometry(2_000, 20, 1_400, 96));
        let answer = Cell::new(geometry(2_000, 132, 720, 460));

        let result: Result<()> =
            finish_geometry_transaction(Err(AppError::validation("config save failed")), || {
                ticker.set(ticker_before);
                answer.set(answer_before);
                Ok(())
            });

        assert!(result.is_err());
        assert_eq!(ticker.get(), ticker_before);
        assert_eq!(answer.get(), answer_before);
    }

    #[test]
    fn full_config_rejects_an_unattached_display_without_a_live_overlay() {
        let mut config = AppConfig::default();
        config.overlay.answer.display = Some("unplugged".into());

        let error = validate_requested_overlay_displays(&config, &["primary".into()])
            .expect_err("an absent answer window must not bypass display validation");

        assert!(error.to_string().contains("unplugged"));
    }

    #[test]
    fn full_config_validates_both_overlay_display_selections() {
        let mut config = AppConfig::default();
        config.overlay.ticker.display = Some("primary".into());
        config.overlay.answer.display = Some("secondary".into());
        let attached = vec!["primary".into(), "secondary".into()];

        validate_requested_overlay_displays(&config, &attached)
            .expect("both selected displays are attached");

        config.overlay.ticker.display = Some("removed".into());
        assert!(validate_requested_overlay_displays(&config, &attached).is_err());
    }

    #[test]
    fn native_transaction_plan_covers_every_native_overlay_property() {
        let state = NativeOverlayState {
            geometry: geometry(25, 40, 1_200, 100),
            visible: true,
            locked: true,
            blur: false,
            opacity: 0.9,
        };

        assert_eq!(
            native_mutation_plan(state),
            [
                NativeMutation::Geometry(state.geometry),
                NativeMutation::Visibility(true),
                NativeMutation::CursorEventsIgnored(true),
                NativeMutation::Backdrop {
                    blur: false,
                    opacity: 0.9,
                },
            ]
        );
    }

    #[test]
    fn native_transaction_failure_restores_the_complete_prior_snapshot() {
        let prior = NativeOverlayState {
            geometry: geometry(10, 20, 1_400, 96),
            visible: false,
            locked: false,
            blur: true,
            opacity: 0.8,
        };
        let requested = NativeOverlayState {
            geometry: geometry(2_000, 100, 800, 120),
            visible: true,
            locked: true,
            blur: false,
            opacity: 0.8,
        };
        let physical = Cell::new(requested);

        let result: Result<()> =
            finish_geometry_transaction(Err(AppError::internal("blur apply failed")), || {
                physical.set(prior);
                Ok(())
            });

        assert!(result.is_err());
        assert_eq!(physical.get(), prior);
        assert_eq!(native_mutation_plan(physical.get()).len(), 4);
    }

    #[test]
    fn default_position_uses_the_actual_resized_overlay_dimensions() {
        let monitor = Bounds::new(1_920, 0, 1_280, 720);
        let position =
            default_position_in_bounds(OverlayKind::Ticker, monitor, PhysicalSize::new(1_000, 300));

        assert_eq!(position.x, 1_920 + (1_280 - 1_000) / 2);
        assert_eq!(position.y, 720 / 12);
    }

    #[test]
    fn default_position_clamps_oversized_overlays_to_the_display_origin() {
        let monitor = Bounds::new(-1_280, -200, 1_280, 720);
        let position =
            default_position_in_bounds(OverlayKind::Answer, monitor, PhysicalSize::new(1_600, 900));

        assert_eq!(position, PhysicalPosition::new(-1_280, -200));
    }

    #[test]
    fn answer_default_is_clamped_at_the_bottom_using_its_current_height() {
        let monitor = Bounds::new(0, 0, 800, 400);
        let position =
            default_position_in_bounds(OverlayKind::Answer, monitor, PhysicalSize::new(720, 350));

        assert_eq!(position.x, 40);
        assert_eq!(position.y, 50);
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn launch_puts_the_app_left_and_the_boxes_right_filling_the_screen() {
        // A 1920 x 1080 display with a 48 px taskbar.
        let (main, ticker, answer) = startup_layout((0, 0, 1920, 1032), 520);
        assert_eq!(main, (0, 0, 768, 1032), "the app: the left 40 %");
        assert_eq!(
            ticker,
            (768, 0, 1152, 520),
            "the ticker: top right, its unfolded height"
        );
        assert_eq!(
            answer,
            (768, 520, 1152, 512),
            "the answer: under it, the rest, not covered"
        );
        // Together they fill the work area exactly.
        assert_eq!(main.2 + ticker.2, 1920);
        assert_eq!(ticker.3 + answer.3, 1032);
    }

    #[test]
    fn the_layout_follows_the_display_it_is_on() {
        let (main, ticker, answer) = startup_layout((1920, 0, 2560, 1392), 520);
        assert_eq!(main.0, 1920);
        assert_eq!(ticker.0, 1920 + 1024);
        assert!(usable_size(OverlayKind::Ticker, ticker.2, ticker.3));
        assert!(usable_size(OverlayKind::Answer, answer.2, answer.3));
    }

    #[test]
    fn a_small_screen_still_gets_readable_boxes() {
        let (main, ticker, answer) = startup_layout((0, 0, 1024, 600), 520);
        assert!(main.2 >= 480 || main.2 + 300 == 1024);
        assert!(
            usable_size(OverlayKind::Ticker, ticker.2, ticker.3),
            "{ticker:?}"
        );
        assert!(
            usable_size(OverlayKind::Answer, answer.2, answer.3),
            "{answer:?}"
        );
    }

    #[test]
    fn a_sliver_is_never_a_usable_size() {
        // The answer window that came back hidden under the ticker.
        assert!(!usable_size(OverlayKind::Answer, 160, 28));
        assert!(usable_size(OverlayKind::Answer, 720, 460));
        assert!(
            usable_size(OverlayKind::Ticker, 1400, 96),
            "the ticker's default fits"
        );
    }
}
