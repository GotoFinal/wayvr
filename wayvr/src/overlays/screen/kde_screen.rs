//! Whole-screen capture straight from KWin (`zkde_screencast_unstable_v1::stream_output`).
//!
//! Same frames as the xdg-desktop-portal screencast (the portal uses this protocol internally),
//! but without the "Screen Sharing Requested" dialog and its per-app restore tokens. Everything
//! after the PipeWire node is the regular [`ScreenBackend`].

use std::sync::Arc;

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

pub struct KwinScreenBackend {
    name: Arc<str>,
    stream: KwinStream,
    screen: Option<ScreenBackend>,
    logical_pos: Vec2,
    logical_size: Vec2,
    failed: bool,
    /// Attributes set (e.g. by layout restore) before the stream was ready.
    pending_attribs: Vec<BackendAttribValue>,
}

impl KwinScreenBackend {
    pub fn new(output: &WlxOutput, stream: KwinStream) -> Self {
        Self {
            name: output.name.clone(),
            stream,
            screen: None,
            logical_pos: vec2(output.logical_pos.0 as f32, output.logical_pos.1 as f32),
            logical_size: vec2(output.logical_size.0 as f32, output.logical_size.1 as f32),
            failed: false,
            pending_attribs: Vec::new(),
        }
    }

    fn ensure_capture(&mut self, app: &mut AppState) -> bool {
        if self.screen.is_some() {
            return true;
        }
        match self.stream.state() {
            KwinStreamState::Pending => false,
            KwinStreamState::Created(node_id) => {
                log::info!("{}: KWin screen stream ready, PipeWire node {node_id}", self.name);
                let capture = new_wlx_capture!(app, PipewireCapture::new(self.name.clone(), node_id));
                let mut screen = ScreenBackend::new_raw(
                    self.name.clone(),
                    app.feats.xr_backend,
                    CaptureType::PipeWire,
                    capture,
                );
                screen.logical_pos = self.logical_pos;
                screen.logical_size = self.logical_size;
                screen.apply_mouse_transform_with_override(Transform::Undefined);
                for value in self.pending_attribs.drain(..) {
                    screen.set_attrib(app, value);
                }
                self.screen = Some(screen);
                true
            }
            state @ (KwinStreamState::Failed(_) | KwinStreamState::Closed) => {
                if !self.failed {
                    self.failed = true;
                    log::error!(
                        "{}: KWin screen stream unavailable ({state:?}). Set capture_method to a \
                         PipeWire option other than Auto to use the portal instead.",
                        self.name
                    );
                }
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
