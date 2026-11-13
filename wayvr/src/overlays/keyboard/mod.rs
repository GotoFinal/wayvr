use std::{
    cell::Cell,
    collections::HashMap,
    process::{Child, Command},
    sync::{Arc, atomic::Ordering},
};

use crate::overlays::toast::Toast;
use crate::{
    KEYMAP_CHANGE,
    backend::{
        input::{HoverResult, PointerHit},
        task::{GlobalChange, OverlayTask, TaskType},
    },
    config::none_if_0,
    gui::panel::{GuiPanel, overlay_list::OverlayList, set_list::SetList},
    overlays::keyboard::builder::create_keyboard_panel,
    state::AppState,
    subsystem::hid::{
        ALT, ALTGR, CTRL, KeyModifier, SHIFT, SUPER, VirtualKey, WheelDelta, XkbKeymap,
        get_keymap_wl, get_keymap_x11,
    },
    windowing::{
        backend::{FrameMeta, OverlayBackend, OverlayEventData, RenderResources, ShouldRender},
        window::{OverlayCategory, OverlayWindowConfig},
    },
};
use anyhow::Context;
use glam::{Affine3A, Quat, Vec3, vec3};
use regex::Regex;
use slotmap::{SlotMap, new_key_type};
use smallvec::SmallVec;
use wgui::{
    color::WguiColor,
    event::{InternalStateChangeEvent, MouseButtonEvent, MouseButtonIndex},
    i18n::Translation,
    layout::WidgetID,
};
use wlx_common::windowing::{OverlayWindowState, Positioning};
use wlx_common::{
    config::{AltModifier, GeneralConfig},
    keyboard::KeyboardModel,
    overlays::{BackendAttrib, BackendAttribValue, ToastTopic},
};

pub mod builder;
mod layout;

pub const KEYBOARD_NAME: &str = "kbd";
const AUTO_RELEASE_MODS: [KeyModifier; 5] = [SHIFT, CTRL, ALT, SUPER, ALTGR];
const SYSTEM_LAYOUT_ALIASES: [&str; 5] = ["mozc", "pinyin", "hangul", "sayura", "unikey"];

fn keymap_layouts(config: &GeneralConfig, layout: &layout::Layout) -> Vec<Arc<str>> {
    if config.keyboard_layouts.is_empty() {
        vec![layout.native_layout.as_str().into()]
    } else {
        config.keyboard_layouts.clone()
    }
}

fn default_keyboard_state(app: &AppState, keymap_switch_layouts: Vec<Arc<str>>) -> KeyboardState {
    KeyboardState {
        modifiers: 0,
        alt_modifier: alt_modifier_to_key(app.session.config.keyboard_middle_click_mode),
        processes: vec![],
        overlay_list: OverlayList::default(),
        set_list: SetList::default(),
        clock_12h: app.session.config.clock_12h,
        keymap_switch_layouts,
        keymap_switch_index: 0,
        keymap_switch_pending: false,
        layout_toggle_pending: false,
    }
}

