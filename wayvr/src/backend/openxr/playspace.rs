use glam::{Affine3A, Mat3A, Quat, Vec2, Vec3, Vec3A, vec3a};
use libmonado::{Monado, Pose, ReferenceSpaceType};
use wgui::log::LogErr;
use wlx_common::config::GeneralConfig;

use crate::{
    backend::{
        input::{HapticEvent, Haptics, InputState},
        playspace_common::{self, SpaceGravity, SpaceGravityUpdateParams},
        task::PlayspaceTask,
    },
    state::{AppState, PlayspaceState, load_playspace_state, save_playspace_state},
    windowing::manager::OverlayWindowManager,
};

use super::{XrState, helpers, overlay::OpenXrOverlayData};
use openxr as xr;

struct MoverData<T> {
    pose: Affine3A,
    hand: usize,
    hand_pose: T,
}

pub(super) struct PlayspaceMover {
    drag: Option<MoverData<Vec3A>>,
    rotate: Option<MoverData<Affine3A>>,
    /// current rotation is free-axis (space_rotate_free binding), regardless of space_rotate_unlocked
    rotate_free: bool,
    /// the `space_fly` binding was pressed during the current rotation
    flying: bool,
    /// haptic pulses to send at the start of the next update (pointer index, event)
    haptic_queue: Vec<(usize, HapticEvent)>,
    /// meters dragged / degrees rotated since the last playspace tick pulse
    haptic_accum: f32,
    gravity: SpaceGravity,
    playspace_state: PlayspaceState,
    /// The stage offset as last set or read here.
    known_offset: Option<Affine3A>,
    stage_changed: bool,
    /// Our LOCAL space seen from the tracking origin. It doesn't move with the stage offset.
    local_from_root: Option<Affine3A>,
}

/// Monado hands an offset back with its rotation normalized, which isn't a move.
const SAME_OFFSET: f32 = 1e-4;

struct SpaceGravityStepResult {
    pose_prev: Affine3A,
    playspace_offset_delta: Vec3A,
}

impl PlayspaceMover {
    pub fn new() -> Self {
        log::info!("Monado: using space offset API");

        Self {
            drag: None,
            rotate: None,
            rotate_free: false,
            flying: false,
            haptic_queue: Vec::new(),
            haptic_accum: 0.0,
            gravity: SpaceGravity::new(),
            playspace_state: load_playspace_state().unwrap_or_default(),
            known_offset: None,
            stage_changed: false,
            local_from_root: None,
        }
    }

    /// The runtime says the stage offset changed; it may be another client's move.
    pub fn stage_changed(&mut self) {
        self.stage_changed = true;
    }

    pub fn local_changed(&mut self) {
        self.local_from_root = None;
    }

    /// Where the stage is in LOCAL as far as the overlays know: overlays placed with it stay put
    /// in the room while the stage offset changes, also before we hear of the change.
    pub fn stage_in_local(&self) -> Option<Affine3A> {
        Some(self.local_from_root? * self.known_offset?)
    }

    pub fn measure_local(&mut self, app: &mut AppState, xr: &XrState, time: xr::Time) {
        if self.local_from_root.is_some() {
            return;
        }
        let Some(monado) = &mut app.monado_state else {
            return;
        };
        let read = || {
            monado
                .ipc
                .get_reference_space_offset(ReferenceSpaceType::Stage)
                .ok()
                .map(|p| offset_transform(&p))
        };
        let Some(before) = read() else {
            return;
        };
        let Ok(location) = xr.stage.locate(&xr.local, time) else {
            return;
        };
        let valid = xr::SpaceLocationFlags::POSITION_VALID | xr::SpaceLocationFlags::ORIENTATION_VALID;
        if !location.location_flags.contains(valid) {
            return;
        }
        // The offset may change between reading it and locating the stage: measure again then.
        let Some(after) = read() else {
            return;
        };
        if !after.abs_diff_eq(before, SAME_OFFSET) {
            return;
        }
        let stage_in_local = helpers::posef_to_transform(&location.pose);
        self.local_from_root = Some(stage_in_local * before.inverse());
    }

