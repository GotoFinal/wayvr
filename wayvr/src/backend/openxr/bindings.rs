//! Generic OpenXR binding engine.
//!
//! Every distinct input path used by any profile becomes one OpenXR action (bool, f32 or vec2 by
//! the path's last segment). Each frame all of them are sampled and the profile's [`XrBinding`]s are
//! evaluated in code: a binding fires while ALL its inputs are active (chords of any size, inputs
//! from either hand, per-input thresholds, 2D regions, inversion, tap counts).
//! Only bindings of the interaction profile currently active on a hand are evaluated, so profiles
//! that share a path do not interfere.

use std::{
    path::PathBuf,
    time::{Duration, Instant, SystemTime},
};

use glam::Vec2;
use openxr as xr;
use strum::EnumProperty;
use wlx_common::{
    config_io,
    openxr_actions::{
        OpenXrInputProfile, XrBinding, XrBindingAction, XrBindingHand,
        XrPathKind, XrRegion, XrTapCount, xr_path_kind,
    },
    openxr_actions::load_xr_input_profiles,
    openxr_bindings_schema::{DEFAULT_BUTTON_THRESHOLDS, XrInputComponent},
    openxr_controller_profiles::OPENXR_INPUT_PROFILES,
};

use crate::backend::input::PointerState;

/// Max time between the presses of a double / triple tap.
static TAP_WINDOW: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(500),
    Duration::from_millis(750),
];

/// Set WAYVR_LOG_INPUT=1 to log every binding that starts/stops firing, with its input values.
static LOG_INPUT: std::sync::LazyLock<bool> =
    std::sync::LazyLock::new(|| std::env::var_os("WAYVR_LOG_INPUT").is_some_and(|v| v != "0"));

enum SourceAction {
    Bool(xr::Action<bool>),
    Analog(xr::Action<f32>),
    Vec2(xr::Action<xr::Vector2f>),
}

struct Source {
    path: String,
    action: SourceAction,
}

#[derive(Default, Clone, Copy)]
struct SourceValue {
    active: bool,
    b: bool,
    f: f32,
    v: Vec2,
}

struct RtInput {
    source: usize,
    kind: XrPathKind,
    /// [release, press]
    threshold: [f32; 2],
    region: Option<(XrRegion, f32)>,
    invert: bool,
    /// raw (non-inverted) state last frame, for hysteresis
    held: bool,
    /// 1D/2D value read by the action (see `XrBindingAction::reads_value`) instead of being a
    /// condition
    is_value: bool,
}

struct RtBinding {
    profile: xr::Path,
    profile_name: String,
    action: XrBindingAction,
    hand: XrBindingHand,
    inputs: Vec<RtInput>,
    taps: usize,
    tap: TapState,
    firing: bool,
    /// a path of this binding was rejected by the runtime
    disabled: bool,
}

pub(super) struct BindingEngine {
    instance: xr::Instance,
    sources: Vec<Source>,
    values: Vec<SourceValue>,
    bindings: Vec<RtBinding>,
    /// left hand, right hand, head
    hand_paths: [xr::Path; 3],
    current_profiles: [xr::Path; 3],
    frames_until_profile_check: u32,
    /// every input registered (suggested) per profile: all of the controller's inputs, so binding
    /// edits can use any of them without a restart (OpenXR fixes the set at session start)
    profile_sources: Vec<(xr::Path, Vec<usize>)>,
    /// (profile, source) pairs the runtime rejected
    rejected: Vec<(xr::Path, usize)>,
    /// openxr_actions.json5, reloaded when it changes
    config_path: PathBuf,
    config_mtime: Option<SystemTime>,
    frames_until_file_check: u32,
}

