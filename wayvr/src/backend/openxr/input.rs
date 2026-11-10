use std::mem::transmute;

use glam::{Affine3A, FloatExt, Quat, Vec3};
use libmonado::{self as mnd, DeviceLogic};
use openxr::{self as xr, Quaternionf, Vector3f};
use wlx_common::{
    config::HandsfreePointer,
    openxr_actions::{OneOrMany, XrBindingHand, load_xr_input_profiles},
};

use crate::{
    backend::input::{
        Haptics, InputState, Pointer, PointerState, TrackedDevice, TrackedDeviceRole,
    },
    state::{AppSession, AppState},
};

use super::{XrState, bindings::BindingEngine, helpers::posef_to_transform};

pub(super) struct OpenXrInputSource {
    action_set: xr::ActionSet,
    pointers: [OpenXrPointer; 2],
    handsfree_pointer: OpenXrPointer,
    engine: BindingEngine,
}

pub(super) struct OpenXrPointer {
    source: OpenXrHandSource,
    space: xr::Space,
}

/// Per-pointer pose and haptics. Buttons/axes are handled by [`BindingEngine`].
pub(super) struct OpenXrHandSource {
    pose: xr::Action<xr::Posef>,
    haptics: xr::Action<xr::Haptic>,
}

impl OpenXrInputSource {
    pub fn new(xr: &XrState) -> anyhow::Result<Self> {
        let action_set = xr
            .session
            .instance()
            .create_action_set("wayvr", "WayVR Actions", 0)?;

        let left_source = OpenXrHandSource::new(&action_set, "left")?;
        let right_source = OpenXrHandSource::new(&action_set, "right")?;
        let fallback_source = OpenXrHandSource::new(&action_set, "handsfree")?;

        let profiles = load_xr_input_profiles();
        let mut engine = BindingEngine::new(&xr.instance, &action_set, &profiles)?;

        let hands = [&left_source, &right_source, &fallback_source];
        suggest_bindings(&xr.instance, &profiles, &hands, &mut engine);

        xr.session.attach_action_sets(&[&action_set])?;

        Ok(Self {
            action_set,
            pointers: [
                OpenXrPointer::new(xr, left_source)?,
                OpenXrPointer::new(xr, right_source)?,
            ],
            handsfree_pointer: OpenXrPointer::new(xr, fallback_source)?,
            engine,
        })
    }

    pub fn haptics(&self, xr: &XrState, hand: usize, haptics: &Haptics) {
        let action = &self.pointers[hand].source.haptics;

        let duration_nanos = f64::from(haptics.duration) * 1_000_000_000.0;

        match action.apply_feedback(
            &xr.session,
            xr::Path::NULL,
            &xr::HapticVibration::new()
                .amplitude(haptics.intensity)
                .frequency(haptics.frequency)
                .duration(xr::Duration::from_nanos(duration_nanos as _)),
        ) {
            Ok(()) => {}
            Err(e) => log::warn!("haptics: apply_feedback failed: {e}"),
        }
    }