    /// Another client (such as a NemuriXR replay) moved the playspace: the overlays keep their
    /// place in the room as they do for our own moves, and a drag or rotation carries on from
    /// the new offset instead of undoing that move. Comes before the input is read: the head and
    /// hands are located with the offset known here.
    pub fn follow_outside_move(
        &mut self,
        overlays: &mut OverlayWindowManager<OpenXrOverlayData>,
        app: &mut AppState,
    ) {
        if !std::mem::take(&mut self.stage_changed) && self.known_offset.is_some() {
            return;
        }
        let Some(monado) = &mut app.monado_state else {
            return;
        };
        let Ok(now) = monado
            .ipc
            .get_reference_space_offset(ReferenceSpaceType::Stage)
            .log_err("Could not get reference space offset.")
            .map(|p| offset_transform(&p))
        else {
            return;
        };
        let Some(before) = self.known_offset.replace(now) else {
            return;
        };
        if now.abs_diff_eq(before, SAME_OFFSET) {
            return;
        }
        if let Some(data) = self.drag.as_mut() {
            data.hand_pose = (now * data.pose.inverse()).transform_point3a(data.hand_pose);
            data.pose = now;
        }
        if let Some(data) = self.rotate.as_mut() {
            data.hand_pose = now * data.pose.inverse() * data.hand_pose;
            data.pose = now;
        }
        // The smoothed pointers go on from where they were in the room.
        let correction = now.inverse() * before;
        for pointer in &mut app.input_state.pointers {
            pointer.pose = correction * pointer.pose;
        }
        if !app.session.config.space_drag_affects_world {
            playspace_common::shift_world(overlays, &mut app.anchor, &before, &now);
        }
    }

    fn apply_offset(&mut self, transform: Affine3A, monado: &mut Monado) {
        let orientation = Quat::from_affine3(&transform).normalize();
        if !orientation.is_finite() || !transform.translation.is_finite() {
            // the runtime would hand this on to every app as its pose
            log::warn!("Not setting a non-finite playspace offset: {transform:?}");
            return;
        }
        let pose = Pose {
            position: transform.translation.into(),
            orientation: orientation.into(),
        };
        if monado.set_reference_space_offset(ReferenceSpaceType::Stage, pose).is_ok() {
            self.known_offset = Some(Affine3A::from_rotation_translation(
                orientation,
                transform.translation.into(),
            ));
        }
    }

    /// The game gets no input while the thumbsticks can turn the playspace (an all-axes
    /// rotation held with `space_rotate_stick` on) or after flying started in the current
    /// rotation, so the stick or trigger doesn't also act in-game. Monado blocks a client's
    /// inputs all at once, not per input.
    pub fn blocks_game_input(&self, config: &GeneralConfig) -> bool {
        self.rotate.is_some()
            && (self.flying
                || config.space_rotate_stick && (self.rotate_free || config.space_rotate_unlocked))
    }

    pub fn handle_task(
        &mut self,
        app: &mut AppState,
        overlays: &mut OverlayWindowManager<OpenXrOverlayData>,
        task: PlayspaceTask,
    ) {
        let Some(monado) = &mut app.monado_state else {
            return; // monado not available
        };

        match task {
            PlayspaceTask::FixFloor => {
                self.fix_floor(app, overlays);
            }
            PlayspaceTask::Reset => {
                self.reset_offset(app, overlays);
            }
            PlayspaceTask::Recenter => {
                self.recenter(app, overlays);
            }
            PlayspaceTask::SaveCenter => {
                self.save_center(&mut monado.ipc);
            }
            PlayspaceTask::ResetCenter => {
                self.playspace_state.openxr_space_center = Affine3A::IDENTITY;
            }
        }
    }

