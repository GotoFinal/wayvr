//! Interactive overlay of a single KDE Plasma window.
//!
//! The image comes from a KWin window screencast (PipeWire, no portal dialog), so it keeps
//! updating even when the window is covered by other windows. Pointer input is injected the
//! same way screens do it (absolute mouse on the desktop), mapped through the window's live
//! frame geometry. Because a covered window cannot receive clicks, the window is activated
//! (raised + focused) on the first click and the click is replayed once KWin confirms.

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::Context;
use glam::{Affine2, Affine3A, Quat, Vec3, vec2, vec3};
use wlx_capture::{frame::Transform, pipewire::capture::PipewireCapture};
use wlx_common::{
    overlays::{BackendAttrib, BackendAttribValue},
    windowing::OverlayWindowState,
};

use crate::{
    backend::{
        input::{HoverResult, PointerHit},
        task::{OverlayTask, TaskType},
    },
    config::none_if_0,
    overlays::screen::{
        backend::{CaptureType, ScreenBackend},
        capture::new_wlx_capture,
    },
    state::AppState,
    subsystem::{
        hid::WheelDelta,
        input::InputFocus,
        kwin::{KwinRect, KwinStream, KwinStreamState},
    },
    windowing::{
        OverlaySelector,
        backend::{FrameMeta, OverlayBackend, OverlayEventData, RenderResources, ShouldRender},
        window::{OverlayCategory, OverlayWindowConfig},
    },
};

static WINDOW_COUNTER: AtomicUsize = AtomicUsize::new(1);

/// KWin window UUID → name of the overlay showing it (one overlay per window).
static OPEN_WINDOWS: LazyLock<Mutex<HashMap<Arc<str>, Arc<str>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn open_windows() -> std::sync::MutexGuard<'static, HashMap<Arc<str>, Arc<str>>> {
    OPEN_WINDOWS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Name of the overlay already showing `uuid` (or the active window if None), if any.
pub fn existing_overlay(uuid: Option<&str>, app: &AppState) -> Option<Arc<str>> {
    let uuid: Arc<str> = match uuid {
        Some(u) => u.into(),
        None => app.kwin.as_ref()?.active_window()?.uuid,
    };
    open_windows().get(&uuid).cloned()
}

/// How long to wait for KWin to confirm activation before replaying a click anyway.
const ACTIVATION_TIMEOUT: Duration = Duration::from_millis(250);

pub struct KdeWindowBackend {
    name: Arc<str>,
    uuid: Arc<str>,
    stream: Option<KwinStream>,
    screen: Option<ScreenBackend>,
    geometry: Option<KwinRect>,
    /// Button events waiting for the window to become active. Replayed one per frame,
    /// because the HID provider only holds one button change per frame.
    pending: VecDeque<(PointerHit, bool)>,
    activation_requested: Option<Instant>,
    drop_requested: bool,
}

impl KdeWindowBackend {
    fn request_drop(&mut self, app: &mut AppState, why: &str) {
        if self.drop_requested {
            return;
        }
        log::info!("{}: closing window overlay: {why}", self.name);
        self.drop_requested = true;
        self.stream = None;
        app.tasks.enqueue(TaskType::Overlay(OverlayTask::Drop(
            OverlaySelector::Name(self.name.clone()),
        )));
    }

    /// Refresh the window geometry/state from KWin. Returns whether the window is active.
    fn sync(&mut self, app: &mut AppState) -> Option<bool> {
        let info = app.kwin.as_ref()?.window(&self.uuid);
        let Some(info) = info else {
            self.request_drop(app, "window was closed");
            return None;
        };

        if info.geometry != self.geometry
            && let Some(geo) = info.geometry
        {
            self.geometry = Some(geo);
            if let Some(screen) = self.screen.as_mut() {
                screen.logical_pos = vec2(geo.x as f32, geo.y as f32);
                screen.logical_size = vec2(geo.w as f32, geo.h as f32);
                screen.apply_mouse_transform_with_override(Transform::Undefined);
            }
        }
        Some(info.is_active())
    }