impl BindingEngine {
    pub fn new(
        instance: &xr::Instance,
        action_set: &xr::ActionSet,
        profiles: &[OpenXrInputProfile],
    ) -> anyhow::Result<Self> {
        let config_path = config_io::get_config_file_path("openxr_actions.json5");
        let mut me = Self {
            instance: instance.clone(),
            sources: Vec::new(),
            values: Vec::new(),
            bindings: Vec::new(),
            hand_paths: [
                instance.string_to_path("/user/hand/left")?,
                instance.string_to_path("/user/hand/right")?,
                instance.string_to_path("/user/head")?,
            ],
            current_profiles: [xr::Path::NULL; 3],
            frames_until_profile_check: 0,
            profile_sources: Vec::new(),
            rejected: Vec::new(),
            config_mtime: file_mtime(&config_path),
            config_path,
            frames_until_file_check: 0,
        };

        for profile in profiles {
            let Ok(profile_path) = instance.string_to_path(&profile.profile) else {
                log::warn!("Profile not supported: {}", profile.profile);
                continue;
            };
            let mut srcs = Vec::new();

            // all inputs of this controller, from WayVR's controller list
            if let Some(schema) = OPENXR_INPUT_PROFILES
                .iter()
                .find(|p| p.profile_id == profile.profile)
            {
                for up in schema.user_paths {
                    let side = up.hand.as_ref();
                    for sub in up
                        .paths
                        .iter()
                        .filter(|x| !x.kind.get_bool("Hidden").unwrap_or_default())
                    {
                        let base = format!("/user/hand/{side}/input/{}", sub.kind.as_ref());
                        for c in sub
                            .components
                            .iter()
                            .filter(|c| !matches!(c, XrInputComponent::Pose))
                        {
                            srcs.push(me.source_for(action_set, &format!("{base}/{}", c.as_ref()))?);
                        }
                        if sub.components.contains(&XrInputComponent::X)
                            && sub.components.contains(&XrInputComponent::Y)
                        {
                            srcs.push(me.source_for(action_set, &base)?);
                        }
                    }
                }
            }

            for binding in profile.effective_bindings() {
                if let Some(rt) =
                    me.runtime_binding(Some(action_set), profile_path, &profile.profile, &binding)?
                {
                    srcs.extend(rt.inputs.iter().map(|i| i.source));
                    me.bindings.push(rt);
                }
            }
            srcs.sort_unstable();
            srcs.dedup();
            me.profile_sources.push((profile_path, srcs));
        }
        me.values = vec![SourceValue::default(); me.sources.len()];
        log::info!(
            "OpenXR bindings: {} bindings over {} input paths",
            me.bindings.len(),
            me.sources.len()
        );
        Ok(me)
    }

    fn source_for(&mut self, action_set: &xr::ActionSet, path: &str) -> anyhow::Result<usize> {
        if let Some(i) = self.sources.iter().position(|s| s.path == path) {
            return Ok(i);
        }
        let idx = self.sources.len();
        let name = format!("in{idx}");
        let action = match xr_path_kind(path) {
            XrPathKind::Bool => SourceAction::Bool(action_set.create_action(&name, path, &[])?),
            XrPathKind::Analog => {
                SourceAction::Analog(action_set.create_action(&name, path, &[])?)
            }
            XrPathKind::Vec2 => SourceAction::Vec2(action_set.create_action(&name, path, &[])?),
        };
        self.sources.push(Source {
            path: path.to_string(),
            action,
        });
        Ok(idx)
    }

    /// `action_set` None = reload: only inputs registered at startup can be used.
    fn runtime_binding(
        &mut self,
        action_set: Option<&xr::ActionSet>,
        profile: xr::Path,
        profile_name: &str,
        b: &XrBinding,
    ) -> anyhow::Result<Option<RtBinding>> {
        if b.inputs.is_empty() {
            return Ok(None);
        }
        let mut inputs = Vec::with_capacity(b.inputs.len());
        let mut have_value = false;
        for input in &b.inputs {
            let kind = xr_path_kind(&input.path);
            let is_value = b.action.reads_value()
                && !have_value
                && input.region.is_none()
                && !input.invert
                && kind != XrPathKind::Bool;
            have_value |= is_value;
            let source = match (
                self.sources.iter().position(|s| s.path == input.path),
                action_set,
            ) {
                (Some(i), _) => i,
                (None, Some(set)) => self.source_for(set, &input.path)?,
                (None, None) => {
                    log::warn!(
                        "{profile_name}: {:?} binding uses {}, which isn't a known input of this \
                         controller; restart WayVR to use it",
                        b.action,
                        input.path
                    );
                    return Ok(None);
                }
            };
            inputs.push(RtInput {
                source,
                kind,
                threshold: input.threshold.unwrap_or(DEFAULT_BUTTON_THRESHOLDS),
                region: input
                    .region
                    .map(|r| (r, input.deadzone.unwrap_or(r.default_deadzone()))),
                invert: input.invert,
                held: false,
                is_value,
            });
        }
        if b.action.reads_value() && !have_value {
            log::warn!(
                "{profile_name}: {:?} binding without an analog/2D input, ignored",
                b.action
            );
            return Ok(None);
        }
        Ok(Some(RtBinding {
            profile,
            profile_name: profile_name.to_string(),
            action: b.action,
            hand: b.hand,
            inputs,
            taps: match b.taps {
                XrTapCount::Single => 0,
                XrTapCount::Double => 1,
                XrTapCount::Triple => 2,
            },
            tap: TapState::default(),
            firing: false,
            disabled: false,
        }))
    }