pub fn create_keyboard(app: &mut AppState) -> anyhow::Result<OverlayWindowConfig> {
    let layout = match layout::Layout::load(app.session.config.keyboard_model) {
        Ok(layout) => layout,
        Err(e) => {
            log::error!("{e:?}");
            Toast::new(
                ToastTopic::Error,
                Some(Translation::from_translation_key("SETTINGS")),
                Translation::from_raw_text(e.to_string()),
            )
            .with_timeout(10.)
            .submit(app);

            layout::Layout::load(KeyboardModel::Iso)?
        }
    };

    let auto_labels = layout.auto_labels.unwrap_or(true);

    let width = layout.row_size * 0.05 * app.session.config.keyboard_scale;

    let keymap_switch_layouts = keymap_layouts(&app.session.config, &layout);

    let mut maybe_keymap = app
        .session
        .config
        .keyboard_layouts
        .first()
        .and_then(|name| XkbKeymap::from_name(name, &layout.model).ok())
        .or_else(|| KeyboardBackend::get_initial_keymap(app, &layout.model).ok())
        .or_else(|| {
            keymap_switch_layouts
                .first()
                .and_then(|name| XkbKeymap::from_name(name, &layout.model).ok())
        });

    if let Some(keymap) = maybe_keymap.as_ref() {
        app.hid_provider
            .keymap_changed(app.wvr_server.as_mut(), keymap);
    }

    if !auto_labels {
        maybe_keymap = None;
    }

    let default_state = default_keyboard_state(app, keymap_switch_layouts);

    let mut backend = KeyboardBackend {
        layout_panels: SlotMap::default(),
        layout_ids: HashMap::default(),
        active_layout: KeyboardPanelKey::default(),
        current_keymap: None,
        alt_grid: false,
        altgr_view: false,
        default_state,
        wlx_layout: layout,
        wayland: app.feats.desktop_backend.is_wayland(),
        re_fcitx: Regex::new(r"^keyboard-([^-]+)(?:-([^-]+))?$").unwrap(),
        forced_keymap: app
            .session
            .config
            .default_keymap
            .clone()
            .filter(|s| !s.trim().is_empty()),
    };

    backend.active_layout = backend.add_new_keymap(maybe_keymap.as_ref(), app)?;

    Ok(OverlayWindowConfig {
        name: KEYBOARD_NAME.into(),
        category: OverlayCategory::Keyboard,
        default_state: OverlayWindowState {
            grabbable: true,
            positioning: Positioning::Anchored,
            interactable: true,
            curvature: none_if_0(app.session.config.default_curvature),
            alpha: app.session.config.default_opacity,
            transform: Affine3A::from_scale_rotation_translation(
                Vec3::ONE * width,
                Quat::from_rotation_x(-10f32.to_radians()),
                vec3(0.0, -0.65, -0.5),
            ),
            ..OverlayWindowState::default()
        },
        ..OverlayWindowConfig::from_backend(Box::new(backend))
    })
}

const fn alt_modifier_to_key(m: AltModifier) -> KeyModifier {
    match m {
        AltModifier::Shift => SHIFT,
        AltModifier::Ctrl => CTRL,
        AltModifier::Alt => ALT,
        AltModifier::Super => SUPER,
        AltModifier::AltGr => ALTGR,
        _ => 0,
    }
}

new_key_type! {
    struct KeyboardPanelKey;
}

struct KeyboardBackend {
    layout_panels: SlotMap<KeyboardPanelKey, GuiPanel<KeyboardState>>,
    /// (keymap name, alt grid, AltGr view) → panel
    layout_ids: HashMap<(String, bool, bool), KeyboardPanelKey>,
    active_layout: KeyboardPanelKey,
    /// keymap of the active panel (to build other views of it lazily)
    current_keymap: Option<XkbKeymap>,
    /// showing the alt grid (LAYOUT_TOGGLE)
    alt_grid: bool,
    /// showing the AltGr view (`altgr_labels: held` and AltGr down)
    altgr_view: bool,
    default_state: KeyboardState,
    wlx_layout: layout::Layout,
    wayland: bool,
    re_fcitx: Regex,
    /// `default_keymap` config: fixed layout instead of following the desktop
    forced_keymap: Option<String>,
}

impl KeyboardBackend {
    fn add_new_keymap(
        &mut self,
        keymap: Option<&XkbKeymap>,
        app: &mut AppState,
    ) -> anyhow::Result<KeyboardPanelKey> {
        self.current_keymap = keymap.cloned();
        self.add_view(keymap, self.alt_grid, self.altgr_view, app)
    }

    /// Build the panel for one (keymap, grid, AltGr view) combination.
    fn add_view(
        &mut self,
        keymap: Option<&XkbKeymap>,
        alt_grid: bool,
        altgr_view: bool,
        app: &mut AppState,
    ) -> anyhow::Result<KeyboardPanelKey> {
        let layout = if alt_grid {
            self.wlx_layout.alt().unwrap_or_else(|| self.wlx_layout.clone())
        } else {
            self.wlx_layout.clone()
        };
        let panel =
            create_keyboard_panel(app, keymap, self.default_state.take(), &layout, altgr_view)?;

        let id = self.layout_panels.insert(panel);
        if let Some(layout_name) = keymap.and_then(|k| k.get_name()) {
            self.layout_ids
                .insert((layout_name.into(), alt_grid, altgr_view), id);
        } else {
            log::error!("XKB keymap without a layout!");
        }
        Ok(id)
    }

