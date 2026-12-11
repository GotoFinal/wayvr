use chrono::Offset;
use derive_more::{From, TryInto};
use idmap::IdMap;
use serde::{Deserialize, Deserializer, Serialize};
use std::{collections::HashMap, rc::Rc, sync::Arc};
use strum::{AsRefStr, EnumProperty, EnumString, VariantArray, VariantNames};
use wayvr_ipc::packet_client::WvrProcessLaunchParams;
use wgui::drawing::{self, HsvColor};

use crate::{
	astr_containers::{AStrMap, AStrSet},
	keyboard::KeyboardModel,
	locale::{self},
	overlays::{BackendAttribValue, ToastDisplayMethod, ToastTopic},
	windowing::OverlayWindowState,
};

pub const CONFIG_VERSION: u32 = 1;

pub type PwTokenMap = AStrMap<String>;
pub type SerializedWindowStates = HashMap<Arc<str>, OverlayWindowState>;

#[derive(Default, Clone, Copy, Serialize, Deserialize, AsRefStr, EnumString, EnumProperty, VariantArray)]
pub enum CaptureMethod {
	#[default]
	#[serde(alias = "auto")]
	#[strum(props(Translation = "APP_SETTINGS.OPTION.AUTO", Tooltip = "APP_SETTINGS.OPTION.AUTO_HELP"))]
	Auto,

	#[serde(alias = "pipewire")]
	#[strum(props(Text = "PipeWire GPU", Tooltip = "APP_SETTINGS.OPTION.PIPEWIRE_HELP"))]
	PipeWire,

	#[strum(props(
		Text = "ScreenCopy GPU",
		Tooltip = "APP_SETTINGS.OPTION.SCREENCOPY_GPU_HELP",
		Desktop = "Wayland"
	))]
	ScreenCopyGpu,

	#[serde(alias = "pw-fallback")]
	#[strum(props(Text = "PipeWire CPU", Tooltip = "APP_SETTINGS.OPTION.PW_FALLBACK_HELP"))]
	PipeWireCpu,

	#[serde(alias = "screencopy")]
	#[strum(props(
		Text = "ScreenCopy CPU",
		Tooltip = "APP_SETTINGS.OPTION.SCREENCOPY_HELP",
		Desktop = "Wayland"
	))]
	ScreenCopyCpu,
}

#[derive(Default, Clone, Copy, Serialize, Deserialize, AsRefStr, EnumString, EnumProperty, VariantArray)]
pub enum InputEmulationMethod {
	#[default]
	#[strum(props(
		Translation = "APP_SETTINGS.OPTION.UINPUT",
		Tooltip = "APP_SETTINGS.OPTION.UINPUT_HELP"
	))]
	Uinput,

	#[strum(props(
		Translation = "APP_SETTINGS.OPTION.WL_VIRTUAL",
		Tooltip = "APP_SETTINGS.OPTION.WL_VIRTUAL_HELP",
		Desktop = "Wayland"
	))]
	WlVirtual,

	#[strum(props(
		Translation = "APP_SETTINGS.OPTION.NONE",
		Tooltip = "APP_SETTINGS.OPTION.NONE_INPUT_HELP"
	))]
	None,
}

#[derive(Default, Clone, Copy, Serialize, Deserialize, AsRefStr, EnumString, EnumProperty, VariantArray)]
pub enum InputCaptureMethod {
	#[strum(props(Tooltip = "APP_SETTINGS.OPTION.EVDEV_HELP"))]
	Evdev,

	#[default]
	#[strum(props(
		Translation = "APP_SETTINGS.OPTION.NONE",
		Tooltip = "APP_SETTINGS.OPTION.NONE_INPUT_CAPTURE_HELP"
	))]
	None,
}

#[derive(Default, Clone, Copy, Serialize, Deserialize, AsRefStr, EnumString, EnumProperty, VariantArray)]
pub enum DefaultPositioning {
	#[default]
	#[strum(props(Translation = "DEFINITIONS.FLOATING", Tooltip = "APP_SETTINGS.OPTION.FLOATING_HELP",))]
	Floating,

	#[strum(props(Translation = "DEFINITIONS.ANCHORED", Tooltip = "APP_SETTINGS.OPTION.ANCHORED_HELP"))]
	Anchored,