    /// OpenXR bindings to suggest for `profile`: (source index, path) of every registered input.
    pub fn suggestions(
        &self,
        instance: &xr::Instance,
        profile: xr::Path,
    ) -> Vec<(usize, xr::Path)> {
        let mut out: Vec<(usize, xr::Path)> = Vec::new();
        for (_, srcs) in self.profile_sources.iter().filter(|(p, _)| *p == profile) {
            for src in srcs {
                match instance.string_to_path(&self.sources[*src].path) {
                    Ok(p) => out.push((*src, p)),
                    Err(_) => log::warn!("Invalid binding path: {}", self.sources[*src].path),
                }
            }
        }
        out
    }

    /// Rebuild the bindings from openxr_actions.json5 (the inputs registered at startup stay).
    pub fn reload(&mut self) {
        let profiles = load_xr_input_profiles();
        let mut bindings = Vec::new();
        for profile in &profiles {
            let Ok(profile_path) = self.instance.string_to_path(&profile.profile) else {
                continue;
            };
            for binding in profile.effective_bindings() {
                match self.runtime_binding(None, profile_path, &profile.profile, &binding) {
                    Ok(Some(mut rt)) => {
                        rt.disabled = rt
                            .inputs
                            .iter()
                            .any(|i| self.rejected.contains(&(profile_path, i.source)));
                        bindings.push(rt);
                    }
                    Ok(None) => {}
                    Err(e) => log::warn!("{}: binding not loaded: {e:?}", profile.profile),
                }
            }
        }
        self.bindings = bindings;
        log::info!(
            "OpenXR bindings reloaded: {} bindings",
            self.bindings.len()
        );
    }

    pub fn binding_for(&self, source: usize, path: xr::Path) -> xr::Binding<'_> {
        match &self.sources[source].action {
            SourceAction::Bool(a) => xr::Binding::new(a, path),
            SourceAction::Analog(a) => xr::Binding::new(a, path),
            SourceAction::Vec2(a) => xr::Binding::new(a, path),
        }
    }

    pub fn source_path(&self, source: usize) -> &str {
        &self.sources[source].path
    }

    /// Disable this profile's bindings that use a path the runtime rejected.
    pub fn reject_source(&mut self, profile: xr::Path, source: usize) {
        self.rejected.push((profile, source));
        for b in self
            .bindings
            .iter_mut()
            .filter(|b| b.profile == profile && b.inputs.iter().any(|i| i.source == source))
        {
            if !b.disabled {
                log::warn!(
                    "{}: {:?} binding disabled, path not supported by the runtime: {}",
                    b.profile_name,
                    b.action,
                    self.sources[source].path
                );
            }
            b.disabled = true;
        }
    }

    /// Read all inputs. Call once per frame after `sync_actions`.
    pub fn sample(&mut self, session: &xr::Session<xr::Vulkan>) -> anyhow::Result<()> {
        if self.frames_until_profile_check == 0 {
            self.frames_until_profile_check = 30;
            for (i, hand) in self.hand_paths.iter().enumerate() {
                self.current_profiles[i] = session
                    .current_interaction_profile(*hand)
                    .unwrap_or(xr::Path::NULL);
            }
        }
        self.frames_until_profile_check -= 1;

        if self.frames_until_file_check == 0 {
            self.frames_until_file_check = 60;
            let mtime = file_mtime(&self.config_path);
            if mtime != self.config_mtime {
                self.config_mtime = mtime;
                log::info!("{} changed, reloading bindings", self.config_path.display());
                self.reload();
            }
        }
        self.frames_until_file_check -= 1;

        for (src, val) in self.sources.iter().zip(self.values.iter_mut()) {
            *val = match &src.action {
                SourceAction::Bool(a) => {
                    let s = a.state(session, xr::Path::NULL)?;
                    SourceValue {
                        active: s.is_active,
                        b: s.current_state,
                        ..Default::default()
                    }
                }
                SourceAction::Analog(a) => {
                    let s = a.state(session, xr::Path::NULL)?;
                    SourceValue {
                        active: s.is_active,
                        f: s.current_state,
                        ..Default::default()
                    }
                }
                SourceAction::Vec2(a) => {
                    let s = a.state(session, xr::Path::NULL)?;
                    SourceValue {
                        active: s.is_active,
                        v: Vec2::new(s.current_state.x, s.current_state.y),
                        ..Default::default()
                    }
                }
            };
        }
        Ok(())
    }

    /// Evaluate the bindings of `hand` into `now` (fields are OR-ed, values take the largest).
    pub fn evaluate(&mut self, hand: XrBindingHand, now: &mut PointerState) {
        let current = self.current_profiles;
        for b in self.bindings.iter_mut().filter(|b| b.hand == hand) {
            let profile_active = b.profile != xr::Path::NULL && current.contains(&b.profile);
            let mut all = profile_active && !b.disabled;
            let mut value = Vec2::ZERO;

            for input in &mut b.inputs {
                let v = self.values[input.source];
                if input.is_value {
                    if !v.active {
                        all = false;
                    }
                    value = input_value(input.kind, &self.sources[input.source].path, v);
                    continue;
                }
                let raw = v.active && input_raw_state(input, v);
                input.held = raw;
                // an input missing on the current controller never counts, inverted or not
                all &= v.active && (raw != input.invert);
            }

            let fire = b.tap.check(all, b.taps);
            if fire != b.firing {
                b.firing = fire;
                if *LOG_INPUT {
                    let vals: Vec<String> = b
                        .inputs
                        .iter()
                        .map(|i| {
                            let v = self.values[i.source];
                            format!("{}={}", self.sources[i.source].path, fmt_value(i.kind, v))
                        })
                        .collect();
                    log::info!(
                        "binding {:?} ({:?} hand) {}: {}",
                        b.action,
                        b.hand,
                        if fire { "ON" } else { "off" },
                        vals.join(" ")
                    );
                }
            }
            if !fire {
                continue;
            }

            match b.action {
                XrBindingAction::Click => now.click = true,
                XrBindingAction::ClickRight => {
                    now.click = true;
                    now.click_modifier_right = true;
                }
                XrBindingAction::ClickMiddle => {
                    now.click = true;
                    now.click_modifier_middle = true;
                }
                XrBindingAction::Grab => now.grab = true,
                XrBindingAction::Scroll => {
                    if value.x.abs() > now.scroll_x.abs() {
                        now.scroll_x = value.x;
                    }
                    if value.y.abs() > now.scroll_y.abs() {
                        now.scroll_y = value.y;
                    }
                }
                XrBindingAction::ShowHide => now.show_hide = true,
                XrBindingAction::ToggleDashboard => now.toggle_dashboard = true,
                XrBindingAction::SpaceDrag => now.space_drag = true,
                XrBindingAction::SpaceRotate => now.space_rotate = true,
                XrBindingAction::SpaceRotateFree => now.space_rotate_free = true,
                XrBindingAction::SpaceReset => now.space_reset = true,
                XrBindingAction::SpaceResetRotation => now.space_reset_rotation = true,
                XrBindingAction::SpaceFly => {
                    now.space_fly = now.space_fly.max(value.length().min(1.0));
                }
                XrBindingAction::ClickModifierRight => now.click_modifier_right = true,
                XrBindingAction::ClickModifierMiddle => now.click_modifier_middle = true,
                XrBindingAction::AltClick => now.alt_click = true,
                XrBindingAction::MoveMouse => now.move_mouse = true,
                XrBindingAction::VolumeUp => now.volume_up = true,
                XrBindingAction::VolumeDown => now.volume_down = true,
            }
        }
    }
}