    /// Switch to the view (grid / AltGr) the keyboard state asks for. Returns whether it changed.
    fn update_view(&mut self, app: &mut AppState) -> anyhow::Result<bool> {
        let state = &mut self.panel().state;
        let toggle = std::mem::take(&mut state.layout_toggle_pending);
        let altgr_down = state.modifiers & ALTGR != 0;

        let want_alt_grid = self.alt_grid ^ (toggle && self.wlx_layout.alt_layout.is_some());
        let want_altgr = altgr_down && self.wlx_layout.altgr_labels == layout::AltGrLabels::Held;
        if want_alt_grid == self.alt_grid && want_altgr == self.altgr_view {
            return Ok(false);
        }
        self.alt_grid = want_alt_grid;
        self.altgr_view = want_altgr;

        let keymap = self.current_keymap.clone();
        let name = keymap.as_ref().and_then(|k| k.get_name()).unwrap_or_default().to_string();
        let new_key = match self.layout_ids.get(&(name, want_alt_grid, want_altgr)) {
            Some(k) => *k,
            None => self.add_view(keymap.as_ref(), want_alt_grid, want_altgr, app)?,
        };
        self.internal_switch_keymap(new_key);
        self.activate_panel(app)?;
        Ok(true)
    }

    /// Init the active panel if new and show the current modifiers on it.
    fn activate_panel(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        let panel = self.panel();
        if !panel.initialized {
            panel.init(app)?;
        }
        panel.push_event(
            app,
            &wgui::event::Event::InternalStateChange(InternalStateChangeEvent { metadata: 0 }),
        );
        Ok(())
    }

    fn switch_keymap(&mut self, keymap: &XkbKeymap, app: &mut AppState) -> anyhow::Result<bool> {
        if !self.wlx_layout.auto_labels.unwrap_or(true) {
            return Ok(false);
        }

        let Some(layout_name) = keymap.get_name() else {
            log::error!("XKB keymap without a layout!");
            return Ok(false);
        };

        let view_key = (layout_name.to_string(), self.alt_grid, self.altgr_view);
        self.current_keymap = Some(keymap.clone());
        if let Some(new_key) = self.layout_ids.get(&view_key) {
            if self.active_layout.eq(new_key) {
                return Ok(false);
            }
            self.internal_switch_keymap(*new_key);
        } else {
            let new_key = self.add_new_keymap(Some(keymap), app)?;
            self.internal_switch_keymap(new_key);
        }
        app.tasks
            .enqueue(TaskType::Overlay(OverlayTask::GlobalChange(
                GlobalChange::Keyboard,
            )));
        Ok(true)
    }

    fn internal_switch_keymap(&mut self, new_key: KeyboardPanelKey) {
        let state_from = self
            .layout_panels
            .get_mut(self.active_layout)
            .unwrap()
            .state
            .take();

        self.active_layout = new_key;

        self.layout_panels
            .get_mut(self.active_layout)
            .unwrap()
            .state = state_from;
    }

    fn get_effective_keymap(&mut self, app: &AppState) -> anyhow::Result<XkbKeymap> {
        if let Some(name) = self.forced_keymap.as_deref() {
            return XkbKeymap::from_name(name.trim(), &self.wlx_layout.model)
                .with_context(|| format!("invalid default_keymap '{name}'"));
        }

        fn get_system_keymap(wayland: bool) -> anyhow::Result<XkbKeymap> {
            if wayland {
                get_keymap_wl()
            } else {
                get_keymap_x11()
            }
        }

        let Ok(fcitx_layout) = app
            .dbus
            .fcitx_keymap()
            .context("Could not keymap via fcitx5, falling back to wayland")
            .inspect_err(|e| log::info!("{e:?}"))
        else {
            return get_system_keymap(self.wayland);
        };

        if let Some(captures) = self.re_fcitx.captures(&fcitx_layout) {
            XkbKeymap::from_model_layout_variant(
                &self.wlx_layout.model,
                captures.get(1).map_or("", |g| g.as_str()),
                captures.get(2).map_or("", |g| g.as_str()),
            )
            .context("layout/variant is invalid")
        } else if SYSTEM_LAYOUT_ALIASES.contains(&fcitx_layout.as_str()) {
            log::debug!("{fcitx_layout} is an IME, switching to system layout.");
            get_system_keymap(self.wayland)
        } else {
            log::warn!("Unknown layout or IME '{fcitx_layout}', using system layout");
            get_system_keymap(self.wayland)
        }
    }

