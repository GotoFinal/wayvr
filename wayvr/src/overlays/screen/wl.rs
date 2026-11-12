use std::time::{Duration, Instant};

use glam::{DVec2, vec2};
use wgui::log::LogErr;
use wlx_capture::{
    frame::Transform,
    wayland::{WlxClient, WlxOutput},
    wlr_screencopy::WlrScreencopyCapture,
};
use wlx_common::{astr_containers::AStrMapExt, config::CaptureMethod};

use crate::{
    backend::task::{OverlayTask, SpawnPos, TaskType},
    overlays::screen::{backend::CaptureType, create_screen_from_backend, pw::ScreenCastBackend},
    state::{AppState, ScreenMeta},
    windowing::{OverlaySelector, backend::OverlayBackend, window::OverlayWindowConfig},
};

use super::{ScreenCreateData, backend::ScreenBackend, capture::new_wlx_capture};

impl ScreenBackend {
    pub fn new_wlr_screencopy(output: &WlxOutput, app: &AppState) -> Option<Self> {
        let client = WlxClient::new()?;
        let capture = new_wlx_capture!(app, WlrScreencopyCapture::new(client, output.id));
        Some(Self::new_raw(
            output.name.clone(),
            app.feats.xr_backend,
            CaptureType::ScreenCopy,
            capture,
        ))
    }
}

pub fn create_screen_renderer_wl(
    output: &WlxOutput,
    has_wlr_screencopy: bool,
    app: &mut AppState,
) -> anyhow::Result<Box<dyn OverlayBackend>> {
    if matches!(
        app.session.config.capture_method,
        CaptureMethod::ScreenCopyCpu | CaptureMethod::ScreenCopyGpu | CaptureMethod::Auto
    ) && has_wlr_screencopy
        && let Some(mut backend) = ScreenBackend::new_wlr_screencopy(output, app)
    {
        log::info!("{}: Using ScreenCopy capture", output.name);
        backend.logical_pos = vec2(output.logical_pos.0 as f32, output.logical_pos.1 as f32);
        backend.logical_size = vec2(output.logical_size.0 as f32, output.logical_size.1 as f32);
        backend.apply_mouse_transform_with_override(Transform::Undefined);
        return Ok(Box::new(backend));
    }

    // KDE: stream the output straight from KWin. No portal dialog, no restore tokens.
    // Only for Auto, so picking a PipeWire method in settings still forces the portal.
    if matches!(app.session.config.capture_method, CaptureMethod::Auto)
        && let Some(stream) = app
            .kwin
            .as_ref()
            .and_then(|kwin| kwin.stream_output(&output.name, true))
    {
        log::info!("{}: Using KWin screen stream (no portal)", output.name);
        return Ok(Box::new(super::kde_screen::KwinScreenBackend::new(
            output, stream,
        )));
    }

    log::info!("{}: Using Pipewire capture", output.name);
    let display_name = &*output.name;

    // Find existing token by display
    let token = app
        .session
        .pw_tokens
        .arc_get(display_name)
        .map(|x| x.clone().into());

    if token.is_some() {
        log::info!("Found existing Pipewire token for display {display_name}");
    }

    Ok(Box::new(
        ScreenCastBackend::new_wl(output, token, app)
            .log_err("Failed to create screen with screen cast backend")?,
    ))
}

pub fn create_screens_wayland(
    wl: &mut WlxClient,
    app: &mut AppState,
) -> anyhow::Result<ScreenCreateData> {
    let mut screens = vec![];
    let has_wlr_screencopy = wl.maybe_wlr_screencopy_mgr.is_some();

    for output in wl.outputs.values() {
        if app.screens.iter().any(|s| s.name == output.name) {
            continue;
        }

        log::info!(
            "{}: Init screen of res {:?}, logical {:?} at {:?}",
            output.name,
            output.size,
            output.logical_size,
            output.logical_pos,
        );

        let backend = create_screen_renderer_wl(output, has_wlr_screencopy, app)?;
        let window_config = create_screen_from_backend(
            output.name.clone(),
            output.transform,
            &app.session,
            backend,
        );

        let meta = screen_meta(output);

        screens.push((meta, window_config));
    }

    apply_desktop_bounds(wl, app);

    Ok(ScreenCreateData { screens })
}