    pub fn update(
        &mut self,
        overlays: &mut OverlayWindowManager<OpenXrOverlayData>,
        app: &mut AppState,
    ) {
        for (idx, event) in self.haptic_queue.drain(..) {
            let pulse = Haptics::for_event(&app.session.config, event);
            if let Some(p) = app.input_state.pointers.get_mut(idx) {
                p.pending_haptics = Haptics::stronger(p.pending_haptics, pulse);
            }
        }

        let Some(monado) = &mut app.monado_state else {
            return; // monado not available
        };

        // space_controls_only_when_hidden: no new drag/rotate while overlays are shown, so the same
        // buttons can click them. Running drags/rotations finish normally. Reset is not affected.
        let start_blocked =
            app.session.config.space_controls_only_when_hidden && overlays.is_set_shown();

        for pointer in &app.input_state.pointers {
            if pointer.now.space_reset {
                if !pointer.before.space_reset {
                    log::info!("Space reset");
                    self.reset_offset(app, overlays);
                }
                return;
            }
            if pointer.now.space_reset_rotation {
                if !pointer.before.space_reset_rotation {
                    log::info!("Space reset rotation");
                    self.reset_rotation(app, overlays);
                }
                return;
            }
        }

        if let Some(mut data) = self.rotate.take() {
            // a normal rotation turns into a free one when the free binding kicks in
            // (e.g. second hand joins), so pressing both at slightly different times works
            if !self.rotate_free
                && !start_blocked
                && let Some(i) = app
                    .input_state
                    .pointers
                    .iter()
                    .position(|p| p.now.space_rotate_free)
            {
                log::info!("Space rotate: switching to free rotation");
                self.rotate_free = true;
                data.hand = i;
                data.hand_pose = data.pose * app.input_state.pointers[i].raw_pose;
            }

            let pointer = &app.input_state.pointers[data.hand];
            let held = if self.rotate_free {
                pointer.now.space_rotate_free
            } else {
                pointer.now.space_rotate
            };
            if !held {
                log::info!("End space rotate");
                self.haptic_queue.push((data.hand, HapticEvent::PlayspaceEnd));
                return;
            }

            let all_axes = self.rotate_free || app.session.config.space_rotate_unlocked;
            let stick_q = if all_axes && app.session.config.space_rotate_stick {
                stick_turn(
                    &mut app.input_state,
                    app.session.config.space_rotate_stick_speed,
                    app.delta_time,
                )
            } else {
                Quat::IDENTITY
            };
            let fly = fly_step(
                &mut app.input_state,
                app.session.config.space_fly_speed,
                app.session.config.space_fly_tilt,
                app.delta_time,
            );
            self.flying |= fly != Vec3A::ZERO;

            let new_hand = data.pose * app.input_state.pointers[data.hand].raw_pose;
            let before_pose = data.pose;

            let turn = Quat::from_affine3(&(new_hand * data.hand_pose.inverse())).normalize();
            self.haptic_accum += turn.to_axis_angle().1.abs().to_degrees();
            self.haptic_accum += stick_q.to_axis_angle().1.abs().to_degrees();
            let tick = app.session.config.haptics_events.playspace_tick_angle;
            if tick > 0.0 && self.haptic_accum >= tick {
                self.haptic_accum %= tick;
                self.haptic_queue.push((data.hand, HapticEvent::PlayspaceTick));
            }

            if !self.rotate_free && app.session.config.space_rotate_unlocked {
                // pivot on the hand so the body orbits it
                let pose = new_hand * data.hand_pose.inverse() * data.pose;
                data.pose = Affine3A::from_rotation_translation(
                    Quat::from_affine3(&pose).normalize(),
                    pose.translation.into(),
                );
            } else {
                let pose_quat = Quat::from_affine3(&data.pose).normalize();
                let dq = (pose_quat.conjugate()
                    * Quat::from_affine3(&(new_hand * data.hand_pose.inverse()))
                    * pose_quat)
                    .normalize();
                // free rotation turns on all axes around the head
                let mut space_transform = if self.rotate_free {
                    Affine3A::from_quat(dq)
                } else {
                    let rel_y = f32::atan2(
                        2.0 * dq.y.mul_add(dq.w, dq.x * dq.z),
                        2.0f32.mul_add(dq.w.mul_add(dq.w, dq.x * dq.x), -1.0),
                    );
                    Affine3A::from_rotation_y(rel_y)
                };
                space_transform.translation = (space_transform
                    .transform_vector3a(app.input_state.hmd.translation)
                    - app.input_state.hmd.translation)
                    * -1.0;

                data.pose *= space_transform;
                data.pose.matrix3 = Mat3A::from_quat(Quat::from_affine3(&data.pose).normalize());
            }

            if stick_q != Quat::IDENTITY || fly != Vec3A::ZERO {
                // the stick turns around the head, like a free rotation
                let hmd = app.input_state.hmd.translation;
                let mut stick_transform = Affine3A::from_quat(stick_q);
                stick_transform.translation = hmd - stick_transform.transform_vector3a(hmd);
                // moving the offset by -v moves the player by +v
                let fly_transform = Affine3A::from_translation((-fly).into());
                data.pose = data.pose * stick_transform * fly_transform;
                data.pose.matrix3 = Mat3A::from_quat(Quat::from_affine3(&data.pose).normalize());
            }

            if !data.pose.is_finite() || !new_hand.is_finite() {
                // a bad hand or head pose this frame: keep the last good offset
                data.pose = before_pose;
                self.rotate = Some(data);
                return;
            }

            data.hand_pose = new_hand;

            if let Some(res_step) =
                self.space_gravity_step(&mut monado.ipc, &app.session.config, app.delta_time, false)
            {
                data.pose.translation += res_step.playspace_offset_delta;
            }

            if !app.session.config.space_drag_affects_world {
                playspace_common::shift_world(overlays, &mut app.anchor, &before_pose, &data.pose);
            }

            self.apply_offset(data.pose, &mut monado.ipc);
            self.rotate = Some(data);
            // drag and rotate can share a button
            return;
        }
        // start space rotate (free-axis binding first)
        let pointers = &app.input_state.pointers;
        let start = if start_blocked {
            None
        } else {
            pointers
                .iter()
                .position(|p| p.now.space_rotate_free)
                .map(|i| (i, true))
                .or_else(|| {
                    pointers
                        .iter()
                        .position(|p| p.now.space_rotate)
                        .map(|i| (i, false))
                })
        };
        if let Some((i, free)) = start {
            let pointer = &pointers[i];
            {
                let Ok(pose) = monado
                    .ipc
                    .get_reference_space_offset(ReferenceSpaceType::Stage)
                    .log_err("Could not get reference space offset.")
                    .map(|p| offset_transform(&p))
                else {
                    return;
                };

                let hand_pose = pose * pointer.raw_pose;
                self.rotate = Some(MoverData {
                    pose,
                    hand: i,
                    hand_pose,
                });
                self.rotate_free = free;
                self.flying = false;
                self.drag = None;
                log::info!("Start space rotate (free: {free})");
                self.haptic_accum = 0.0;
                self.haptic_queue.push((i, HapticEvent::PlayspaceStart));
                return;
            }
        }

        if let Some(mut data) = self.drag.take() {
            let new_hand = data
                .pose
                .transform_point3a(app.input_state.pointers[data.hand].raw_pose.translation);
            let relative_pos = if app.session.config.space_drag_unlocked {
                new_hand - data.hand_pose
            } else {
                vec3a(0., new_hand.y - data.hand_pose.y, 0.)
            } * app.session.config.space_drag_multiplier;
            let pointer = &app.input_state.pointers[data.hand];

            if !pointer.now.space_drag {
                self.gravity.mark_end_drag(
                    &app.session.config,
                    relative_pos,
                    data.pose.matrix3,
                    app.delta_time,
                );

                log::info!("End space drag");
                self.haptic_queue.push((data.hand, HapticEvent::PlayspaceEnd));
                return;
            }

            if relative_pos.length_squared() > 1000.0 {
                log::warn!("Space drag too fast, ignoring");
                return;
            }

            self.haptic_accum += relative_pos.length();
            let tick = app.session.config.haptics_events.playspace_tick_distance;
            if tick > 0.0 && self.haptic_accum >= tick {
                self.haptic_accum %= tick;
                self.haptic_queue.push((data.hand, HapticEvent::PlayspaceTick));
            }

            let before_pose = data.pose;
            data.pose.translation += relative_pos;
            if !app.session.config.space_drag_affects_world {
                playspace_common::shift_world(overlays, &mut app.anchor, &before_pose, &data.pose);
            }
            data.hand_pose = new_hand;

            self.apply_offset(data.pose, &mut monado.ipc);
            self.drag = Some(data);
        } else {
            // start space drag
            for (i, pointer) in app.input_state.pointers.iter().enumerate() {
                if pointer.now.space_drag && !start_blocked {
                    let Ok(pose) = monado
                        .ipc
                        .get_reference_space_offset(ReferenceSpaceType::Stage)
                        .log_err("Could not get reference space offset.")
                        .map(|p| offset_transform(&p))
                    else {
                        return;
                    };

                    let hand_pos = pose.transform_point3a(pointer.raw_pose.translation);
                    self.drag = Some(MoverData {
                        pose,
                        hand: i,
                        hand_pose: hand_pos,
                    });
                    log::info!("Start space drag");
                    self.haptic_accum = 0.0;
                    self.haptic_queue.push((i, HapticEvent::PlayspaceStart));
                    return;
                }
            }
        }

        // no drag/rotate
        if let Some(res_step) = self.space_gravity_step(
            &mut monado.ipc,
            &app.session.config,
            app.delta_time,
            self.drag.is_some(),
        ) {
            let mut pose = res_step.pose_prev;
            pose.translation += res_step.playspace_offset_delta;
            self.apply_offset(pose, &mut monado.ipc);

            if !app.session.config.space_drag_affects_world {
                playspace_common::shift_world(
                    overlays,
                    &mut app.anchor,
                    &res_step.pose_prev,
                    &pose,
                );
            }
        }
    }