fn input_raw_state(input: &RtInput, v: SourceValue) -> bool {
    let t = if input.held {
        input.threshold[0]
    } else {
        input.threshold[1]
    };
    match input.kind {
        XrPathKind::Bool => v.b,
        XrPathKind::Analog => v.f >= t - 0.001,
        XrPathKind::Vec2 => match input.region {
            Some((region, deadzone)) => region.contains(v.v.x, v.v.y, deadzone),
            None => v.v.length() >= t - 0.001,
        },
    }
}

fn input_value(kind: XrPathKind, path: &str, v: SourceValue) -> Vec2 {
    match kind {
        XrPathKind::Vec2 => v.v,
        _ if path.ends_with("/x") => Vec2::new(v.f, 0.0),
        _ => Vec2::new(0.0, v.f),
    }
}

fn fmt_value(kind: XrPathKind, v: SourceValue) -> String {
    if !v.active {
        return "inactive".into();
    }
    match kind {
        XrPathKind::Bool => v.b.to_string(),
        XrPathKind::Analog => format!("{:.2}", v.f),
        XrPathKind::Vec2 => format!("({:.2},{:.2})", v.v.x, v.v.y),
    }
}

/// Single / double / triple tap detection on a combined input state.
#[derive(Default)]
struct TapState {
    /// times of the previous presses (newest first), up to 2
    previous: Vec<Instant>,
    held_active: bool,
    held_inactive: bool,
}

impl TapState {
    /// `count`: 0 = single, 1 = double, 2 = triple. Returns whether the binding fires.
    fn check(&mut self, state: bool, count: usize) -> bool {
        if !state {
            self.held_active = false;
            self.held_inactive = false;
            return false;
        }
        if self.held_active {
            return true;
        }
        if self.held_inactive {
            return false;
        }

        let passed = self.previous.len() >= count
            && self.previous[..count]
                .iter()
                .all(|t| t.elapsed() < TAP_WINDOW[count]);

        if passed {
            self.held_active = true;
            self.previous.clear();
        } else {
            self.previous.insert(0, Instant::now());
            self.previous.truncate(2);
            self.held_inactive = true;
        }
        passed
    }
}

fn file_mtime(path: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}