    fn activate(&mut self, app: &AppState) {
        if let Some(kwin) = app.kwin.as_ref() {
            kwin.activate(&self.uuid);
        }
        self.activation_requested = Some(Instant::now());
    }

    fn ensure_capture(&mut self, app: &mut AppState) -> bool {
        if self.screen.is_some() {
            return true;
        }
        let Some(stream) = self.stream.as_ref() else {
            return false;
        };
        match stream.state() {
            KwinStreamState::Pending => false,
            KwinStreamState::Created(node_id) => {
                let capture = new_wlx_capture!(app, PipewireCapture::new(self.name.clone(), node_id));
                let screen = ScreenBackend::new_raw(
                    self.name.clone(),
                    app.feats.xr_backend,
                    CaptureType::PipeWire,
                    capture,
                );
                self.screen = Some(screen);
                self.geometry = None; // force transform setup in sync()
                self.sync(app);
                true
            }
            KwinStreamState::Failed(e) => {
                self.request_drop(app, &format!("KWin refused the stream: {e}"));
                false
            }
            KwinStreamState::Closed => {
                self.request_drop(app, "stream closed");
                false
            }
        }
    }

    fn flush_pending(&mut self, app: &mut AppState, active: bool) {
        if self.pending.is_empty() {
            return;
        }
        let timed_out = self
            .activation_requested
            .is_none_or(|t| t.elapsed() > ACTIVATION_TIMEOUT);
        if !active && !timed_out {
            return;
        }
        if let (Some((hit, pressed)), Some(screen)) =
            (self.pending.pop_front(), self.screen.as_mut())
        {
            screen.on_pointer(app, &hit, pressed);
        }
        if self.pending.is_empty() {
            self.activation_requested = None;
        }
    }
}

impl Drop for KdeWindowBackend {
    fn drop(&mut self) {
        let mut open = open_windows();
        if open.get(&self.uuid).is_some_and(|n| *n == self.name) {
            open.remove(&self.uuid);
        }
    }
}

impl OverlayBackend for KdeWindowBackend {
    fn init(&mut self, _app: &mut AppState) -> anyhow::Result<()> {
        Ok(())
    }

    fn should_render(&mut self, app: &mut AppState) -> anyhow::Result<ShouldRender> {
        if !self.ensure_capture(app) {
            return Ok(ShouldRender::Unable);
        }
        if self
            .stream
            .as_ref()
            .is_some_and(|s| s.state() == KwinStreamState::Closed)
        {
            self.request_drop(app, "stream closed");
            return Ok(ShouldRender::Unable);
        }
        let active = self.sync(app).unwrap_or(false);
        self.flush_pending(app, active);

        match self.screen.as_mut() {
            Some(screen) => screen.should_render(app),
            None => Ok(ShouldRender::Unable),
        }
    }

    fn render(&mut self, app: &mut AppState, rdr: &mut RenderResources) -> anyhow::Result<()> {
        match self.screen.as_mut() {
            Some(screen) => screen.render(app, rdr),
            None => Ok(()),
        }
    }

    fn pause(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        self.screen.as_mut().map_or(Ok(()), |s| s.pause(app))
    }

    fn resume(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        self.screen.as_mut().map_or(Ok(()), |s| s.resume(app))
    }

    fn frame_meta(&mut self) -> Option<FrameMeta> {
        self.screen.as_mut().and_then(OverlayBackend::frame_meta)
    }

    fn notify(&mut self, _app: &mut AppState, _event_data: OverlayEventData) -> anyhow::Result<()> {
        Ok(())
    }

    fn on_hover(&mut self, app: &mut AppState, hit: &PointerHit) -> HoverResult {
        if app.input_state.picking_focus.is_picking() {
            app.input_state.stop_picking();
            app.hid_provider
                .set_input_focus(app.wvr_server.as_mut(), InputFocus::PhysicalScreen);
        }

        let active = self.sync(app).unwrap_or(false);
        // Only drive the real mouse while the window is in front; otherwise we would be
        // hovering whatever window happens to cover it on the desktop.
        if active
            && self.pending.is_empty()
            && let Some(screen) = self.screen.as_mut()
        {
            return screen.on_hover(app, hit);
        }
        HoverResult::consume()
    }