    fn switch_keymap_by_name(
        &mut self,
        keymap_name: &str,
        app: &mut AppState,
    ) -> anyhow::Result<bool> {
        let keymap = XkbKeymap::from_name(keymap_name, &self.wlx_layout.model)?;
        app.hid_provider
            .keymap_changed(app.wvr_server.as_mut(), &keymap);
        self.switch_keymap(&keymap, app)
    }

    fn get_initial_keymap(app: &AppState, model: &str) -> anyhow::Result<XkbKeymap> {
        if let Some(name) = app
            .session
            .config
            .default_keymap
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            log::info!("Using default_keymap '{name}'");
            return XkbKeymap::from_name(name.trim(), model)
                .with_context(|| format!("invalid default_keymap '{name}'"));
        }

        fn get_system_keymap(wayland: bool) -> anyhow::Result<XkbKeymap> {
            if wayland {
                get_keymap_wl()
            } else {
                get_keymap_x11()
            }
        }

        let Ok(fcitx_layout) = app
            .dbus
            .fcitx_keymap()
            .context("Could not keymap via fcitx5, falling back to wayland")
            .inspect_err(|e| log::info!("{e:?}"))
        else {
            return get_system_keymap(app.feats.desktop_backend.is_wayland());
        };

        let re = Regex::new(r"^keyboard-([^-]+)(?:-([^-]+))?$").unwrap();
        if let Some(captures) = re.captures(&fcitx_layout) {
            XkbKeymap::from_model_layout_variant(
                model,
                captures.get(1).map_or("", |g| g.as_str()),
                captures.get(2).map_or("", |g| g.as_str()),
            )
            .context("layout/variant is invalid")
        } else if SYSTEM_LAYOUT_ALIASES.contains(&fcitx_layout.as_str()) {
            log::debug!("{fcitx_layout} is an IME, switching to system layout.");
            get_system_keymap(app.feats.desktop_backend.is_wayland())
        } else {
            log::warn!("Unknown layout or IME '{fcitx_layout}', using system layout");
            get_system_keymap(app.feats.desktop_backend.is_wayland())
        }
    }

    fn auto_switch_keymap(&mut self, app: &mut AppState) -> anyhow::Result<bool> {
        let keymap = self.get_effective_keymap(app)?;
        app.hid_provider
            .keymap_changed(app.wvr_server.as_mut(), &keymap);
        self.switch_keymap(&keymap, app)
    }

    fn panel(&mut self) -> &mut GuiPanel<KeyboardState> {
        self.layout_panels.get_mut(self.active_layout).unwrap() // want panic
    }

    fn rebuild_active_panel(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        let Some(mut shell) = self.layout_panels.remove(self.active_layout) else {
            return Ok(());
        };
        let state = shell.state.take();

        let layout = if self.alt_grid {
            self.wlx_layout.alt().unwrap_or_else(|| self.wlx_layout.clone())
        } else {
            self.wlx_layout.clone()
        };
        match create_keyboard_panel(app, None, state, &layout, self.altgr_view) {
            Ok(panel) => {
                self.active_layout = self.layout_panels.insert(panel);
                Ok(())
            }
            Err(e) => {
                let layouts = keymap_layouts(&app.session.config, &self.wlx_layout);
                shell.state = default_keyboard_state(app, layouts);
                self.active_layout = self.layout_panels.insert(shell);
                log::error!("Could not rebuild the keyboard: {e:?}");
                Err(e)
            }
        }
    }

    fn reload_keymap_switch_layouts(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        let layouts = keymap_layouts(&app.session.config, &self.wlx_layout);
        let first = layouts.first().cloned();

        {
            let state = &mut self.panel().state;
            state.keymap_switch_layouts = layouts;
            state.keymap_switch_index = 0;
            state.keymap_switch_pending = false;
        }

        self.drop_stale_panels();

        if self.wlx_layout.auto_labels.unwrap_or(true) {
            if let Some(first) = first
                && let Err(e) = self.switch_keymap_by_name(&first, app)
            {
                log::warn!("Could not switch to layout '{first}': {e:?}");
            }
            self.drop_orphan_panels();
        } else {
            self.rebuild_active_panel(app)?;
        }

        self.panel().init(app)
    }

    fn drop_stale_panels(&mut self) {
        let active = self.active_layout;
        self.layout_panels.retain(|key, _| key == active);
        self.layout_ids.clear();
    }

    fn drop_orphan_panels(&mut self) {
        let active = self.active_layout;
        self.layout_panels.retain(|key, _| key == active);
        self.layout_ids.retain(|_, key| *key == active);
    }
}

