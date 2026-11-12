//! Whole-screen capture straight from KWin (`zkde_screencast_unstable_v1::stream_output`).
//!
//! Same frames as the xdg-desktop-portal screencast (the portal uses this protocol internally),
//! but without the "Screen Sharing Requested" dialog and its per-app restore tokens. Everything
//! after the PipeWire node is the regular [`ScreenBackend`].

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use glam::{Affine2, Vec2, vec2};
use wlx_capture::{frame::Transform, pipewire::capture::PipewireCapture, wayland::WlxOutput};
use wlx_common::overlays::{BackendAttrib, BackendAttribValue};

use crate::{
    backend::input::{HoverResult, PointerHit},
    overlays::screen::{
        backend::{CaptureType, ScreenBackend},
        capture::new_wlx_capture,
    },
    state::AppState,
    subsystem::{
        hid::WheelDelta,
        kwin::{KwinStream, KwinStreamState},
    },
    windowing::backend::{
        FrameMeta, OverlayBackend, OverlayEventData, RenderResources, ShouldRender,
    },
};

/// Attributes carried over to the next capture when the stream has to be opened again.
const KEPT_ATTRIBS: &[BackendAttrib] = &[
    BackendAttrib::Stereo,
    BackendAttrib::StereoFullFrame,
    BackendAttrib::StereoAdjustMouse,
    BackendAttrib::MouseTransform,
];

const RETRY_MIN: Duration = Duration::from_millis(500);
const RETRY_MAX: Duration = Duration::from_secs(30);

pub struct KwinScreenBackend {
    name: Arc<str>,
    /// None once the stream is gone: KWin closes it when the output goes away (disabled in the
    /// display settings, monitor power cycled) and a new one is needed when it is back.
    stream: Option<KwinStream>,
    screen: Option<ScreenBackend>,
    logical_pos: Vec2,
    logical_size: Vec2,
    retry_at: Instant,
    retry_delay: Duration,
    /// Attributes set (e.g. by layout restore) before the stream was ready.
    pending_attribs: Vec<BackendAttribValue>,
}

impl KwinScreenBackend {
    pub fn new(output: &WlxOutput, stream: KwinStream) -> Self {
        Self {
            name: output.name.clone(),
            stream: Some(stream),
            screen: None,
            logical_pos: vec2(output.logical_pos.0 as f32, output.logical_pos.1 as f32),
            logical_size: vec2(output.logical_size.0 as f32, output.logical_size.1 as f32),
            retry_at: Instant::now(),
            retry_delay: RETRY_MIN,
            pending_attribs: Vec::new(),
        }
    }

    /// The stream is gone: stop showing the screen, ask for a new stream once the output is back.
    fn stream_lost(&mut self, state: &KwinStreamState) {
        self.stream = None;
        if let Some(screen) = self.screen.take() {
            self.pending_attribs = KEPT_ATTRIBS
                .iter()
                .filter_map(|a| screen.get_attrib(*a))
                .collect();
            self.retry_delay = RETRY_MIN;
            log::info!("{}: KWin screen stream ended ({state:?})", self.name);
        } else {
            // Never got a picture: KWin refuses, don't ask in a tight loop.
            self.retry_delay = (self.retry_delay * 2).min(RETRY_MAX);
            log::error!(
                "{}: KWin screen stream unavailable ({state:?}). Set capture_method to a \
                 PipeWire option other than Auto to use the portal instead.",
                self.name
            );
        }
        self.retry_at = Instant::now() + self.retry_delay;
    }

    fn reopen_stream(&mut self, app: &AppState) {
        let now = Instant::now();
        if now < self.retry_at {
            return;
        }
        self.retry_at = now + self.retry_delay;
        // None while KWin has no output with this name.
        self.stream = app
            .kwin
            .as_ref()
            .and_then(|kwin| kwin.stream_output(&self.name, true));
        if self.stream.is_some() {
            log::info!("{}: asked KWin for a new screen stream", self.name);
        }
    }

    fn ensure_capture(&mut self, app: &mut AppState) -> bool {
        let Some(state) = self.stream.as_ref().map(KwinStream::state) else {
            self.reopen_stream(app);
            return false;
        };
        match state {
            KwinStreamState::Pending => false,
            KwinStreamState::Created(_) if self.screen.is_some() => true,
            KwinStreamState::Created(node_id) => {
                log::info!("{}: KWin screen stream ready, PipeWire node {node_id}", self.name);
                let capture = new_wlx_capture!(app, PipewireCapture::new(self.name.clone(), node_id));
                let mut screen = ScreenBackend::new_raw(
                    self.name.clone(),
                    app.feats.xr_backend,
                    CaptureType::PipeWire,
                    capture,
                );
                // the output may have moved since this backend was created
                if let Some(meta) = app.screens.iter().find(|s| s.name == self.name) {
                    self.logical_pos = meta.logical_pos;
                    self.logical_size = meta.logical_size;
                }
                screen.logical_pos = self.logical_pos;
                screen.logical_size = self.logical_size;
                self.retry_delay = RETRY_MIN;
                screen.apply_mouse_transform_with_override(Transform::Undefined);
                for value in self.pending_attribs.drain(..) {
                    screen.set_attrib(app, value);
                }
                self.screen = Some(screen);
                true
            }
            state @ (KwinStreamState::Failed(_) | KwinStreamState::Closed) => {
                self.stream_lost(&state);
                false
            }
        }
    }
}

impl OverlayBackend for KwinScreenBackend {
    fn init(&mut self, _app: &mut AppState) -> anyhow::Result<()> {
        Ok(())
    }
    fn should_render(&mut self, app: &mut AppState) -> anyhow::Result<ShouldRender> {
        if !self.ensure_capture(app) {
            return Ok(ShouldRender::Unable);
        }
        self.screen
            .as_mut()
            .map_or(Ok(ShouldRender::Unable), |s| s.should_render(app))
    }
    fn render(&mut self, app: &mut AppState, rdr: &mut RenderResources) -> anyhow::Result<()> {
        self.screen.as_mut().map_or(Ok(()), |s| s.render(app, rdr))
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
    fn notify(&mut self, app: &mut AppState, event_data: OverlayEventData) -> anyhow::Result<()> {
        self.screen
            .as_mut()
            .map_or(Ok(()), |s| s.notify(app, event_data))
    }
    fn on_hover(&mut self, app: &mut AppState, hit: &PointerHit) -> HoverResult {
        self.screen
            .as_mut()
            .map_or_else(HoverResult::consume, |s| s.on_hover(app, hit))
    }
    fn on_left(&mut self, app: &mut AppState, pointer: usize) {
        if let Some(s) = self.screen.as_mut() {
            s.on_left(app, pointer);
        }
    }
    fn on_pointer(&mut self, app: &mut AppState, hit: &PointerHit, pressed: bool) {
        if let Some(s) = self.screen.as_mut() {
            s.on_pointer(app, hit, pressed);
        }
    }
    fn on_scroll(&mut self, app: &mut AppState, hit: &PointerHit, delta: WheelDelta) {
        if let Some(s) = self.screen.as_mut() {
            s.on_scroll(app, hit, delta);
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
        match self.screen.as_mut() {
            Some(s) => s.set_attrib(app, value),
            None => {
                self.pending_attribs.push(value);
                true
            }
        }
    }
}