    fn on_left(&mut self, _app: &mut AppState, _pointer: usize) {}

    fn on_pointer(&mut self, app: &mut AppState, hit: &PointerHit, pressed: bool) {
        if self.screen.is_none() {
            return;
        }
        let active = self.sync(app).unwrap_or(false);

        if self.pending.is_empty() && (active || !pressed) {
            if let Some(screen) = self.screen.as_mut() {
                screen.on_pointer(app, hit, pressed);
            }
            return;
        }

        if pressed && !active && self.activation_requested.is_none() {
            self.activate(app);
        }
        self.pending.push_back((*hit, pressed));
    }

    fn on_scroll(&mut self, app: &mut AppState, hit: &PointerHit, delta: WheelDelta) {
        let active = self.sync(app).unwrap_or(false);
        if !active {
            // Raise it first; this scroll is dropped, the next ones go through.
            if self.activation_requested.is_none() {
                self.activate(app);
            }
            return;
        }
        self.activation_requested = None;
        if let Some(screen) = self.screen.as_mut() {
            screen.on_scroll(app, hit, delta);
        }
    }

    fn get_interaction_transform(&mut self) -> Option<Affine2> {
        self.screen
            .as_mut()
            .and_then(OverlayBackend::get_interaction_transform)
    }

    fn get_attrib(&self, attrib: BackendAttrib) -> Option<BackendAttribValue> {
        self.screen.as_ref().and_then(|s| s.get_attrib(attrib))
    }

    fn set_attrib(&mut self, app: &mut AppState, value: BackendAttribValue) -> bool {
        self.screen
            .as_mut()
            .is_some_and(|s| s.set_attrib(app, value))
    }
}

pub fn new_kde_window_name() -> Arc<str> {
    format!("W-{}", WINDOW_COUNTER.fetch_add(1, Ordering::Relaxed)).into()
}

/// Create an overlay for the KWin window `uuid`, or the currently active window if `None`.
pub fn new_kde_window(
    name: Arc<str>,
    uuid: Option<&str>,
    app: &mut AppState,
) -> anyhow::Result<OverlayWindowConfig> {
    let kwin = app
        .kwin
        .as_ref()
        .context("KWin integration is not available (not a KDE Plasma Wayland session?)")?;

    let info = match uuid {
        Some(uuid) => kwin.window(uuid).context("window no longer exists")?,
        None => kwin
            .active_window()
            .context("no active window on the desktop")?,
    };
    log::info!(
        "{name}: popping out window \"{}\" ({}) {}",
        info.title,
        info.app_id,
        info.uuid
    );

    let stream = kwin.stream_window(&info.uuid, true);
    open_windows().insert(info.uuid.clone(), name.clone());

    // Keep the on-desktop pixel density: a 1920px wide window gets the size of a screen overlay.
    let width_px = info.geometry.map_or(1280, |g| g.w).max(1) as f32;
    let scale = 1.5 * app.session.config.default_overlay_scale * (width_px / 1920.0).clamp(0.2, 1.5);

    let backend = KdeWindowBackend {
        name: name.clone(),
        uuid: info.uuid.clone(),
        stream: Some(stream),
        screen: None,
        geometry: None,
        pending: VecDeque::new(),
        activation_requested: None,
        drop_requested: false,
    };

    Ok(OverlayWindowConfig {
        name,
        category: OverlayCategory::Mirror,
        show_on_spawn: true,
        input_focus: Some(InputFocus::PhysicalScreen),
        default_state: OverlayWindowState {
            positioning: app.session.config.default_positioning.into(),
            curvature: none_if_0(app.session.config.default_curvature),
            alpha: app.session.config.default_opacity,
            interactable: true,
            grabbable: true,
            transform: Affine3A::from_scale_rotation_translation(
                Vec3::ONE * scale,
                Quat::IDENTITY,
                vec3(0.0, 0.2, -0.35),
            ),
            ..OverlayWindowState::default()
        },
        ..OverlayWindowConfig::from_backend(Box::new(backend))
    })
}