	#[strum(props(Translation = "DEFINITIONS.STATIC", Tooltip = "APP_SETTINGS.OPTION.STATIC_HELP"))]
	Static,
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, AsRefStr, EnumString, EnumProperty, VariantArray)]
pub enum AltModifier {
	#[default]
	#[strum(props(Translation = "APP_SETTINGS.OPTION.NONE"))]
	None,
	Shift,
	Ctrl,
	Alt,
	Super,
	#[serde(alias = "Meta")]
	AltGr,
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, AsRefStr, EnumString, EnumProperty, VariantArray)]
pub enum HandsfreePointer {
	#[strum(props(Translation = "APP_SETTINGS.OPTION.NONE"))]
	None,
	#[strum(props(Translation = "APP_SETTINGS.OPTION.HMD_PINCH", Backend = "OpenXR"))]
	#[default]
	Hmd,
	#[strum(props(Translation = "APP_SETTINGS.OPTION.HMD_ONLY"))]
	HmdOnly,
	#[strum(props(Translation = "APP_SETTINGS.OPTION.EYE_PINCH", Backend = "OpenXR"))]
	EyeTracking,
	#[strum(props(Translation = "APP_SETTINGS.OPTION.EYE_ONLY"))]
	EyeTrackingOnly,
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, AsRefStr, EnumString, EnumProperty, VariantArray)]
pub enum HandsfreeAltTab {
	#[strum(props(Translation = "APP_SETTINGS.OPTION.HMD_ONLY"))]
	#[default]
	Hmd,
	#[strum(props(Translation = "APP_SETTINGS.OPTION.EYE_ONLY"))]
	EyeTracking,
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, AsRefStr, EnumString, EnumProperty, VariantArray)]
pub enum SttProviderKind {
	#[default]
	#[strum(props(Translation = "APP_SETTINGS.OPTION.STT_WHISPER"))]
	WhisperStt,

	#[strum(props(Translation = "APP_SETTINGS.OPTION.STT_WEB_API"))]
	WebApiStt,
}

impl From<HandsfreeAltTab> for HandsfreePointer {
	fn from(value: HandsfreeAltTab) -> Self {
		match value {
			HandsfreeAltTab::Hmd => HandsfreePointer::HmdOnly,
			HandsfreeAltTab::EyeTracking => HandsfreePointer::EyeTrackingOnly,
		}
	}
}

/// What the game gets for one kind of input while WayVR takes the controllers (Monado only).
#[derive(
	Debug,
	Clone,
	Copy,
	PartialEq,
	Eq,
	PartialOrd,
	Ord,
	Serialize,
	Deserialize,
	AsRefStr,
	EnumString,
	EnumProperty,
	VariantArray,
)]
pub enum GameInputMode {
	/// The live values.
	#[strum(props(
		Translation = "APP_SETTINGS.OPTION.GAME_INPUT_PASS",
		Tooltip = "APP_SETTINGS.OPTION.GAME_INPUT_PASS_HELP"
	))]
	Pass,
	/// The values the game saw when blocking started: a held grip stays held, a pushed stick stays pushed.
	#[strum(props(
		Translation = "APP_SETTINGS.OPTION.GAME_INPUT_HOLD",
		Tooltip = "APP_SETTINGS.OPTION.GAME_INPUT_HOLD_HELP"
	))]
	Hold,
	/// Nothing: released, centered, untracked.
	#[strum(props(
		Translation = "APP_SETTINGS.OPTION.GAME_INPUT_BLOCK",
		Tooltip = "APP_SETTINGS.OPTION.GAME_INPUT_BLOCK_HELP"
	))]
	Block,
}

const fn def_game_input_pass() -> GameInputMode {
	GameInputMode::Pass
}

const fn def_game_input_hold() -> GameInputMode {
	GameInputMode::Hold
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ChromaKeyParams {
	pub hsv_min: [f32; 3],
	pub hsv_max: [f32; 3],
	pub curve: f32,
	pub despill: f32,
}

fn hsv_green() -> [f32; 3] {
	[2.0 / 6.0, 1.0, 1.0]
}

impl Default for ChromaKeyParams {
	fn default() -> Self {
		Self {
			hsv_min: hsv_green(),
			hsv_max: hsv_green(),
			curve: 0.0, // Monado will ignore chroma keying completely if this value is zero
			despill: 0.0,
		}
	}
}

impl ChromaKeyParams {
	pub fn update_hsv_range_from_rgb(&mut self, rgb_color: drawing::Color, range_h: f32, range_s: f32, range_v: f32) {
		let hsv = HsvColor::from(rgb_color);
		self.hsv_min[0] = hsv.h - range_h / 2.0;
		self.hsv_min[1] = hsv.s - range_s / 2.0;
		self.hsv_min[2] = hsv.v - range_v / 2.0;
		self.hsv_max[0] = hsv.h + range_h / 2.0;
		self.hsv_max[1] = hsv.s + range_s / 2.0;
		self.hsv_max[2] = hsv.v + range_v / 2.0;
	}

	// Inverse of `update_hsv_range_from_rgb` function
	pub fn get_rgb_and_hsv_ranges(&self) -> (drawing::Color, f32, f32, f32) {
		(
			HsvColor::new(
				(self.hsv_min[0] + self.hsv_max[0]) / 2.0,
				(self.hsv_min[1] + self.hsv_max[1]) / 2.0,
				(self.hsv_min[2] + self.hsv_max[2]) / 2.0,
				1.0,
			)
			.to_rgb(),
			self.hsv_max[0] - self.hsv_min[0],
			self.hsv_max[1] - self.hsv_min[1],
			self.hsv_max[2] - self.hsv_min[2],
		)
	}
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SerializedWindowSet {
	pub name: Arc<str>,

	#[serde(default)]
	pub overlays: SerializedWindowStates,

	#[serde(default)]
	pub hidden_overlays: SerializedWindowStates,
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy, Eq, PartialEq, EnumString, VariantNames, AsRefStr)]
pub enum AppPosMode {
	Floating,
	Anchored,
	Static,
}
#[derive(Debug, Serialize, Deserialize, Clone, Copy, Eq, PartialEq, EnumString, VariantNames, AsRefStr)]
pub enum AppOrientationMode {
	Wide,
	SemiWide,
	Square,
	SemiTall,
	Tall,
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy, Eq, PartialEq, EnumString, VariantNames, AsRefStr)]
pub enum AppCompositorMode {
	Cage,
	Native,
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy, Eq, PartialEq, EnumString, VariantNames, AsRefStr)]
pub enum AppResMode {
	Res1440,
	Res1080,
	Res720,
	Res480,
}