    pub fn update(&mut self, xr: &XrState, app: &mut AppState) -> anyhow::Result<()> {
        xr.session.sync_actions(&[(&self.action_set).into()])?;
        self.engine.sample(&xr.session)?;

        app.input_state.head.now = PointerState::default();
        self.engine
            .evaluate(XrBindingHand::Head, &mut app.input_state.head.now);

        app.input_state.eye_gaze = if xr.extra_exts.ext_eye_gaze_interaction {
            self.handsfree_pointer.locate_tracked_pose(xr)?
        } else {
            None
        };

        let loc = xr.view.locate(&xr.stage, xr.predicted_display_time)?;
        let hmd = posef_to_transform(&loc.pose);
        let mut hmd_tracked = true;
        if loc
            .location_flags
            .contains(xr::SpaceLocationFlags::ORIENTATION_VALID)
        {
            app.input_state.hmd.matrix3 = hmd.matrix3;
        } else {
            hmd_tracked = false;
        }

        if loc
            .location_flags
            .contains(xr::SpaceLocationFlags::POSITION_VALID)
        {
            app.input_state.hmd.translation = hmd.translation;
        } else {
            hmd_tracked = false;
        }

        let mut any_tracked = false;
        let old_handsfree = app.session.config.handsfree_pointer;
        let picking_focus = app.input_state.picking_focus;

        if picking_focus.is_none() {
            let should_disable_lerp = app.input_state.should_disable_lerp();
            for (i, hand) in [XrBindingHand::Left, XrBindingHand::Right]
                .into_iter()
                .enumerate()
            {
                let pointer = &mut app.input_state.pointers[i];
                self.pointers[i].update(pointer, xr, &app.session, !should_disable_lerp)?;
                pointer.now = PointerState::default();
                self.engine.evaluate(hand, &mut pointer.now);
                any_tracked |= pointer.tracked;
            }
        } else {
            app.session.config.handsfree_pointer = app.session.config.handsfree_alt_tab.into();

            app.input_state.handsfree_state.scroll_x =
                app.input_state.handsfree_state.scroll_x.lerp(0.0, 0.7);
            app.input_state.handsfree_state.scroll_y =
                app.input_state.handsfree_state.scroll_y.lerp(0.0, 0.7);

            for pointer in &mut app.input_state.pointers {
                pointer.before = pointer.now;
                pointer.now = PointerState::default();
                pointer.tracked = false;
                pointer.handsfree = false;
            }
        }

        if !picking_focus.is_none() || !any_tracked {
            let pointer = &mut app.input_state.pointers[0];
            let handsfree_state = app.input_state.handsfree_state;
            let load_bindings = self.handsfree_pointer.update_handsfree(
                pointer,
                xr,
                &app.session,
                hmd,
                hmd_tracked,
                &handsfree_state,
            )?;
            if load_bindings {
                pointer.now = PointerState::default();
                self.engine
                    .evaluate(XrBindingHand::Handsfree, &mut pointer.now);
                pointer.now.click_modifier_right = handsfree_state.click_modifier_right;
                pointer.now.click_modifier_middle = handsfree_state.click_modifier_middle;
                pointer.now.scroll_y = handsfree_state.scroll_y;
            }
        }

        app.session.config.handsfree_pointer = old_handsfree;

        Ok(())
    }

    fn update_device_battery_status(
        device: &mut mnd::Device,
        role: TrackedDeviceRole,
        input_state: &mut InputState,
    ) {
        if let Ok(status) = device.battery_status()
            && status.present
        {
            input_state.devices.push(TrackedDevice {
                soc: Some(status.charge),
                charging: status.charging,
                role,
            });
            log::debug!(
                "Device {} role {:#?}: {:.0}% (charging {})",
                device.index,
                role,
                status.charge * 100.0f32,
                status.charging
            );
        }
    }

    pub fn update_devices(app: &mut AppState) -> bool {
        let Some(monado) = &mut app.monado_state else {
            return false; // monado not available
        };

        let old_len = app.input_state.devices.len();
        app.input_state.devices.clear();

        let roles = [
            (mnd::DeviceRole::Head, TrackedDeviceRole::Hmd),
            (mnd::DeviceRole::Eyes, TrackedDeviceRole::None),
            (mnd::DeviceRole::Left, TrackedDeviceRole::LeftHand),
            (mnd::DeviceRole::Right, TrackedDeviceRole::RightHand),
            (mnd::DeviceRole::Gamepad, TrackedDeviceRole::None),
            (
                mnd::DeviceRole::HandTrackingLeft,
                TrackedDeviceRole::LeftHand,
            ),
            (
                mnd::DeviceRole::HandTrackingRight,
                TrackedDeviceRole::RightHand,
            ),
        ];
        let mut seen = Vec::<u32>::with_capacity(32);

        for (mnd_role, wlx_role) in roles {
            let device = monado.ipc.device_from_role(mnd_role);
            if let Ok(mut device) = device
                && !seen.contains(&device.index)
            {
                seen.push(device.index);
                Self::update_device_battery_status(&mut device, wlx_role, &mut app.input_state);
            }
        }
        if let Ok(devices) = monado.ipc.devices() {
            for mut device in devices {
                if !seen.contains(&device.index) {
                    let role = if device.name_id >= 4 && device.name_id <= 8 {
                        TrackedDeviceRole::Tracker
                    } else {
                        TrackedDeviceRole::None
                    };
                    Self::update_device_battery_status(&mut device, role, &mut app.input_state);
                }
            }
        }

        app.input_state.devices.sort_by(|a, b| {
            u8::from(a.soc.is_none())
                .cmp(&u8::from(b.soc.is_none()))
                .then((a.role as u8).cmp(&(b.role as u8)))
                .then(a.soc.unwrap_or(999.).total_cmp(&b.soc.unwrap_or(999.)))
        });

        old_len != app.input_state.devices.len()
    }
}

