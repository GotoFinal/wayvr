//! KDE Plasma (KWin) integration for single-window overlays.
//!
//! Uses two KWin-private Wayland protocols that KWin only refuses to *sandboxed* clients:
//! - `org_kde_plasma_window_management`: list windows, track title/geometry/active state,
//!   and request activation (same thing the Plasma taskbar does).
//! - `zkde_screencast_unstable_v1`: ask KWin for a PipeWire stream of one window by UUID, or of a
//!   whole output, without going through the xdg-desktop-portal picker dialog.
//!
//! A dedicated thread owns the Wayland event queue and keeps [`KwinShared`] up to date.
//! Requests are sent from the main thread through the (thread-safe) proxies.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
    thread,
};

use anyhow::Context;
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_output::{self, WlOutput},
        wl_registry::{self, WlRegistry},
    },
};
use wayland_protocols_plasma::{
    plasma_window_management::client::{
        org_kde_plasma_window::{self, OrgKdePlasmaWindow},
        org_kde_plasma_window_management::{self, OrgKdePlasmaWindowManagement},
    },
    screencast::v1::client::{
        zkde_screencast_stream_unstable_v1::{self, ZkdeScreencastStreamUnstableV1},
        zkde_screencast_unstable_v1::{self, ZkdeScreencastUnstableV1},
    },
};

const STATE_ACTIVE: u32 = 0x1;
const STATE_MINIMIZED: u32 = 0x2;
const STATE_SKIPTASKBAR: u32 = 0x1000;
const STATE_SKIPSWITCHER: u32 = 0x40000;

/// Logical (compositor-space) rectangle of a window's frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KwinRect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

#[derive(Debug, Clone)]
pub struct KwinWindowInfo {
    pub uuid: Arc<str>,
    pub title: String,
    pub app_id: String,
    pub geometry: Option<KwinRect>,
    pub state: u32,
    /// Monotonic counter, used to keep a stable listing order.
    pub seq: u64,
}

impl KwinWindowInfo {
    pub const fn is_active(&self) -> bool {
        self.state & STATE_ACTIVE != 0
    }
    pub const fn is_minimized(&self) -> bool {
        self.state & STATE_MINIMIZED != 0
    }
    /// Panels, desktop, OSDs etc. – things a user would never want to pop out.
    pub const fn is_ui_chrome(&self) -> bool {
        self.state & (STATE_SKIPTASKBAR | STATE_SKIPSWITCHER) != 0
    }
}

struct WindowEntry {
    info: KwinWindowInfo,
    handle: OrgKdePlasmaWindow,
}