#[derive(Eq, PartialEq, Debug, Clone, Serialize, Deserialize)]
pub struct PinnedApp {
	pub app_id: Rc<str>, // desktop entry app id, for example "libreoffice-draw"
	pub compositor_mode: AppCompositorMode,
	pub pos_mode: AppPosMode,
	pub orientation_mode: AppOrientationMode,
	pub res_mode: AppResMode,
}

pub const fn def_pw_tokens() -> PwTokenMap {
	AStrMap::new()
}

const fn def_mouse_move_interval_ms() -> i32 {
	10 // 100fps
}

const fn def_click_freeze_time_ms() -> i32 {
	300
}

/// One haptic pulse: strength 0..1 (before `haptics_strength`), duration in milliseconds
/// (before `haptics_duration`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct HapticPulse {
	pub strength: f32,
	pub duration_ms: f32,
}

const fn pulse(strength: f32, duration_ms: f32) -> HapticPulse {
	HapticPulse { strength, duration_ms }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct HapticEventsConfig {
	/// Pointer moves onto a button in WayVR's panels (keyboard, watch, dashboard).
	pub hover: HapticPulse,
	/// Key pressed on the on-screen keyboard.
	pub key_press: HapticPulse,
	/// Click (any button) on a screen, window or panel.
	pub click: HapticPulse,
	/// Window / panel grabbed.
	pub grab: HapticPulse,
	/// Window / panel released.
	pub release: HapticPulse,
	/// Playspace drag / rotation started.
	pub playspace_start: HapticPulse,
	/// Playspace drag / rotation ended.
	pub playspace_end: HapticPulse,
	/// Light tick while moving the playspace, every `playspace_tick_distance` / `_angle`.
	pub playspace_tick: HapticPulse,
	/// Meters of playspace drag per tick.
	pub playspace_tick_distance: f32,
	/// Degrees of playspace rotation per tick.
	pub playspace_tick_angle: f32,
}

impl Default for HapticEventsConfig {
	fn default() -> Self {
		Self {
			hover: pulse(0.15, 8.0),
			key_press: pulse(0.35, 15.0),
			click: pulse(0.3, 12.0),
			grab: pulse(0.45, 25.0),
			release: pulse(0.3, 15.0),
			playspace_start: pulse(0.5, 30.0),
			playspace_end: pulse(0.35, 20.0),
			playspace_tick: pulse(0.15, 6.0),
			playspace_tick_distance: 0.1,
			playspace_tick_angle: 10.0,
		}
	}
}

const fn def_true() -> bool {
	true
}

const fn def_one() -> f32 {
	1.0
}

const fn def_space_rotate_stick_speed() -> f32 {
	180.0
}

const fn def_space_fly_speed() -> f32 {
	4.0
}

const fn def_space_fly_tilt() -> f32 {
	25.0
}

const fn def_half() -> f32 {
	0.5
}

const fn def_point7() -> f32 {
	0.7
}

const fn def_point3() -> f32 {
	0.3
}

const fn def_point15() -> f32 {
	0.15
}

const fn def_osc_port() -> u16 {
	9000
}

fn deserialize_or_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
	D: Deserializer<'de>,
	T: Deserialize<'de> + Default,
{
	let value = serde_json::Value::deserialize(deserializer)?;
	Ok(T::deserialize(value).unwrap_or_default())
}

fn def_timezones() -> Vec<String> {
	const EMEA: i32 = -60 * 60; // UTC-1
	const APAC: i32 = 5 * 60 * 60; // UTC+5

	let offset = chrono::Local::now().offset().fix();
	match offset.local_minus_utc() {
		i32::MIN..EMEA => vec!["Europe/Paris".into(), "Asia/Tokyo".into()],
		EMEA..APAC => vec!["America/New_York".into(), "Asia/Tokyo".into()],
		APAC..=i32::MAX => vec!["Europe/Paris".into(), "America/New_York".into()],
	}
}

fn def_default() -> Arc<str> {
	"Default".into()
}

fn def_theme_path() -> Arc<str> {
	"theme".into()
}

const fn def_max_height() -> u16 {
	1440
}

#[derive(Deserialize, Serialize)]
pub struct GeneralConfig {
	#[serde(default = "def_theme_path")]
	pub theme_path: Arc<str>,

	pub language: Option<locale::Language>, // auto-detected at runtime if unset

	#[serde(default = "def_one")]
	#[serde(alias = "ui_animation_speed", alias = "animation_speed" /* old name */)]
	pub ui_animation_speed: f32,

	#[serde(default = "def_one")]
	#[serde(alias = "ui_round_multiplier", alias = "round_multiplier" /* old name */)]
	pub ui_round_multiplier: f32,

	#[serde(default = "def_point3")]
	pub ui_gradient_intensity: f32,

	/// Fixed xkb layout for the on-screen keyboard labels and WayVR's own compositor, as
	/// `layout` or `layout(variant)` (e.g. `pl`, `de(nodeadkeys)`). Unset = follow the desktop.
	/// Desktop windows always get the desktop's own layout (keys are sent as key codes).
	#[serde(default)]
	pub default_keymap: Option<String>,

	#[serde(default)]
	pub keyboard_layouts: Vec<Arc<str>>,

	#[serde(default)]
	pub keyboard_model: KeyboardModel,

	#[serde(default)]
	pub attribs: AStrMap<Vec<BackendAttribValue>>,

	#[serde(default = "def_click_freeze_time_ms")]
	pub click_freeze_time_ms: i32,

	#[serde(default)]
	pub invert_scroll_direction_x: bool,

	#[serde(default)]
	pub invert_scroll_direction_y: bool,

	#[serde(default = "def_one")]
	pub scroll_speed: f32,

	#[serde(default = "def_one")]
	pub long_press_duration: f32,

	#[serde(default = "def_mouse_move_interval_ms")]
	pub mouse_move_interval_ms: i32,

	#[serde(default = "def_true")]
	pub notifications_enabled: bool,

	#[serde(default = "def_true")]
	pub notifications_sound_enabled: bool,

	#[serde(default)]
	pub notification_topics: IdMap<ToastTopic, ToastDisplayMethod>,

	#[serde(default = "def_true")]
	pub keyboard_sound_enabled: bool,

	#[serde(default = "def_one")]
	pub keyboard_scale: f32,

	#[serde(default = "def_one")]
	pub default_overlay_scale: f32,

	#[serde(default = "def_half")]
	pub watch_view_angle_min: f32,

	#[serde(default = "def_point7")]
	pub watch_view_angle_max: f32,

	#[serde(default = "def_osc_port")]
	pub osc_out_port: u16,

	#[serde(default)]
	pub upright_screen_fix: bool,

	#[serde(default)]
	pub double_cursor_fix: bool,

	#[serde(default = "def_true")]
	pub enable_watch: bool,

	#[serde(default = "def_true")]
	pub sets_on_watch: bool,

	#[serde(default = "def_true")]
	pub show_grab_help: bool,

	#[serde(default)]
	pub custom_panels: AStrSet,

	#[serde(default)]
	pub capture_method: CaptureMethod,

	#[serde(default)]
	pub input_emulation_method: InputEmulationMethod,

	#[serde(default = "def_true")]
	pub allow_sliding: bool,

	/// Controller vibration for overlay interactions (key presses, clicks, grabs, playspace).
	#[serde(default = "def_true")]
	pub haptics_enabled: bool,

	/// Multiplier for the strength of every haptic pulse.
	#[serde(default = "def_one")]
	pub haptics_strength: f32,

	/// Multiplier for the duration of every haptic pulse.
	#[serde(default = "def_one")]
	pub haptics_duration: f32,

	/// Vibration frequency in Hz. 0 = runtime/driver default (Monado's Lighthouse driver: 200 Hz).
	#[serde(default)]
	pub haptics_frequency: f32,

	/// Per-event pulses. A strength of 0 disables that event.
	#[serde(default)]
	pub haptics_events: HapticEventsConfig,

	/// Playspace drag / rotate (all bindings of those actions) don't start while the overlay set is
	/// shown, so the same buttons can click overlays. Playspace reset is not affected.
	#[serde(default)]
	pub space_controls_only_when_hidden: bool,

	/// While grabbing, the overlay keeps its orientation relative to the hand (full 6DoF follow)
	/// instead of turning to face the HMD. Holding click_modifier_right inverts this while grabbing.
	#[serde(default)]
	pub grab_follow_rotation: bool,

	/// Smoothing of the grabbed overlay's position, as a reaction speed in 1/s
	/// (higher = snappier, e.g. 15). 0 = no smoothing.
	#[serde(default)]
	pub grab_position_damping: f32,

	/// Smoothing of the grabbed overlay's rotation, as a reaction speed in 1/s
	/// (higher = snappier, e.g. 25). 0 = no smoothing.
	#[serde(default)]
	pub grab_rotation_damping: f32,

	/// Multiplier for push/pull speed (scroll Y while grabbing, see allow_sliding).
	#[serde(default = "def_one")]
	pub grab_stick_distance_speed: f32,

	/// Scale a grabbed overlay with scroll X (thumbstick left/right) while grabbing.
	/// Value is the scale rate: full deflection for 1 s scales by e^value. Right = bigger.
	/// Negative inverts. 0 = disabled.
	#[serde(default)]
	pub grab_stick_scale_speed: f32,

	/// XSOverlay-style scale gesture: while grabbing, hold click (trigger) and move the hand
	/// forward/back along the pointer direction. Moving the hand 1 m scales by e^value;
	/// forward = bigger, negative inverts. 0 = disabled (trigger + scroll Y scaling stays available).
	#[serde(default)]
	pub grab_scale_gesture_speed: f32,

	#[serde(default)]
	pub focus_follows_mouse_mode: bool,

	#[serde(default)]
	pub left_handed_mouse: bool,

	#[serde(default)]
	pub block_game_input: bool,

	#[serde(default = "def_true")]
	pub block_game_input_ignore_watch: bool,

	/// With `block_game_input`, while an overlay is pointed at: what the game gets for the
	/// controller poses, buttons, triggers and thumbsticks. Monado 1.18 (local dev build); older
	/// Monado blocks the inputs and passes the poses.
	#[serde(default = "def_game_input_pass")]
	pub block_game_input_poses: GameInputMode,

	#[serde(default = "def_game_input_hold")]
	pub block_game_input_buttons: GameInputMode,

	#[serde(default = "def_game_input_hold")]
	pub block_game_input_triggers: GameInputMode,

	#[serde(default = "def_game_input_hold")]
	pub block_game_input_thumbsticks: GameInputMode,

	/// The game's thumbsticks are blocked while overlays are shown, pointed at or not, so a
	/// drifting stick can't move you. Monado 1.18 (local dev build).
	#[serde(default)]
	pub block_game_thumbsticks_while_shown: bool,

	/// Hold the game's controller poses where they are while typing on the keyboard (block them on
	/// Monado older than 1.18).
	#[serde(default)]
	pub block_poses_on_kbd_interaction: bool,

	#[serde(default = "def_one")]
	pub space_drag_multiplier: f32,

	#[serde(default)]
	pub skybox_texture: Arc<str>,

	#[serde(default = "def_true")]
	pub use_skybox: bool,

	#[serde(default = "def_true")]
	pub use_passthrough: bool,

	#[serde(default = "def_max_height")]
	pub screen_max_height: u16,

	#[serde(default)]
	pub screen_render_down: bool,

	#[serde(default = "def_point3")]
	pub pointer_lerp_factor: f32,

	#[serde(default = "def_true")]
	pub space_drag_unlocked: bool,

	#[serde(default)]
	pub space_drag_affects_world: bool,

	#[serde(default)]
	pub space_rotate_unlocked: bool,

	/// While an all-axes playspace rotation is held (space_rotate_free, or space_rotate with
	/// space_rotate_unlocked), the thumbsticks turn the playspace too, on top of the hand rotation:
	/// X rolls around the head's forward axis, Y pitches around its right axis (no yaw). The sticks
	/// don't scroll meanwhile.
	#[serde(default)]
	pub space_rotate_stick: bool,

	/// Degrees per second at full thumbstick deflection, for `space_rotate_stick`.
	#[serde(default = "def_space_rotate_stick_speed")]
	pub space_rotate_stick_speed: f32,

	/// Meters per second at a full press of the `space_fly` binding (flying while a playspace
	/// rotation is held).
	#[serde(default = "def_space_fly_speed")]
	pub space_fly_speed: f32,

	/// Degrees the `space_fly` direction is tilted down from the pointer's aim ray (the Index's aim
	/// ray points well above where the controller body points).
	#[serde(default = "def_space_fly_tilt")]
	pub space_fly_tilt: f32,

	#[serde(default)]
	pub space_gravity_enabled: bool,

	#[serde(default = "def_one")]
	pub space_gravity_gravity: f32,

	#[serde(default = "def_one")]
	pub space_gravity_damping: f32,

	#[serde(default = "def_one")]
	pub space_gravity_fling_strength: f32,

	#[serde(default = "def_one")]
	pub space_gravity_ground_friction: f32,

	#[serde(default)]
	pub space_gravity_floor_height: f32,

	#[serde(default)]
	pub alt_click_down: Vec<String>,

	#[serde(default)]
	pub alt_click_up: Vec<String>,

	#[serde(default = "def_timezones")]
	pub timezones: Vec<String>,

	#[serde(default)]
	pub clock_12h: bool,

	#[serde(default)]
	pub sets: Vec<SerializedWindowSet>,

	#[serde(default)]
	/// Obsolete, only used for reading
	/// Use `sets` with `name: "global"`
	pub global_set: SerializedWindowStates,

	#[serde(default)]
	pub spawn_overlays: Vec<Arc<str>>,

	#[serde(default, deserialize_with = "deserialize_or_default")]
	pub autostart_apps: Vec<WvrProcessLaunchParams>,

	#[serde(default)]
	pub pinned_apps: Vec<PinnedApp>,

	#[serde(default)]
	pub last_set: u32,

	#[serde(default = "def_true")]
	pub show_username: bool,

	#[serde(default)]
	pub opaque_background: bool,

	#[serde(default)]
	pub xwayland_by_default: bool,

	#[serde(default)]
	pub context_menu_hold_and_release: bool,

	#[serde(default)]
	pub keyboard_middle_click_mode: AltModifier,

	#[serde(default)]
	pub handsfree_pointer: HandsfreePointer,

	#[serde(default)]
	pub handsfree_alt_tab: HandsfreeAltTab,

	#[serde(default = "def_one")]
	pub grid_opacity: f32,

	#[serde(default)]
	pub chroma_key_params: ChromaKeyParams,

	#[serde(default)]
	pub tutorial_graduated: bool,

	#[serde(default)]
	pub whisper_model: Arc<str>,

	#[serde(default)]
	pub whisper_gpu: u32,

	#[serde(default)]
	pub stt_provider: SttProviderKind,

	#[serde(default)]
	pub stt_provider_url: Option<Arc<str>>,

	#[serde(default)]
	pub stt_provider_key: Option<Arc<str>>,

	#[serde(default)]
	pub stt_provider_model: Option<Arc<str>>,

	#[serde(default)]
	pub whisper_recent_languages: Vec<Arc<str>>,

	#[serde(default = "def_default")]
	pub color_palette: Arc<str>,

	#[serde(default)]
	pub snap_angle_deg: f32,

	#[serde(default = "def_true")]
	pub wvr_mouse_acceleration: bool,

	#[serde(default)]
	pub wvr_mouse_speed: f32,

	#[serde(default)]
	pub wvr_input_capture: InputCaptureMethod,

	#[serde(default)]
	pub default_positioning: DefaultPositioning,

	#[serde(default = "def_one")]
	pub default_opacity: f32,

	#[serde(default = "def_point15")]
	pub default_curvature: f32,

	#[serde(default)]
	pub middle_grabs_single: bool,

	#[serde(default)]
	pub state_version: u32,

	#[serde(default)]
	pub config_version: u32,
}

// Sorted alphabetically
#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy, Eq, PartialEq, AsRefStr, EnumString)]
pub enum SettingType {
	AllowSliding,
	BlockGameInput,
	BlockGameInputButtons,
	BlockGameInputIgnoreWatch,
	BlockGameInputPoses,
	BlockGameInputThumbsticks,
	BlockGameInputTriggers,
	BlockGameThumbsticksWhileShown,
	BlockPosesOnKbdInteraction,
	CaptureMethod,
	ClickFreezeTimeMs,
	Clock12h,
	DefaultCurvature,
	DefaultOpacity,
	DefaultOverlayScale,
	DefaultPositioning,
	DoubleCursorFix,
	EnableWatch,
	FocusFollowsMouseMode,
	GrabFollowRotation,
	GrabPositionDamping,
	GrabRotationDamping,
	GrabScaleGestureSpeed,
	GrabStickDistanceSpeed,
	GrabStickScaleSpeed,
	GridOpacity,
	HapticsDuration,
	HapticsEnabled,
	HapticsFrequency,
	HapticsStrength,
	HandsfreeAltTab,
	HandsfreePointer,
	InputCaptureMethod,
	InputEmulationMethod,
	InvertScrollDirectionX,
	InvertScrollDirectionY,
	KeyboardMiddleClick,
	KeyboardModel,
	KeyboardSoundEnabled,
	Language,
	LeftHandedMouse,
	LongPressDuration,
	MiddleGrabsSingle,
	MouseAcceleration,
	MouseSpeed,
	NotificationsEnabled,
	NotificationsSoundEnabled,
	OpaqueBackground,
	PointerLerpFactor,
	ScreenRenderDown,
	ScrollSpeed,
	SetsOnWatch,
	ShowGrabHelp,
	ShowUsername,
	SnapAngleDeg,
	SpaceControlsOnlyWhenHidden,
	SpaceDragAffectsWorld,
	SpaceDragMultiplier,
	SpaceDragUnlocked,
	SpaceGravityDamping,
	SpaceGravityEnabled,
	SpaceGravityFlingStrength,
	SpaceGravityFloorHeight,
	SpaceGravityGravity,
	SpaceGravityGroundFriction,
	SpaceRotateStick,
	SpaceRotateStickSpeed,
	SpaceRotateUnlocked,
	SpaceFlySpeed,
	SpaceFlyTilt,
	SttProvider,
	UiAnimationSpeed,
	UiGradientIntensity,
	UiRoundMultiplier,
	UprightScreenFix,
	UsePassthrough,
	UseSkybox,
	WatchViewAngleMax,
	WatchViewAngleMin,
	XwaylandByDefault,
}

impl SettingType {
	pub fn mut_var(self, config: &'_ mut GeneralConfig) -> SettingVarRef<'_> {
		match self {
			// Bool
			Self::AllowSliding => SettingVarRef::Bool(&mut config.allow_sliding),
			Self::BlockGameInput => SettingVarRef::Bool(&mut config.block_game_input),
			Self::BlockGameInputIgnoreWatch => SettingVarRef::Bool(&mut config.block_game_input_ignore_watch),
			Self::BlockGameThumbsticksWhileShown => SettingVarRef::Bool(&mut config.block_game_thumbsticks_while_shown),
			Self::BlockPosesOnKbdInteraction => SettingVarRef::Bool(&mut config.block_poses_on_kbd_interaction),
			Self::Clock12h => SettingVarRef::Bool(&mut config.clock_12h),
			Self::DoubleCursorFix => SettingVarRef::Bool(&mut config.double_cursor_fix),
			Self::EnableWatch => SettingVarRef::Bool(&mut config.enable_watch),
			Self::FocusFollowsMouseMode => SettingVarRef::Bool(&mut config.focus_follows_mouse_mode),
			Self::GrabFollowRotation => SettingVarRef::Bool(&mut config.grab_follow_rotation),
			Self::HapticsEnabled => SettingVarRef::Bool(&mut config.haptics_enabled),
			Self::ShowGrabHelp => SettingVarRef::Bool(&mut config.show_grab_help),
			Self::InvertScrollDirectionX => SettingVarRef::Bool(&mut config.invert_scroll_direction_x),
			Self::InvertScrollDirectionY => SettingVarRef::Bool(&mut config.invert_scroll_direction_y),
			Self::KeyboardSoundEnabled => SettingVarRef::Bool(&mut config.keyboard_sound_enabled),
			Self::LeftHandedMouse => SettingVarRef::Bool(&mut config.left_handed_mouse),
			Self::MiddleGrabsSingle => SettingVarRef::Bool(&mut config.middle_grabs_single),
			Self::MouseAcceleration => SettingVarRef::Bool(&mut config.wvr_mouse_acceleration),
			Self::NotificationsEnabled => SettingVarRef::Bool(&mut config.notifications_enabled),
			Self::NotificationsSoundEnabled => SettingVarRef::Bool(&mut config.notifications_sound_enabled),
			Self::OpaqueBackground => SettingVarRef::Bool(&mut config.opaque_background),
			Self::ScreenRenderDown => SettingVarRef::Bool(&mut config.screen_render_down),
			Self::SetsOnWatch => SettingVarRef::Bool(&mut config.sets_on_watch),
			Self::ShowUsername => SettingVarRef::Bool(&mut config.show_username),
			Self::SpaceControlsOnlyWhenHidden => SettingVarRef::Bool(&mut config.space_controls_only_when_hidden),
			Self::SpaceDragAffectsWorld => SettingVarRef::Bool(&mut config.space_drag_affects_world),
			Self::SpaceDragUnlocked => SettingVarRef::Bool(&mut config.space_drag_unlocked),
			Self::SpaceGravityEnabled => SettingVarRef::Bool(&mut config.space_gravity_enabled),
			Self::SpaceRotateStick => SettingVarRef::Bool(&mut config.space_rotate_stick),
			Self::SpaceRotateUnlocked => SettingVarRef::Bool(&mut config.space_rotate_unlocked),
			Self::UprightScreenFix => SettingVarRef::Bool(&mut config.upright_screen_fix),
			Self::UsePassthrough => SettingVarRef::Bool(&mut config.use_passthrough),
			Self::UseSkybox => SettingVarRef::Bool(&mut config.use_skybox),
			Self::XwaylandByDefault => SettingVarRef::Bool(&mut config.xwayland_by_default),
			// F32
			Self::DefaultCurvature => SettingVarRef::F32(&mut config.default_curvature),
			Self::DefaultOpacity => SettingVarRef::F32(&mut config.default_opacity),
			Self::DefaultOverlayScale => SettingVarRef::F32(&mut config.default_overlay_scale),
			Self::GrabPositionDamping => SettingVarRef::F32(&mut config.grab_position_damping),
			Self::HapticsDuration => SettingVarRef::F32(&mut config.haptics_duration),
			Self::HapticsFrequency => SettingVarRef::F32(&mut config.haptics_frequency),
			Self::HapticsStrength => SettingVarRef::F32(&mut config.haptics_strength),
			Self::GrabRotationDamping => SettingVarRef::F32(&mut config.grab_rotation_damping),
			Self::GrabScaleGestureSpeed => SettingVarRef::F32(&mut config.grab_scale_gesture_speed),
			Self::GrabStickDistanceSpeed => SettingVarRef::F32(&mut config.grab_stick_distance_speed),
			Self::GrabStickScaleSpeed => SettingVarRef::F32(&mut config.grab_stick_scale_speed),
			Self::GridOpacity => SettingVarRef::F32(&mut config.grid_opacity),
			Self::LongPressDuration => SettingVarRef::F32(&mut config.long_press_duration),
			Self::MouseSpeed => SettingVarRef::F32(&mut config.wvr_mouse_speed),
			Self::PointerLerpFactor => SettingVarRef::F32(&mut config.pointer_lerp_factor),
			Self::ScrollSpeed => SettingVarRef::F32(&mut config.scroll_speed),
			Self::SnapAngleDeg => SettingVarRef::F32(&mut config.snap_angle_deg),
			Self::SpaceDragMultiplier => SettingVarRef::F32(&mut config.space_drag_multiplier),
			Self::SpaceGravityDamping => SettingVarRef::F32(&mut config.space_gravity_damping),
			Self::SpaceGravityFlingStrength => SettingVarRef::F32(&mut config.space_gravity_fling_strength),
			Self::SpaceGravityFloorHeight => SettingVarRef::F32(&mut config.space_gravity_floor_height),
			Self::SpaceRotateStickSpeed => SettingVarRef::F32(&mut config.space_rotate_stick_speed),
			Self::SpaceFlySpeed => SettingVarRef::F32(&mut config.space_fly_speed),
			Self::SpaceFlyTilt => SettingVarRef::F32(&mut config.space_fly_tilt),
			Self::SpaceGravityGravity => SettingVarRef::F32(&mut config.space_gravity_gravity),
			Self::SpaceGravityGroundFriction => SettingVarRef::F32(&mut config.space_gravity_ground_friction),
			Self::UiAnimationSpeed => SettingVarRef::F32(&mut config.ui_animation_speed),
			Self::UiGradientIntensity => SettingVarRef::F32(&mut config.ui_gradient_intensity),
			Self::UiRoundMultiplier => SettingVarRef::F32(&mut config.ui_round_multiplier),
			Self::WatchViewAngleMax => SettingVarRef::F32(&mut config.watch_view_angle_max),
			Self::WatchViewAngleMin => SettingVarRef::F32(&mut config.watch_view_angle_min),
			// I32
			Self::ClickFreezeTimeMs => SettingVarRef::I32(&mut config.click_freeze_time_ms),
			_ => panic!("Requested unsupported SettingType"),
		}
	}
}

#[derive(Debug)]
pub enum SettingVarRef<'a> {
	Bool(&'a mut bool),
	I32(&'a mut i32),
	F32(&'a mut f32),
}

impl<'a> TryFrom<SettingVarRef<'a>> for &'a mut bool {
	type Error = anyhow::Error;

	fn try_from(value: SettingVarRef<'a>) -> Result<Self, Self::Error> {
		match value {
			SettingVarRef::Bool(n) => Ok(n),
			_ => anyhow::bail!("Incorrect setting type, expected bool"),
		}
	}
}

impl<'a> TryFrom<SettingVarRef<'a>> for &'a mut i32 {
	type Error = anyhow::Error;

	fn try_from(value: SettingVarRef<'a>) -> Result<Self, Self::Error> {
		match value {
			SettingVarRef::I32(n) => Ok(n),
			_ => anyhow::bail!("Incorrect setting type, expected i32"),
		}
	}
}

impl<'a> TryFrom<SettingVarRef<'a>> for &'a mut f32 {
	type Error = anyhow::Error;

	fn try_from(value: SettingVarRef<'a>) -> Result<Self, Self::Error> {
		match value {
			SettingVarRef::F32(n) => Ok(n),
			_ => anyhow::bail!("Incorrect setting type, expected f32"),
		}
	}
}

impl<'a> SettingVarRef<'a> {
	pub fn set(&mut self, v: SettingVar) -> anyhow::Result<()> {
		match self {
			SettingVarRef::Bool(c) => **c = v.try_into()?,
			SettingVarRef::I32(c) => **c = v.try_into()?,
			SettingVarRef::F32(c) => **c = v.try_into()?,
		}
		Ok(())
	}
}

#[derive(Debug, From, Clone, TryInto)]
#[try_into(error(anyhow::Error))]
pub enum SettingVar {
	Bool(bool),
	I32(i32),
	F32(f32),
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn haptic_events_partial_override_keeps_defaults() {
		let c: HapticEventsConfig =
			serde_json5::from_str("{ key_press: { strength: 0.8, duration_ms: 20 }, playspace_tick_angle: 5 }").unwrap();
		assert_eq!(c.key_press, HapticPulse { strength: 0.8, duration_ms: 20.0 });
		assert_eq!(c.playspace_tick_angle, 5.0);
		assert_eq!(c.grab, HapticEventsConfig::default().grab);
	}
}