impl OpenXrPointer {
    pub(super) fn new(xr: &XrState, source: OpenXrHandSource) -> Result<Self, xr::sys::Result> {
        let space = source
            .pose
            .create_space(&xr.session, xr::Path::NULL, xr::Posef::IDENTITY)?;

        Ok(Self { source, space })
    }

    fn locate_tracked_pose(&self, xr: &XrState) -> anyhow::Result<Option<Affine3A>> {
        let location = self.space.locate(&xr.stage, xr.predicted_display_time)?;
        let required_flags = xr::SpaceLocationFlags::ORIENTATION_VALID
            | xr::SpaceLocationFlags::ORIENTATION_TRACKED
            | xr::SpaceLocationFlags::POSITION_VALID;

        Ok(location
            .location_flags
            .contains(required_flags)
            .then(|| posef_to_transform(&location.pose)))
    }

    /// Loads the handsfree pose. Returns whether handsfree bindings should be evaluated.
    pub(super) fn update_handsfree(
        &mut self,
        pointer: &mut Pointer,
        xr: &XrState,
        session: &AppSession,
        hmd: Affine3A,
        hmd_tracked: bool,
        handsfree_state: &PointerState,
    ) -> anyhow::Result<bool> {
        match session.config.handsfree_pointer {
            HandsfreePointer::None => return Ok(false),
            HandsfreePointer::Hmd | HandsfreePointer::HmdOnly => {
                pointer.tracked = hmd_tracked;
                pointer.raw_pose = hmd;
                pointer.pose = hmd;
                let (cur_quat, cur_pos) =
                    (Quat::from_affine3(&pointer.pose), pointer.pose.translation);

                let (new_quat, new_pos) = (Quat::from_affine3(&hmd), Vec3::from(hmd.translation));
                let lerp_factor =
                    (1.0 / (xr.fps / 100.0) * session.config.pointer_lerp_factor).clamp(0.1, 1.0);
                pointer.raw_pose = Affine3A::from_rotation_translation(new_quat, new_pos);
                pointer.pose = Affine3A::from_rotation_translation(
                    cur_quat.lerp(new_quat, lerp_factor),
                    cur_pos.lerp(new_pos.into(), lerp_factor).into(),
                );
            }
            HandsfreePointer::EyeTracking | HandsfreePointer::EyeTrackingOnly => {
                // more aggressive smoothing for eye
                self.pointer_load_pose(
                    pointer,
                    xr,
                    Some(session.config.pointer_lerp_factor * 0.5),
                )?;
            }
        }

        pointer.handsfree = pointer.tracked;
        if matches!(
            session.config.handsfree_pointer,
            HandsfreePointer::HmdOnly | HandsfreePointer::EyeTrackingOnly
        ) {
            // input from wayvrctl
            pointer.now.click = handsfree_state.click;
            pointer.now.grab = handsfree_state.grab;
            pointer.now.grab_float = handsfree_state.grab_float;
            pointer.now.click_modifier_right = handsfree_state.click_modifier_right;
            pointer.now.click_modifier_middle = handsfree_state.click_modifier_middle;
            pointer.now.scroll_y = handsfree_state.scroll_y;

            // skip action loading
            return Ok(false);
        }

        // caller evaluates the handsfree bindings, then applies handsfree_state on top
        Ok(true)
    }

    pub(super) fn update(
        &mut self,
        pointer: &mut Pointer,
        xr: &XrState,
        session: &AppSession,
        do_lerp: bool,
    ) -> anyhow::Result<()> {
        pointer.handsfree = false;
        self.pointer_load_pose(
            pointer,
            xr,
            if do_lerp {
                Some(session.config.pointer_lerp_factor)
            } else {
                None
            },
        )
    }