#[derive(Default)]
pub struct KwinShared {
    windows: HashMap<Arc<str>, WindowEntry>,
    /// wl_output connector name (e.g. "DP-3") → its registry id and the output bound on our
    /// connection. Outputs come and go (disabled in the display settings, monitor power cycled).
    outputs: HashMap<Arc<str>, (u32, WlOutput)>,
    next_seq: u64,
    dead: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KwinStreamState {
    Pending,
    Created(u32),
    Failed(String),
    Closed,
}

/// A PipeWire stream of a single window. Closing happens on drop.
pub struct KwinStream {
    state: Arc<Mutex<KwinStreamState>>,
    proxy: ZkdeScreencastStreamUnstableV1,
    conn: Connection,
}

impl KwinStream {
    pub fn state(&self) -> KwinStreamState {
        lock(&self.state).clone()
    }
}

impl Drop for KwinStream {
    fn drop(&mut self) {
        if !matches!(*lock(&self.state), KwinStreamState::Closed) {
            self.proxy.close();
            let _ = self.conn.flush();
        }
    }
}

pub struct KwinManager {
    conn: Connection,
    qh: QueueHandle<KwinDispatch>,
    shared: Arc<Mutex<KwinShared>>,
    screencast: ZkdeScreencastUnstableV1,
    _wm: OrgKdePlasmaWindowManagement,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl KwinManager {
    pub fn is_kde_session() -> bool {
        std::env::var("XDG_CURRENT_DESKTOP")
            .is_ok_and(|d| d.split(':').any(|p| p.eq_ignore_ascii_case("KDE")))
    }

    pub fn new() -> anyhow::Result<Self> {
        let conn = Connection::connect_to_env().context("connect to Wayland")?;
        let (globals, mut queue) = registry_queue_init::<KwinDispatch>(&conn)?;
        let qh = queue.handle();

        let wm: OrgKdePlasmaWindowManagement = globals
            .bind(&qh, 13..=16, ())
            .context("KWin does not expose org_kde_plasma_window_management (v13+) to us")?;
        let screencast: ZkdeScreencastUnstableV1 = globals
            .bind(&qh, 1..=4, ())
            .context("KWin does not expose zkde_screencast_unstable_v1 to us")?;

        let shared = Arc::new(Mutex::new(KwinShared::default()));
        let mut dispatch = KwinDispatch {
            shared: shared.clone(),
        };

        // Outputs, for whole-screen streams. Names arrive with wl_output v4 `name`.
        // Outputs that appear later are bound from the registry events.
        let output_globals: Vec<(u32, u32)> = globals.contents().with_list(|list| {
            list.iter()
                .filter(|g| g.interface == WlOutput::interface().name)
                .map(|g| (g.name, g.version))
                .collect()
        });
        for (name, version) in output_globals {
            if version < 4 {
                log::warn!("wl_output v{version} has no name; KWin screen streams disabled for it");
                continue;
            }
            let _: WlOutput = globals.registry().bind(name, 4, &qh, name);
        }

        // Populate the initial window list (window_with_uuid → get_window_by_uuid → properties).
        for _ in 0..3 {
            queue.roundtrip(&mut dispatch)?;
        }
        {
            let shared = lock(&shared);
            log::info!(
                "KWin integration ready: {} windows, outputs {:?}",
                shared.windows.len(),
                shared.outputs.keys().collect::<Vec<_>>()
            );
        }

        thread::Builder::new()
            .name("kwin-wayland".into())
            .spawn(move || {
                loop {
                    if let Err(e) = queue.blocking_dispatch(&mut dispatch) {
                        log::error!("KWin Wayland connection lost: {e}");
                        lock(&dispatch.shared).dead = true;
                        break;
                    }
                }
            })?;

        Ok(Self {
            conn,
            qh,
            shared,
            screencast,
            _wm: wm,
        })
    }

    /// Windows a user may want to pop out, oldest first.
    pub fn windows(&self) -> Vec<KwinWindowInfo> {
        let shared = lock(&self.shared);
        let mut list: Vec<_> = shared
            .windows
            .values()
            .filter(|e| !e.info.is_ui_chrome() && e.info.geometry.is_some())
            .map(|e| e.info.clone())
            .collect();
        list.sort_by_key(|i| i.seq);
        list
    }

    pub fn window(&self, uuid: &str) -> Option<KwinWindowInfo> {
        lock(&self.shared).windows.get(uuid).map(|e| e.info.clone())
    }

    pub fn active_window(&self) -> Option<KwinWindowInfo> {
        lock(&self.shared)
            .windows
            .values()
            .find(|e| e.info.is_active() && !e.info.is_ui_chrome())
            .map(|e| e.info.clone())
    }

    /// Ask KWin to activate (raise, focus, un-minimize) the window.
    pub fn activate(&self, uuid: &str) {
        if let Some(e) = lock(&self.shared).windows.get(uuid) {
            e.handle.set_state(STATE_ACTIVE, STATE_ACTIVE);
        }
        let _ = self.conn.flush();
    }

    /// Request a PipeWire stream of the given window. `embed_cursor` paints the pointer into it.
    pub fn stream_window(&self, uuid: &str, embed_cursor: bool) -> KwinStream {
        let state = Arc::new(Mutex::new(KwinStreamState::Pending));
        let proxy = self.screencast.stream_window(
            uuid.to_string(),
            pointer_mode(embed_cursor),
            &self.qh,
            state.clone(),
        );
        let _ = self.conn.flush();
        KwinStream {
            state,
            proxy,
            conn: self.conn.clone(),
        }
    }

    /// Request a PipeWire stream of a whole output by connector name (e.g. "DP-3").
    /// None if KWin did not tell us about an output with that name.
    pub fn stream_output(&self, name: &str, embed_cursor: bool) -> Option<KwinStream> {
        let output = lock(&self.shared).outputs.get(name)?.1.clone();
        let state = Arc::new(Mutex::new(KwinStreamState::Pending));
        let proxy = self.screencast.stream_output(
            &output,
            pointer_mode(embed_cursor),
            &self.qh,
            state.clone(),
        );
        let _ = self.conn.flush();
        Some(KwinStream {
            state,
            proxy,
            conn: self.conn.clone(),
        })
    }
}

const fn pointer_mode(embed_cursor: bool) -> u32 {
    if embed_cursor {
        zkde_screencast_unstable_v1::Pointer::Embedded as u32
    } else {
        zkde_screencast_unstable_v1::Pointer::Hidden as u32
    }
}

impl Dispatch<WlOutput, u32> for KwinDispatch {
    fn event(
        state: &mut Self,
        proxy: &WlOutput,
        event: wl_output::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            lock(&state.shared)
                .outputs
                .insert(name.into(), (*global, proxy.clone()));
        }
    }
}

pub struct KwinDispatch {
    shared: Arc<Mutex<KwinShared>>,
}

impl Dispatch<WlRegistry, GlobalListContents> for KwinDispatch {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == WlOutput::interface().name && version >= 4 => {
                let _: WlOutput = registry.bind(name, 4, qh, name);
            }
            wl_registry::Event::GlobalRemove { name } => {
                lock(&state.shared).outputs.retain(|_, (global, output)| {
                    if *global == name {
                        output.release();
                    }
                    *global != name
                });
            }
            _ => {}
        }
    }
}