    fn space_gravity_step(
        &mut self,
        monado: &mut Monado,
        config: &GeneralConfig,
        dt: f32,
        dragging: bool,
    ) -> Option<SpaceGravityStepResult> {
        let Ok(pose) = monado
            .get_reference_space_offset(ReferenceSpaceType::Stage)
            .log_err("Could not get reference space offset.")
            .map(|p| Affine3A::from_rotation_translation(p.orientation.into(), p.position.into()))
        else {
            return None;
        };

        let res = self.gravity.update(SpaceGravityUpdateParams {
            dt,
            dragging,
            config,
            floor_height: config.space_gravity_floor_height,
            current_space_pos: pose.translation,
            current_playspace_rot: pose.matrix3,
        })?;

        Some(SpaceGravityStepResult {
            pose_prev: pose,
            playspace_offset_delta: res.playspace_pos_offset,
        })
    }

    pub fn recenter(
        &mut self,
        app: &mut AppState,
        overlays: &mut OverlayWindowManager<OpenXrOverlayData>,
    ) {
        let Some(monado) = &mut app.monado_state else {
            return;
        };

        if self.drag.is_some() {
            log::info!("Space drag interrupted by recenter");
            self.drag = None;
        }
        if self.rotate.is_some() {
            log::info!("Space rotate interrupted by recenter");
            self.rotate = None;
        }

        let input = &app.input_state;
        let anchor = &mut app.anchor;

        let Ok(mut pose) = monado
            .ipc
            .get_reference_space_offset(ReferenceSpaceType::Stage)
            .inspect_err(|e| log::warn!("Could not recenter due to libmonado error: {e:?}"))
        else {
            return;
        };

        let before =
            Affine3A::from_rotation_translation(pose.orientation.into(), pose.position.into());

        let cur_rot: Quat = pose.orientation.into();
        let cur_pos: Vec3 = pose.position.into();

        let mut stage_offset = Affine3A::from_rotation_translation(cur_rot, cur_pos);

        let horiz_hmd_pos = Vec3::new(input.hmd.translation.x, 0.0, input.hmd.translation.z);

        let fwd = input.hmd.transform_vector3a(Vec3A::NEG_Z);
        let horiz_len_sq = fwd.x.mul_add(fwd.x, fwd.z * fwd.z);

        let hmd_yaw = if horiz_len_sq > f32::EPSILON {
            let yaw = (-fwd.x).atan2(-fwd.z);
            Quat::from_rotation_y(yaw)
        } else {
            Quat::IDENTITY
        };

        let recenter_offset = Affine3A::from_rotation_translation(hmd_yaw, horiz_hmd_pos);

        stage_offset *= recenter_offset;

        let (_, new_rot, new_pos) = stage_offset.to_scale_rotation_translation();

        pose.position = new_pos.into();

        if horiz_len_sq > f32::EPSILON {
            pose.orientation = new_rot.into();
        }

        let after =
            Affine3A::from_rotation_translation(pose.orientation.into(), pose.position.into());
        if monado
            .ipc
            .set_reference_space_offset(ReferenceSpaceType::Stage, pose)
            .inspect_err(|e| log::warn!("Could not recenter due to libmonado error: {e:?}"))
            .is_ok()
        {
            self.known_offset = Some(after);
        }

        self.gravity.reset();

        if !app.session.config.space_drag_affects_world {
            playspace_common::shift_world(overlays, anchor, &before, &after);
        }
    }