    fn pointer_load_pose(
        &mut self,
        pointer: &mut Pointer,
        xr: &XrState,
        lerp_factor: Option<f32>,
    ) -> anyhow::Result<()> {
        let location = self.space.locate(&xr.stage, xr.predicted_display_time)?;
        if location
            .location_flags
            .contains(xr::SpaceLocationFlags::ORIENTATION_VALID)
        {
            let (cur_quat, cur_pos) = (Quat::from_affine3(&pointer.pose), pointer.pose.translation);

            let (new_quat, new_pos) = unsafe {
                (
                    transmute::<Quaternionf, Quat>(location.pose.orientation),
                    transmute::<Vector3f, Vec3>(location.pose.position),
                )
            };

            pointer.raw_pose = Affine3A::from_rotation_translation(new_quat, new_pos);
            if let Some(lerp_factor) = lerp_factor {
                let lerp_factor = (1.0 / (xr.fps / 100.0) * lerp_factor).clamp(0.1, 1.0);
                pointer.pose = Affine3A::from_rotation_translation(
                    cur_quat.lerp(new_quat, lerp_factor),
                    cur_pos.lerp(new_pos.into(), lerp_factor).into(),
                );
            } else {
                pointer.pose = pointer.raw_pose; // no lerp
            }
            pointer.tracked = true;
        } else {
            pointer.tracked = false;
        }
        Ok(())
    }
}

impl OpenXrHandSource {
    fn new(action_set: &xr::ActionSet, side: &str) -> anyhow::Result<Self> {
        Ok(Self {
            pose: action_set.create_action::<xr::Posef>(
                &format!("{side}_hand"),
                &format!("{side} hand pose"),
                &[],
            )?,
            haptics: action_set.create_action::<xr::Haptic>(
                &format!("{side}_haptics"),
                &format!("{side} hand haptics"),
                &[],
            )?,
        })
    }
}

fn to_paths(maybe_path_str: Option<&str>, instance: &xr::Instance) -> Option<xr::Path> {
    maybe_path_str.and_then(|s| {
        instance
            .string_to_path(s)
            .inspect_err(|_| {
                log::warn!("Invalid binding path: {s}");
            })
            .ok()
    })
}

// TODO: rename this bad func name
macro_rules! add_custom_lr {
    ($action:expr, $field:ident, $hands:expr, $bindings:expr, $instance:expr) => {
        if let Some(action) = $action {
            for i in 0..3 {
                let spec = match i {
                    0 => action.left.as_ref(),
                    1 => action.right.as_ref(),
                    2 => action.handsfree.as_ref(),
                    _ => unreachable!(),
                };

                if let Some(spec) = spec {
                    let iter: Box<dyn Iterator<Item = &String>> = match spec {
                        OneOrMany::One(s) => Box::new(std::iter::once(s)),
                        OneOrMany::Many(v) => Box::new(v.iter()),
                    };

                    for s in iter {
                        if let Some(p) = to_paths(Some(s.as_str()), $instance) {
                            $bindings.push(xr::Binding::new(&$hands[i].$field, p));
                        }
                    }
                };
            }
        };
    };
}

/// Suggest pose/haptic + binding-engine inputs for every profile. Paths the runtime rejects are
/// dropped one by one (and the bindings using them disabled) instead of losing the whole profile.
fn suggest_bindings(
    instance: &xr::Instance,
    profiles: &[wlx_common::openxr_actions::OpenXrInputProfile],
    hands: &[&OpenXrHandSource; 3],
    engine: &mut BindingEngine,
) {
    for profile in profiles {
        let Ok(profile_path) = instance.string_to_path(&profile.profile) else {
            continue;
        };
        let name = &profile.profile;

        let mut sources = engine.suggestions(instance, profile_path);
        let mut rejected = Vec::new();

        let try_suggest = |sources: &[(usize, xr::Path)], engine: &BindingEngine| {
            let mut bindings: Vec<xr::Binding> = vec![];
            add_custom_lr!(&profile.pose, pose, hands, bindings, instance);
            add_custom_lr!(&profile.haptic, haptics, hands, bindings, instance);
            for (src, path) in sources {
                bindings.push(engine.binding_for(*src, *path));
            }
            instance.suggest_interaction_profile_bindings(profile_path, &bindings)
        };

        if let Err(e) = try_suggest(&sources, engine) {
            // find the offending paths: keep every input that works on its own
            log::warn!("{name}: some bindings rejected ({e}), checking paths one by one");
            sources.retain(|s| {
                let ok = try_suggest(std::slice::from_ref(s), engine).is_ok();
                if !ok {
                    rejected.push(s.0);
                }
                ok
            });
            if let Err(e) = try_suggest(&sources, engine) {
                log::warn!("Could not apply bindings for {name}: {e}");
                continue;
            }
        }
        for src in rejected {
            log::warn!("{name}: path not supported: {}", engine.source_path(src));
            engine.reject_source(profile_path, src);
        }
        log::debug!("Bindings for {name} applied.");
    }
}