impl OverlayBackend for KeyboardBackend {
    fn init(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        self.panel().init(app)
    }
    fn should_render(&mut self, app: &mut AppState) -> anyhow::Result<ShouldRender> {
        while KEYMAP_CHANGE.swap(false, Ordering::Relaxed) {
            if self
                .auto_switch_keymap(app)
                .inspect_err(|e| log::warn!("{e:?}"))
                .unwrap_or(false)
            {
                self.activate_panel(app)?;
                return Ok(match self.panel().should_render(app)? {
                    ShouldRender::Should | ShouldRender::Can => ShouldRender::Should,
                    ShouldRender::Unable => ShouldRender::Unable,
                });
            }
        }

        if self.panel().state.keymap_switch_pending {
            self.panel().state.keymap_switch_pending = false;
            let layouts = self.panel().state.keymap_switch_layouts.clone();
            let index = self.panel().state.keymap_switch_index;
            if self
                .switch_keymap_by_name(&layouts[index], app)
                .inspect_err(|e| log::warn!("{e:?}"))
                .unwrap_or(false)
            {
                self.activate_panel(app)?;
                return Ok(match self.panel().should_render(app)? {
                    ShouldRender::Should | ShouldRender::Can => ShouldRender::Should,
                    ShouldRender::Unable => ShouldRender::Unable,
                });
            }
        }

        if self
            .update_view(app)
            .inspect_err(|e| log::warn!("keyboard view switch: {e:?}"))
            .unwrap_or(false)
        {
            return Ok(match self.panel().should_render(app)? {
                ShouldRender::Should | ShouldRender::Can => ShouldRender::Should,
                ShouldRender::Unable => ShouldRender::Unable,
            });
        }

        self.panel().should_render(app)
    }
    fn render(&mut self, app: &mut AppState, rdr: &mut RenderResources) -> anyhow::Result<()> {
        self.panel().render(app, rdr)
    }
    fn frame_meta(&mut self) -> Option<FrameMeta> {
        self.panel().frame_meta()
    }
    fn pause(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        self.panel().state.modifiers = 0;
        app.hid_provider
            .set_modifiers_routed(app.wvr_server.as_mut(), 0);
        self.panel().pause(app)
    }
    fn resume(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        self.panel().resume(app)?;
        self.panel().push_event(
            app,
            &wgui::event::Event::InternalStateChange(InternalStateChangeEvent { metadata: 0 }),
        );
        Ok(())
    }

    fn notify(&mut self, app: &mut AppState, event_data: OverlayEventData) -> anyhow::Result<()> {
        if matches!(event_data, OverlayEventData::KeyboardLayoutsChanged) {
            return self.reload_keymap_switch_layouts(app);
        }
        self.panel().notify(app, event_data)
    }