/// Name wlx-capture gives an output until the compositor has sent the real one.
const UNNAMED_OUTPUT: &str = "Unknown";

fn screen_meta(output: &WlxOutput) -> ScreenMeta {
    ScreenMeta {
        name: output.name.clone(),
        native_handle: output.id,
        logical_pos: vec2(output.logical_pos.0 as f32, output.logical_pos.1 as f32),
        logical_size: vec2(output.logical_size.0 as f32, output.logical_size.1 as f32),
    }
}

fn spawn_new_screen(name: &str, app: &mut AppState) -> Option<OverlayWindowConfig> {
    let wl = app.wl_outputs.take()?;
    let has_wlr_screencopy = wl.maybe_wlr_screencopy_mgr.is_some();

    let config = wl
        .outputs
        .values()
        .find(|o| &*o.name == name)
        .and_then(|output| {
            let backend = create_screen_renderer_wl(output, has_wlr_screencopy, app)
                .inspect_err(|e| log::error!("{name}: could not create screen: {e:?}"))
                .ok()?;
            let mut config = create_screen_from_backend(
                output.name.clone(),
                output.transform,
                &app.session,
                backend,
            );
            config.show_on_spawn = true;
            Some(config)
        });

    app.wl_outputs = Some(wl);
    if config.is_none() {
        // gone again, or no way to capture it; a later output event may try again
        app.screens.retain(|s| &*s.name != name);
    }
    config
}

fn apply_desktop_bounds(wl: &WlxClient, app: &mut AppState) {
    let extent = wl.get_desktop_extent();
    let origin = wl.get_desktop_origin();

    app.hid_provider
        .inner
        .set_desktop_extent(DVec2::new(extent.0 as _, extent.1 as _));
    app.hid_provider
        .inner
        .set_desktop_origin(DVec2::new(origin.0 as _, origin.1 as _));
}

/// Follows outputs that are disabled, enabled, moved, scaled or rotated while running: the pointer
/// is sent in desktop coordinates, so both the desktop bounds and each screen's place in them
/// have to be current. Screen overlays pick their geometry up from `app.screens`.
pub fn sync_outputs(app: &mut AppState) {
    let Some(mut wl) = app.wl_outputs.take() else {
        return;
    };
    wl.dispatch_pending();

    if wl.iter_events().count() > 0 {
        // An output that was just announced has no geometry until its next events.
        let described = |o: &&WlxOutput| o.logical_size.0 > 0 && o.logical_size.1 > 0;

        for screen in &mut app.screens {
            let Some(output) = wl
                .outputs
                .values()
                .filter(described)
                .find(|o| o.name == screen.name)
            else {
                continue;
            };
            let pos = vec2(output.logical_pos.0 as f32, output.logical_pos.1 as f32);
            let size = vec2(output.logical_size.0 as f32, output.logical_size.1 as f32);
            if screen.logical_pos != pos || screen.logical_size != size {
                log::info!("{}: now {size} at {pos}", screen.name);
                screen.logical_pos = pos;
                screen.logical_size = size;
            }
            screen.native_handle = output.id;
        }

        // Screens that were not there at startup get their overlay now.
        for output in wl.outputs.values().filter(described) {
            if output.name.as_ref() == UNNAMED_OUTPUT
                || app.screens.iter().any(|s| s.name == output.name)
            {
                continue;
            }
            log::info!("{}: new screen", output.name);
            app.screens.push(screen_meta(output));

            // A moment later: KWin's own connection has to learn about the output first.
            let name = output.name.clone();
            app.tasks.enqueue_at(
                TaskType::Overlay(OverlayTask::Spawn(
                    OverlaySelector::Name(name.clone()),
                    SpawnPos::Fixed,
                    Box::new(move |app| spawn_new_screen(&name, app)),
                )),
                Instant::now() + Duration::from_millis(500),
            );
        }

        if wl.outputs.values().next().is_some() && wl.outputs.values().all(|o| described(&o)) {
            apply_desktop_bounds(&wl, app);
        }
    }

    app.wl_outputs = Some(wl);
}