    pub fn reset_offset(
        &mut self,
        app: &mut AppState,
        overlays: &mut OverlayWindowManager<OpenXrOverlayData>,
    ) {
        let Some(monado) = &mut app.monado_state else {
            return;
        };

        if self.drag.is_some() {
            log::info!("Space drag interrupted by manual reset");
            self.drag = None;
        }
        if self.rotate.is_some() {
            log::info!("Space rotate interrupted by manual reset");
            self.rotate = None;
        }

        let Ok(pose) = monado
            .ipc
            .get_reference_space_offset(ReferenceSpaceType::Stage)
            .inspect_err(|e| log::warn!("Could not reset offset due to libmonado error: {e:?}"))
        else {
            return;
        };

        let before =
            Affine3A::from_rotation_translation(pose.orientation.into(), pose.position.into());

        self.gravity.reset();
        let offset = self.playspace_state.openxr_space_center;
        self.apply_offset(offset, &mut monado.ipc);

        if !app.session.config.space_drag_affects_world {
            let after = offset;
            playspace_common::shift_world(overlays, &mut app.anchor, &before, &after);
        }
    }

    /// Rotation back to the saved center's, around the head: the head keeps its place in the
    /// world, only the turn (and any free-axis tilt) is undone.
    pub fn reset_rotation(
        &mut self,
        app: &mut AppState,
        overlays: &mut OverlayWindowManager<OpenXrOverlayData>,
    ) {
        let Some(monado) = &mut app.monado_state else {
            return;
        };

        if self.drag.is_some() {
            log::info!("Space drag interrupted by rotation reset");
            self.drag = None;
        }
        if self.rotate.is_some() {
            log::info!("Space rotate interrupted by rotation reset");
            self.rotate = None;
        }

        let Ok(before) = monado
            .ipc
            .get_reference_space_offset(ReferenceSpaceType::Stage)
            .inspect_err(|e| log::warn!("Could not reset rotation due to libmonado error: {e:?}"))
            .map(|p| offset_transform(&p))
        else {
            return;
        };

        let center_rot = Quat::from_affine3(&self.playspace_state.openxr_space_center).normalize();
        let center_rot = if center_rot.is_finite() {
            center_rot
        } else {
            Quat::IDENTITY
        };

        let hmd = app.input_state.hmd.translation;
        let hmd_world = before.transform_point3a(hmd);
        let mut after = Affine3A::from_quat(center_rot);
        after.translation = hmd_world - after.transform_vector3a(hmd);

        self.apply_offset(after, &mut monado.ipc);

        if !app.session.config.space_drag_affects_world {
            playspace_common::shift_world(overlays, &mut app.anchor, &before, &after);
        }
    }