    fn on_pointer(&mut self, app: &mut AppState, hit: &PointerHit, pressed: bool) {
        self.panel().on_pointer(app, hit, pressed);
        self.panel().push_event(
            app,
            &wgui::event::Event::InternalStateChange(InternalStateChangeEvent { metadata: 0 }),
        );
    }
    fn on_scroll(&mut self, app: &mut AppState, hit: &PointerHit, delta: WheelDelta) {
        self.panel().on_scroll(app, hit, delta);
    }
    fn on_left(&mut self, app: &mut AppState, pointer: usize) {
        self.panel().on_left(app, pointer);
    }
    fn on_hover(&mut self, app: &mut AppState, hit: &PointerHit) -> HoverResult {
        self.panel().on_hover(app, hit)
    }
    fn get_interaction_transform(&mut self) -> Option<glam::Affine2> {
        self.panel().get_interaction_transform()
    }
    fn get_attrib(&self, _attrib: BackendAttrib) -> Option<BackendAttribValue> {
        None
    }
    fn set_attrib(&mut self, _app: &mut AppState, _value: BackendAttribValue) -> bool {
        false
    }
}

struct KeyboardState {
    modifiers: KeyModifier,
    alt_modifier: KeyModifier,
    processes: Vec<Child>,
    overlay_list: OverlayList,
    set_list: SetList,
    clock_12h: bool,
    keymap_switch_layouts: Vec<Arc<str>>,
    keymap_switch_index: usize,
    keymap_switch_pending: bool,
    /// a LAYOUT_TOGGLE key was pressed: switch between the main and the alt grid
    layout_toggle_pending: bool,
}

macro_rules! take_and_leave_default {
    ($what:expr) => {{
        let mut x = Default::default();
        std::mem::swap(&mut x, $what);
        x
    }};
}

impl KeyboardState {
    fn take(&mut self) -> Self {
        Self {
            modifiers: self.modifiers,
            alt_modifier: self.alt_modifier,
            processes: take_and_leave_default!(&mut self.processes),
            overlay_list: OverlayList::default(),
            set_list: SetList::default(),
            clock_12h: self.clock_12h,
            keymap_switch_layouts: std::mem::take(&mut self.keymap_switch_layouts),
            keymap_switch_index: self.keymap_switch_index,
            keymap_switch_pending: false,
            layout_toggle_pending: false,
        }
    }
}

fn play_key_click(app: &mut AppState) {
    if app.session.config.keyboard_sound_enabled {
        app.audio.play_sample("key_click");
    }
}

struct ChildWidget {
    id: WidgetID,
    /// color when not hovered (changes with [`LiveLabels`])
    base_color: Cell<WguiColor>,
}

/// One label of a key whose text/highlight follows Shift, Caps Lock and AltGr.
struct LiveLabel {
    id: WidgetID,
    /// text from the keymap/layout, matched against what the key types
    orig: String,
    /// text with no modifiers (letters in the case they type)
    base: String,
    color: WguiColor,
}

/// Labels of a key that types characters, updated when the modifiers change.
struct LiveLabels {
    /// what the key types, per [`layout::typed_index`]
    typed: Box<[String; 8]>,
    labels: SmallVec<[LiveLabel; 3]>,
    /// shows a typed character none of the labels has
    hint: Option<WidgetID>,
    /// [`layout::typed_index`] the labels show
    shown: Cell<usize>,
}

/// `label` shows `typed`: equal, or the same letter in another case.
fn label_shows(label: &str, typed: &str) -> bool {
    !typed.is_empty()
        && (label == typed
            || (label.chars().any(char::is_alphabetic)
                && label.to_lowercase() == typed.to_lowercase()))
}

struct KeyState {
    button_state: KeyButtonData,
    color: WguiColor,
    color2: WguiColor,
    base_border_color: WguiColor,
    cur_border_color: Cell<WguiColor>,
    border: f32,
    drawn_state: Cell<bool>,
    hovered: Cell<bool>,
    labels: SmallVec<[ChildWidget; 4]>,
    sprites: SmallVec<[ChildWidget; 1]>,
    live: Option<LiveLabels>,
}