impl Dispatch<OrgKdePlasmaWindowManagement, ()> for KwinDispatch {
    fn event(
        state: &mut Self,
        proxy: &OrgKdePlasmaWindowManagement,
        event: org_kde_plasma_window_management::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let org_kde_plasma_window_management::Event::WindowWithUuid { uuid, .. } = event {
            let uuid: Arc<str> = uuid.into();
            let mut shared = lock(&state.shared);
            if shared.windows.contains_key(&uuid) {
                return;
            }
            let handle = proxy.get_window_by_uuid(uuid.to_string(), qh, uuid.clone());
            let seq = shared.next_seq;
            shared.next_seq += 1;
            shared.windows.insert(
                uuid.clone(),
                WindowEntry {
                    info: KwinWindowInfo {
                        uuid,
                        title: String::new(),
                        app_id: String::new(),
                        geometry: None,
                        state: 0,
                        seq,
                    },
                    handle,
                },
            );
        }
    }
}

impl Dispatch<OrgKdePlasmaWindow, Arc<str>> for KwinDispatch {
    fn event(
        state: &mut Self,
        proxy: &OrgKdePlasmaWindow,
        event: org_kde_plasma_window::Event,
        uuid: &Arc<str>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut shared = lock(&state.shared);

        if matches!(event, org_kde_plasma_window::Event::Unmapped) {
            shared.windows.remove(uuid);
            if proxy.version() >= 4 {
                proxy.destroy();
            }
            return;
        }

        let Some(entry) = shared.windows.get_mut(uuid) else {
            return;
        };
        let info = &mut entry.info;
        match event {
            org_kde_plasma_window::Event::TitleChanged { title } => info.title = title,
            org_kde_plasma_window::Event::AppIdChanged { app_id } => info.app_id = app_id,
            org_kde_plasma_window::Event::StateChanged { flags } => info.state = flags,
            org_kde_plasma_window::Event::Geometry {
                x,
                y,
                width,
                height,
            } => {
                info.geometry = Some(KwinRect {
                    x,
                    y,
                    w: width,
                    h: height,
                });
            }
            _ => {}
        }
    }
}

impl Dispatch<ZkdeScreencastUnstableV1, ()> for KwinDispatch {
    fn event(
        _: &mut Self,
        _: &ZkdeScreencastUnstableV1,
        _: zkde_screencast_unstable_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZkdeScreencastStreamUnstableV1, Arc<Mutex<KwinStreamState>>> for KwinDispatch {
    fn event(
        _: &mut Self,
        _: &ZkdeScreencastStreamUnstableV1,
        event: zkde_screencast_stream_unstable_v1::Event,
        stream_state: &Arc<Mutex<KwinStreamState>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let new = match event {
            zkde_screencast_stream_unstable_v1::Event::Created { node } => {
                log::info!("KWin stream created, PipeWire node {node}");
                KwinStreamState::Created(node)
            }
            zkde_screencast_stream_unstable_v1::Event::Failed { error } => {
                log::warn!("KWin stream failed: {error}");
                KwinStreamState::Failed(error)
            }
            zkde_screencast_stream_unstable_v1::Event::Closed => KwinStreamState::Closed,
            _ => return,
        };
        *lock(stream_state) = new;
    }
}