    pub fn fix_floor(
        &mut self,
        app: &mut AppState,
        overlays: &mut OverlayWindowManager<OpenXrOverlayData>,
    ) {
        let Some(monado) = &mut app.monado_state else {
            return;
        };

        if self.drag.is_some() {
            log::info!("Space drag interrupted by fix floor");
            self.drag = None;
        }
        if self.rotate.is_some() {
            log::info!("Space rotate interrupted by fix floor");
            self.rotate = None;
        }
        self.gravity.reset();

        let input = &app.input_state;
        let anchor = &mut app.anchor;

        let Ok(mut pose) = monado
            .ipc
            .get_reference_space_offset(ReferenceSpaceType::Stage)
            .inspect_err(|e| log::warn!("Could not fix floor due to libmonado error: {e:?}"))
        else {
            return;
        };

        let before =
            Affine3A::from_rotation_translation(pose.orientation.into(), pose.position.into());

        let y1 = input.pointers[0].raw_pose.translation.y;
        let y2 = input.pointers[1].raw_pose.translation.y;
        let delta = y1.min(y2) - 0.05;

        pose.position.y += delta;

        self.playspace_state.openxr_space_center.translation.y = pose.position.y;

        let after =
            Affine3A::from_rotation_translation(pose.orientation.into(), pose.position.into());
        if monado
            .ipc
            .set_reference_space_offset(ReferenceSpaceType::Stage, pose)
            .inspect_err(|e| log::warn!("Could not fix floor due to libmonado error: {e:?}"))
            .is_ok()
        {
            self.known_offset = Some(after);
        }

        if !app.session.config.space_drag_affects_world {
            playspace_common::shift_world(overlays, anchor, &before, &after);
        }
    }

