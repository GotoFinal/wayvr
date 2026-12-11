use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use libmonado::{
    BlockFlags, ClientLogic, ClientState, IoMode, IoModes, MndResult, Monado, Version,
};
use log::{info, trace};
use wgui::log::LogErr;
use wlx_common::config::GameInputMode;

use crate::state::AppState;

const HEADLESS_APPS_TO_BLOCK: &[&str] = &["xr-hotas"];

/// While the game doesn't get its live input, the modes are set again this often, so a game that
/// starts meanwhile gets them too.
const REAPPLY_EVERY: Duration = Duration::from_secs(1);

/// What the game should get.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Wanted {
    /// With per-kind IO modes (libmonado 1.18, local Monado dev build).
    modes: IoModes,
    /// Without them: block the buttons, triggers and thumbsticks.
    block_inputs: bool,
    /// Without them: block the poses.
    block_poses: bool,
}

pub(super) struct InputBlocker {
    use_io_blocks: bool,
    /// False once Monado said it has no per-kind IO modes.
    use_io_modes: bool,
    applied: Wanted,
    applied_at: Instant,
    /// Clients given anything but their live input, to give it back when they stop being a game.
    blocked_clients: HashSet<u32>,
}

impl InputBlocker {
    pub fn new(monado: &Monado) -> Self {
        Self {
            use_io_blocks: monado.get_api_version() >= Version::new(1, 6, 0),
            use_io_modes: true,
            applied: Wanted::default(),
            applied_at: Instant::now(),
            blocked_clients: HashSet::new(),
        }
    }

    pub fn unblock(&mut self, monado: &mut Monado) {
        self.apply(monado, Wanted::default());
    }

    /// `force_block_inputs`: block the game's inputs regardless of `block_game_input`.
    /// `overlays_shown`: an overlay set is shown.
    pub fn update(&mut self, app: &mut AppState, force_block_inputs: bool, overlays_shown: bool) {
        let wanted = wanted(app, force_block_inputs, overlays_shown);
        let Some(monado) = &mut app.monado_state else {
            return; // monado not available
        };

        let reapply = wanted != Wanted::default() && self.applied_at.elapsed() >= REAPPLY_EVERY;
        if wanted != self.applied || reapply {
            if wanted != self.applied {
                trace!(
                    "Game input: {:?} (inputs blocked: {}, poses blocked: {})",
                    wanted.modes, wanted.block_inputs, wanted.block_poses
                );
            }
            self.apply(&mut monado.ipc, wanted);
        }
    }

    fn apply(&mut self, monado: &mut Monado, wanted: Wanted) {
        self.applied = wanted;
        self.applied_at = Instant::now();

        let Ok(clients) = monado
            .clients()
            .log_warn("Failed to get clients from Monado")
        else {
            return;
        };

        let mut blocked_clients = HashSet::new();
        for mut client in clients {
            let id = client.id();
            let Ok(name) = client.name().log_warn("Failed to get client name") else {
                continue;
            };
            if name == "wayvr" {
                continue;
            }

            let needed_flags = if HEADLESS_APPS_TO_BLOCK.contains(&name.as_str()) {
                ClientState::ClientSessionActive.into()
            } else {
                ClientState::ClientSessionActive | ClientState::ClientSessionVisible
            };

            let Ok(state) = client.state().log_warn("Failed to get client state") else {
                continue;
            };

            let is_game = state.contains(needed_flags);
            let wanted = if is_game {
                wanted
            } else if self.blocked_clients.contains(&id) {
                Wanted::default()
            } else {
                continue;
            };
            if is_game && wanted != Wanted::default() {
                blocked_clients.insert(id);
            }

            if self.use_io_modes {
                match client.set_io_modes(wanted.modes) {
                    Ok(()) => continue,
                    Err(MndResult::ErrorInvalidVersion) => {
                        info!(
                            "Monado has no per-kind input modes (libmonado 1.18), blocking game input instead of holding it"
                        );
                        self.use_io_modes = false;
                    }
                    Err(e) => {
                        log::warn!("Failed to set IO modes for client: {e:?}");
                        continue;
                    }
                }
            }

            let _ = if self.use_io_blocks {
                let flags = match (wanted.block_inputs, wanted.block_poses) {
                    (true, true) => BlockFlags::BlockPoses | BlockFlags::BlockInputs,
                    (true, false) => BlockFlags::BlockInputs.into(),
                    (false, true) => BlockFlags::BlockPoses.into(),
                    (false, false) => BlockFlags::None.into(),
                };
                client.set_io_blocks(flags)
            } else {
                client.set_io_active(!wanted.block_inputs)
            }
            .log_warn("Failed to set IO active for client");
        }
        self.blocked_clients = blocked_clients;
    }
}

const fn io_mode(mode: GameInputMode) -> IoMode {
    match mode {
        GameInputMode::Pass => IoMode::Pass,
        GameInputMode::Hold => IoMode::Hold,
        GameInputMode::Block => IoMode::Zero,
    }
}

fn wanted(app: &AppState, force_block_inputs: bool, overlays_shown: bool) -> Wanted {
    let config = &app.session.config;
    let pointers = &app.input_state.pointers;

    let pointing =
        config.block_game_input && pointers.iter().any(|p| p.interaction.should_block_input);
    let typing = pointing
        && config.block_poses_on_kbd_interaction
        && pointers.iter().any(|p| p.interaction.should_block_poses);

    let mut modes = IoModes::default();
    if pointing {
        modes.poses = io_mode(config.block_game_input_poses);
        modes.buttons = io_mode(config.block_game_input_buttons);
        modes.triggers = io_mode(config.block_game_input_triggers);
        modes.thumbsticks = io_mode(config.block_game_input_thumbsticks);
    }
    if typing {
        modes.poses = modes.poses.max(IoMode::Hold);
    }
    if config.block_game_thumbsticks_while_shown && overlays_shown {
        modes.thumbsticks = IoMode::Zero;
    }
    if force_block_inputs {
        modes.buttons = IoMode::Zero;
        modes.triggers = IoMode::Zero;
        modes.thumbsticks = IoMode::Zero;
    }

    Wanted {
        modes,
        block_inputs: pointing || force_block_inputs,
        block_poses: typing,
    }
}