#[derive(Debug)]
enum KeyButtonData {
    Key {
        vk: VirtualKey,
        pressed: Cell<bool>,
    },
    Modifier {
        modifier: KeyModifier,
        sticky: Cell<bool>,
    },
    Macro {
        verbs: Vec<(VirtualKey, bool)>,
    },
    Exec {
        program: String,
        args: Vec<String>,
        release_program: Option<String>,
        release_args: Vec<String>,
    },
    KeymapSwitch {
        layouts: Vec<Arc<str>>,
    },
    /// switch between the main and the alt key grid
    LayoutToggle,
}

fn handle_press(
    app: &mut AppState,
    key: &KeyState,
    keyboard: &mut KeyboardState,
    button: MouseButtonEvent,
) {
    match &key.button_state {
        KeyButtonData::Key { vk, pressed } => {
            keyboard.modifiers |= match button.index {
                MouseButtonIndex::Right => SHIFT,
                MouseButtonIndex::Middle => keyboard.alt_modifier,
                _ => 0,
            };

            app.hid_provider
                .set_modifiers_routed(app.wvr_server.as_mut(), keyboard.modifiers);
            app.hid_provider
                .send_key_routed(app.wvr_server.as_mut(), *vk, true);
            pressed.set(true);
            play_key_click(app);
        }
        KeyButtonData::Modifier { modifier, sticky } => {
            sticky.set(keyboard.modifiers & *modifier == 0);
            keyboard.modifiers |= *modifier;
            app.hid_provider
                .set_modifiers_routed(app.wvr_server.as_mut(), keyboard.modifiers);
            play_key_click(app);
        }
        KeyButtonData::Macro { verbs } => {
            for (vk, press) in verbs {
                app.hid_provider
                    .send_key_routed(app.wvr_server.as_mut(), *vk, *press);
            }
            play_key_click(app);
        }
        KeyButtonData::Exec { program, args, .. } => {
            // Reap previous processes
            keyboard
                .processes
                .retain_mut(|child| !matches!(child.try_wait(), Ok(Some(_))));

            if let Ok(child) = Command::new(program).args(args).spawn() {
                keyboard.processes.push(child);
            }
            play_key_click(app);
        }
        KeyButtonData::KeymapSwitch { layouts } => {
            if layouts.is_empty() {
                Toast::new(
                    ToastTopic::System,
                    Some(Translation::from_translation_key(
                        "TOAST.NO_KEYMAPS_CONFIGURED",
                    )),
                    Translation::from_translation_key("TOAST.NO_KEYMAPS_CONFIGURED_HELP"),
                )
                .with_timeout(5.)
                .submit(app);
                return;
            }
            keyboard.keymap_switch_index = (keyboard.keymap_switch_index + 1) % layouts.len();
            keyboard.keymap_switch_pending = true;
            play_key_click(app);
        }
        KeyButtonData::LayoutToggle => {
            keyboard.layout_toggle_pending = true;
            play_key_click(app);
        }
    }
}

fn handle_release(app: &mut AppState, key: &KeyState, keyboard: &mut KeyboardState) -> bool {
    match &key.button_state {
        KeyButtonData::Key { vk, pressed } => {
            pressed.set(false);

            for m in &AUTO_RELEASE_MODS {
                if keyboard.modifiers & *m != 0 {
                    keyboard.modifiers &= !*m;
                }
            }
            app.hid_provider
                .send_key_routed(app.wvr_server.as_mut(), *vk, false);
            app.hid_provider
                .set_modifiers_routed(app.wvr_server.as_mut(), keyboard.modifiers);
            true
        }
        KeyButtonData::Modifier { modifier, sticky } => {
            if sticky.get() {
                false
            } else {
                keyboard.modifiers &= !*modifier;
                app.hid_provider
                    .set_modifiers_routed(app.wvr_server.as_mut(), keyboard.modifiers);
                true
            }
        }
        KeyButtonData::Exec {
            release_program,
            release_args,
            ..
        } => {
            // Reap previous processes
            keyboard
                .processes
                .retain_mut(|child| !matches!(child.try_wait(), Ok(Some(_))));

            if let Some(program) = release_program
                && let Ok(child) = Command::new(program).args(release_args).spawn()
            {
                keyboard.processes.push(child);
            }
            true
        }
        _ => true,
    }
}