    pub fn save_center(&mut self, monado: &mut Monado) {
        if self.drag.is_some() {
            log::info!("Space drag interrupted by save center");
            self.drag = None;
        }
        if self.rotate.is_some() {
            log::info!("Space rotate interrupted by save center");
            self.rotate = None;
        }

        let Ok(pose) = monado
            .get_reference_space_offset(ReferenceSpaceType::Stage)
            .inspect_err(|e| log::warn!("Could not fix floor due to libmonado error: {e:?}"))
        else {
            return;
        };

        let cur_rot: Quat = pose.orientation.into();
        let cur_pos: Vec3 = pose.position.into();

        let stage_offset = Affine3A::from_rotation_translation(cur_rot, cur_pos);
        self.playspace_state.openxr_space_center = stage_offset;
        let _ =
            save_playspace_state(&self.playspace_state).log_err("Could not save playspace state");
    }
}

/// The offset as a transform, with its rotation normalized (a drifted or broken offset left by an
/// earlier run would otherwise be carried into the next drag or rotation).
fn offset_transform(pose: &Pose) -> Affine3A {
    let rot: Quat = pose.orientation.into();
    let rot = if rot.is_finite() && rot.length_squared() > 1e-6 {
        rot.normalize()
    } else {
        Quat::IDENTITY
    };
    let pos: Vec3 = pose.position.into();
    Affine3A::from_rotation_translation(rot, if pos.is_finite() { pos } else { Vec3::ZERO })
}

/// The turn the thumbsticks add to an all-axes rotation this frame (`space_rotate_stick`), in the
/// same space as the hand's turn, around the head's own axes: stick right rolls the view right (as
/// if tilting the head to the right shoulder), stick up pitches it up. No yaw: the stick turns left /
/// right in games already, and the hand rotation still yaws. Reads the strongest stick through its scroll value and clears every
/// pointer's scroll, so overlays don't scroll meanwhile.
fn stick_turn(input: &mut InputState, speed_deg: f32, dt: f32) -> Quat {
    const DEADZONE: f32 = 0.15;

    let mut stick = Vec2::ZERO;
    for p in &mut input.pointers {
        let v = Vec2::new(p.now.scroll_x, p.now.scroll_y);
        if v.is_finite() && v.length_squared() > stick.length_squared() {
            stick = v;
        }
        p.now.scroll_x = 0.0;
        p.now.scroll_y = 0.0;
    }
    let len = stick.length();
    if len <= DEADZONE {
        return Quat::IDENTITY;
    }
    let stick = stick / len * ((len.min(1.0) - DEADZONE) / (1.0 - DEADZONE));

    // a stalled frame shouldn't throw the world around
    let angle = speed_deg.to_radians() * dt.min(0.1);
    let hmd = &input.hmd;
    let back = hmd.transform_vector3a(Vec3A::Z).normalize_or_zero();
    let right = hmd.transform_vector3a(Vec3A::X).normalize_or_zero();
    if back == Vec3A::ZERO || right == Vec3A::ZERO || !angle.is_finite() {
        return Quat::IDENTITY;
    }
    // The offset turned by q shows the world as if the head had turned by q⁻¹.
    (Quat::from_axis_angle(back.into(), stick.x * angle)
        * Quat::from_axis_angle(right.into(), -stick.y * angle))
    .normalize()
}

/// How far the `space_fly` bindings move the player this frame, in the space of the pointer poses:
/// each pointer with a pressed `space_fly` flies where it points. No pointer clicks meanwhile: a
/// binding's input may be on the other hand than its pointer.
fn fly_step(input: &mut InputState, speed: f32, tilt_deg: f32, dt: f32) -> Vec3A {
    const DEADZONE: f32 = 0.05;

    // a stalled frame shouldn't throw the player far
    let step = speed * dt.min(0.1);
    if !step.is_finite() {
        return Vec3A::ZERO;
    }
    let forward = Quat::from_rotation_x(-tilt_deg.to_radians()) * Vec3A::NEG_Z;
    let mut fly = Vec3A::ZERO;
    let mut pressed = false;
    for p in &input.pointers {
        let press = p.now.space_fly;
        if !press.is_finite() || press <= DEADZONE {
            continue;
        }
        pressed = true;
        let aim = p
            .raw_pose
            .transform_vector3a(forward)
            .normalize_or_zero();
        fly += aim * ((press - DEADZONE) / (1.0 - DEADZONE) * step);
    }
    if pressed {
        for p in &mut input.pointers {
            p.now.click = false;
        }
    }
    if fly.is_finite() { fly } else { Vec3A::ZERO }
}
