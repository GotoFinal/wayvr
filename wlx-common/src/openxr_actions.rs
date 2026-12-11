use serde::{Deserialize, Serialize};
use strum::{AsRefStr, EnumIter, EnumString};

use crate::config_io;

const DEFAULT_XR_INPUT_PROFILES: &str = include_str!("../assets/openxr_actions.json5");

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OneOrMany<T> {
	One(T),
	Many(Vec<T>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OpenXrInputChordMember {
	Path(String),
	Detailed {
		path: String,
		#[serde(skip_serializing_if = "Option::is_none")]
		threshold: Option<[f32; 2]>,
	},
}

impl OpenXrInputChordMember {
	pub fn path(&self) -> &str {
		match self {
			Self::Path(path) | Self::Detailed { path, .. } => path,
		}
	}

	pub fn threshold(&self) -> Option<[f32; 2]> {
		match self {
			Self::Path(_) => None,
			Self::Detailed { threshold, .. } => *threshold,
		}
	}
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct OpenXrInputAction {
	#[serde(skip_serializing_if = "Option::is_none")]
	pub left: Option<OneOrMany<String>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub right: Option<OneOrMany<String>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub handsfree: Option<OneOrMany<String>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub head: Option<OneOrMany<String>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub left_chord: Option<Vec<OpenXrInputChordMember>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub right_chord: Option<Vec<OpenXrInputChordMember>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub threshold_left: Option<[f32; 2]>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub threshold_right: Option<[f32; 2]>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub double_click: Option<bool>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub triple_click: Option<bool>,
	/// Chord: input paths (from either hand) that must ALL be held for this action to fire.
	/// Example: `space_reset: { left: "/user/hand/left/input/a/click", chord: "/user/hand/right/input/trackpad/click" }`
	#[serde(skip_serializing_if = "Option::is_none")]
	pub chord: Option<OneOrMany<String>>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct OpenXrInputProfile {
	pub profile: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub pose: Option<OpenXrInputAction>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub click: Option<OpenXrInputAction>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub grab: Option<OpenXrInputAction>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub alt_click: Option<OpenXrInputAction>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub show_hide: Option<OpenXrInputAction>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub toggle_dashboard: Option<OpenXrInputAction>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub space_drag: Option<OpenXrInputAction>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub space_rotate: Option<OpenXrInputAction>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub space_reset: Option<OpenXrInputAction>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub click_modifier_right: Option<OpenXrInputAction>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub click_modifier_middle: Option<OpenXrInputAction>,
	/// Optional 2D position (e.g. a trackpad) that splits the click modifiers by region:
	/// right modifier on the lower half, middle modifier on the upper half.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub click_modifier_position: Option<OpenXrInputAction>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub move_mouse: Option<OpenXrInputAction>,
	/// Second click source with its own thresholds (e.g. trackpad force, which peaks far lower
	/// than the trigger). Combined with `click`; the click modifiers apply to it the same way.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub click_secondary: Option<OpenXrInputAction>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub scroll: Option<OpenXrInputAction>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub haptic: Option<OpenXrInputAction>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub volume_up: Option<OpenXrInputAction>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub volume_down: Option<OpenXrInputAction>,
	/// Generic bindings. The per-action fields above (except `pose` and `haptic`) are the legacy
	/// format; they are converted into bindings at load time, see [`OpenXrInputProfile::effective_bindings`].
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub bindings: Vec<XrBinding>,
}

// -------------------------------------------------------------------------------------------------
// Generic bindings

/// What a binding does. `click_right` / `click_middle` are complete clicks of that mouse button
/// (no modifier needed); `click_modifier_*` change what the next `click` does.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, EnumString, AsRefStr, EnumIter)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum XrBindingAction {
	Click,
	ClickRight,
	ClickMiddle,
	Grab,
	Scroll,
	ShowHide,
	ToggleDashboard,
	SpaceDrag,
	SpaceRotate,
	/// Playspace rotation on all axes, regardless of the `space_rotate_unlocked` setting.
	SpaceRotateFree,
	SpaceReset,
	/// Playspace rotation back to the saved center's, around the head; position kept.
	SpaceResetRotation,
	/// While a playspace rotation is held: fly where this binding's hand points, faster the further
	/// its analog input (e.g. the trigger) is pressed.
	SpaceFly,
	ClickModifierRight,
	ClickModifierMiddle,
	AltClick,
	MoveMouse,
	VolumeUp,
	VolumeDown,
}

/// Which pointer the binding drives. The inputs themselves may come from either hand.
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, EnumString, AsRefStr, EnumIter)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum XrBindingHand {
	#[default]
	Left,
	Right,
	Handsfree,
	/// Buttons on the headset. No pointer: only show_hide, toggle_dashboard and the volume actions
	/// do anything here.
	Head,
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, EnumString, AsRefStr, EnumIter)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum XrTapCount {
	#[default]
	Single,
	Double,
	Triple,
}

/// Region of a 2D input (trackpad / thumbstick position).
/// Halves (`top`…`right`) split at ±deadzone (default 0). Directions (`north`…`west`) are 90° wedges
/// outside the center circle, `center` is inside it (radius = deadzone, default 0.5).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, EnumString, AsRefStr, EnumIter)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum XrRegion {
	Top,
	Bottom,
	Left,
	Right,
	North,
	South,
	East,
	West,
	Center,
}

impl XrBindingAction {
	/// The binding's first analog / 2D input (no region, not inverted) is a value the action reads,
	/// not a condition.
	pub const fn reads_value(self) -> bool {
		matches!(self, Self::Scroll | Self::SpaceFly)
	}
}

impl XrRegion {
	pub const fn default_deadzone(self) -> f32 {
		match self {
			Self::Top | Self::Bottom | Self::Left | Self::Right => 0.0,
			_ => 0.5,
		}
	}

	pub fn contains(self, x: f32, y: f32, deadzone: f32) -> bool {
		let r = x.hypot(y);
		match self {
			Self::Top => y > deadzone,
			Self::Bottom => y < -deadzone,
			Self::Left => x < -deadzone,
			Self::Right => x > deadzone,
			Self::Center => r < deadzone,
			Self::North => r >= deadzone && y >= x.abs(),
			Self::South => r >= deadzone && -y >= x.abs(),
			Self::East => r >= deadzone && x > y.abs(),
			Self::West => r >= deadzone && -x > y.abs(),
		}
	}
}

/// One input of a binding.
///
/// - Bool paths (`…/click`, `…/touch`, `…/dpad_*`): active while true.
/// - Analog paths (`…/value`, `…/force`, `…/x`, `…/y`): active above `threshold` (hysteresis).
/// - 2D paths (`…/trackpad`, `…/thumbstick`): with `region`, active while the position is in it;
///   without, active while pushed past `threshold` (distance from center).
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct XrBindingInput {
	pub path: String,
	/// `[release, press]` for analog / 2D inputs. Default `[0.5, 0.7]`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub threshold: Option<[f32; 2]>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub region: Option<XrRegion>,
	/// Region split / center radius; see [`XrRegion`].
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub deadzone: Option<f32>,
	/// Active while the input is NOT active (still requires the input to exist on the controller).
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub invert: bool,
}

impl XrBindingInput {
	pub fn new(path: impl Into<String>) -> Self {
		Self {
			path: path.into(),
			..Default::default()
		}
	}
}

/// An action that fires while ALL `inputs` are active (any number, from either hand).
/// Whether playspace actions work while overlays are shown is the global
/// `space_controls_only_when_hidden` setting, not part of the binding.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct XrBinding {
	pub action: XrBindingAction,
	pub hand: XrBindingHand,
	#[serde(default)]
	pub inputs: Vec<XrBindingInput>,
	/// Tap count of the whole input combination.
	#[serde(default, skip_serializing_if = "is_default_taps")]
	pub taps: XrTapCount,
}

fn is_default_taps(t: &XrTapCount) -> bool {
	*t == XrTapCount::Single
}

/// Path kind, from the last path segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XrPathKind {
	Bool,
	Analog,
	Vec2,
}

pub fn xr_path_kind(path: &str) -> XrPathKind {
	let last = path.rsplit('/').next().unwrap_or_default();
	if matches!(last, "click" | "touch") || last.starts_with("dpad_") {
		XrPathKind::Bool
	} else if matches!(last, "value" | "force" | "x" | "y" | "proximity") {
		XrPathKind::Analog
	} else {
		XrPathKind::Vec2
	}
}

impl OpenXrInputProfile {
	/// Generic bindings plus the legacy per-action fields converted to bindings.
	pub fn effective_bindings(&self) -> Vec<XrBinding> {
		let mut out = self.bindings.clone();
		self.legacy_bindings(&mut out);
		out
	}

	/// Convert the legacy per-action fields into `bindings` and clear them.
	pub fn migrate_to_bindings(&mut self) {
		let mut legacy = Vec::new();
		self.legacy_bindings(&mut legacy);
		self.bindings.extend(legacy);
		self.click = None;
		self.grab = None;
		self.alt_click = None;
		self.show_hide = None;
		self.toggle_dashboard = None;
		self.space_drag = None;
		self.space_rotate = None;
		self.space_reset = None;
		self.click_modifier_right = None;
		self.click_modifier_middle = None;
		self.click_modifier_position = None;
		self.move_mouse = None;
		self.click_secondary = None;
		self.scroll = None;
		self.volume_up = None;
		self.volume_down = None;
	}

	fn legacy_bindings(&self, out: &mut Vec<XrBinding>) {
		use XrBindingAction as A;
		let fields: [(Option<&OpenXrInputAction>, A); 15] = [
			(self.click.as_ref(), A::Click),
			(self.click_secondary.as_ref(), A::Click),
			(self.grab.as_ref(), A::Grab),
			(self.scroll.as_ref(), A::Scroll),
			(self.show_hide.as_ref(), A::ShowHide),
			(self.toggle_dashboard.as_ref(), A::ToggleDashboard),
			(self.space_drag.as_ref(), A::SpaceDrag),
			(self.space_rotate.as_ref(), A::SpaceRotate),
			(self.space_reset.as_ref(), A::SpaceReset),
			(self.click_modifier_right.as_ref(), A::ClickModifierRight),
			(self.click_modifier_middle.as_ref(), A::ClickModifierMiddle),
			(self.alt_click.as_ref(), A::AltClick),
			(self.move_mouse.as_ref(), A::MoveMouse),
			(self.volume_up.as_ref(), A::VolumeUp),
			(self.volume_down.as_ref(), A::VolumeDown),
		];

		for (field, action) in fields {
			let Some(field) = field else { continue };
			let taps = if field.triple_click.unwrap_or_default() {
				XrTapCount::Triple
			} else if field.double_click.unwrap_or_default() {
				XrTapCount::Double
			} else {
				XrTapCount::Single
			};
			let chord: Vec<&String> = match field.chord.as_ref() {
				None => vec![],
				Some(OneOrMany::One(s)) => vec![s],
				Some(OneOrMany::Many(v)) => v.iter().collect(),
			};

			for (hand, paths, threshold) in [
				(XrBindingHand::Left, &field.left, field.threshold_left),
				(XrBindingHand::Right, &field.right, field.threshold_right),
				(XrBindingHand::Handsfree, &field.handsfree, None),
				(XrBindingHand::Head, &field.head, None),
			] {
				let paths: Vec<&String> = match paths {
					None => continue,
					Some(OneOrMany::One(s)) => vec![s],
					Some(OneOrMany::Many(v)) => v.iter().collect(),
				};
				// legacy: several paths on one action-hand = any of them (OR)
				for path in paths {
					let mut inputs = vec![XrBindingInput {
						threshold,
						..XrBindingInput::new(path.clone())
					}];
					inputs.extend(chord.iter().map(|c| XrBindingInput {
						threshold,
						..XrBindingInput::new((*c).clone())
					}));
					// legacy click_modifier_position: split the modifiers by trackpad half
					let split = match (action, &self.click_modifier_position) {
						(A::ClickModifierRight, Some(pos)) => Some((pos, XrRegion::Bottom)),
						(A::ClickModifierMiddle, Some(pos)) => Some((pos, XrRegion::Top)),
						_ => None,
					};
					if let Some((pos, region)) = split {
						let pos_path = match hand {
							XrBindingHand::Left => pos.left.as_ref(),
							XrBindingHand::Right => pos.right.as_ref(),
							XrBindingHand::Handsfree | XrBindingHand::Head => None,
						}
						.and_then(|v| match v {
							OneOrMany::One(p) => Some(p),
							OneOrMany::Many(v) => v.first(),
						});
						if let Some(p) = pos_path {
							inputs.push(XrBindingInput {
								region: Some(region),
								..XrBindingInput::new(p.clone())
							});
						}
					}
					out.push(XrBinding {
						action,
						hand,
						inputs,
						taps,
					});
				}
			}

			for (hand, members) in [
				(XrBindingHand::Left, &field.left_chord),
				(XrBindingHand::Right, &field.right_chord),
			] {
				let Some(members) = members.as_ref().filter(|m| !m.is_empty()) else {
					continue;
				};
				let inputs = members
					.iter()
					.map(|m| XrBindingInput {
						threshold: m.threshold(),
						..XrBindingInput::new(m.path())
					})
					.collect();
				out.push(XrBinding {
					action,
					hand,
					inputs,
					taps,
				});
			}
		}
	}
}

fn strip_axis_component(path: &str) -> String {
	if let Some((prefix, suffix)) = path.rsplit_once('/')
		&& (suffix == "x" || suffix == "y")
		&& (prefix.ends_with("/thumbstick") || prefix.ends_with("/trackpad") || prefix.ends_with("/joystick"))
	{
		return prefix.to_owned();
	}
	path.to_owned()
}

// TODO: remove this after thumbstick issue is not a thing anymore
fn normalize_profile(profile: &mut OpenXrInputProfile) {
	if let Some(action) = profile.pose.as_mut() {
		normalize_action(action);
	}
	if let Some(action) = profile.click.as_mut() {
		normalize_action(action);
	}
	if let Some(action) = profile.grab.as_mut() {
		normalize_action(action);
	}
	if let Some(action) = profile.alt_click.as_mut() {
		normalize_action(action);
	}
	if let Some(action) = profile.show_hide.as_mut() {
		normalize_action(action);
	}
	if let Some(action) = profile.toggle_dashboard.as_mut() {
		normalize_action(action);
	}
	if let Some(action) = profile.space_drag.as_mut() {
		normalize_action(action);
	}
	if let Some(action) = profile.space_rotate.as_mut() {
		normalize_action(action);
	}
	if let Some(action) = profile.space_reset.as_mut() {
		normalize_action(action);
	}
	if let Some(action) = profile.click_modifier_right.as_mut() {
		normalize_action(action);
	}
	if let Some(action) = profile.click_modifier_middle.as_mut() {
		normalize_action(action);
	}
	if let Some(action) = profile.move_mouse.as_mut() {
		normalize_action(action);
	}
	if let Some(action) = profile.scroll.as_mut() {
		normalize_action(action);
	}
	if let Some(action) = profile.haptic.as_mut() {
		normalize_action(action);
	}
	if let Some(action) = profile.volume_up.as_mut() {
		normalize_action(action);
	}
	if let Some(action) = profile.volume_down.as_mut() {
		normalize_action(action);
	}
}

fn normalize_action(action: &mut OpenXrInputAction) {
	let process_one_or_many = |opt: &mut Option<OneOrMany<String>>| {
		if let Some(paths) = opt {
			match paths {
				OneOrMany::One(p) => {
					let normalized = strip_axis_component(p);
					if normalized != *p {
						*p = normalized;
					}
				}
				OneOrMany::Many(ps) => {
					for p in ps.iter_mut() {
						let normalized = strip_axis_component(p);
						if normalized != *p {
							*p = normalized;
						}
					}
				}
			}
		}
	};

	process_one_or_many(&mut action.left);
	process_one_or_many(&mut action.right);
	process_one_or_many(&mut action.handsfree);
	process_one_or_many(&mut action.head);

	let process_chord = |members: &mut Option<Vec<OpenXrInputChordMember>>| {
		if let Some(m) = members {
			for member in m.iter_mut() {
				let path = member.path().to_owned();
				let normalized = strip_axis_component(&path);
				if normalized != path {
					let threshold = member.threshold();
					*member = if threshold.is_some() {
						OpenXrInputChordMember::Detailed {
							path: normalized,
							threshold,
						}
					} else {
						OpenXrInputChordMember::Path(normalized)
					};
				}
			}
		}
	};

	process_chord(&mut action.left_chord);
	process_chord(&mut action.right_chord);
}

pub fn load_xr_input_profiles() -> Vec<OpenXrInputProfile> {
	let mut profiles: Vec<OpenXrInputProfile> = serde_json5::from_str(DEFAULT_XR_INPUT_PROFILES).unwrap(); // want panic

	let Some(conf) = config_io::load("openxr_actions.json5") else {
		return profiles;
	};

	match serde_json5::from_str::<Vec<OpenXrInputProfile>>(&conf) {
		Ok(mut override_profiles) => {
			for new in override_profiles.iter_mut() {
				normalize_profile(new);
			}
			for new in override_profiles {
				if let Some(i) = profiles.iter().position(|old| old.profile == new.profile) {
					profiles[i] = new;
				} else {
					profiles.push(new);
				}
			}
		}
		Err(e) => {
			log::error!("Failed to load openxr_actions.json5: {e}");
		}
	}

	profiles
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn chord_parses_one_and_many() {
		let src = r#"[{
			profile: "/interaction_profiles/valve/index_controller",
			space_reset: { left: "/user/hand/left/input/a/click", chord: "/user/hand/right/input/trackpad/click" },
			show_hide: { double_click: true, left: "/user/hand/left/input/system/click",
				chord: ["/user/hand/right/input/b/click", "/user/hand/right/input/trigger/value"] },
			click: { left: "/user/hand/left/input/trigger/value" },
		}]"#;
		let p: Vec<OpenXrInputProfile> = serde_json5::from_str(src).unwrap();
		let reset = p[0].space_reset.as_ref().unwrap();
		assert!(matches!(reset.chord, Some(OneOrMany::One(ref s)) if s.ends_with("trackpad/click")));
		let sh = p[0].show_hide.as_ref().unwrap();
		assert!(matches!(sh.chord, Some(OneOrMany::Many(ref v)) if v.len() == 2));
		assert!(p[0].click.as_ref().unwrap().chord.is_none());
	}

	#[test]
	fn user_config_still_parses() {
		// the user's real ~/.config/wayvr/openxr_actions.json5 must keep loading
		let Some(home) = std::env::var_os("HOME") else { return };
		let path = std::path::Path::new(&home).join(".config/wayvr/openxr_actions.json5");
		let Ok(src) = std::fs::read_to_string(path) else { return };
		let p: Vec<OpenXrInputProfile> = serde_json5::from_str(&src).unwrap();
		assert!(!p.is_empty());
	}

	#[test]
	fn legacy_converts_to_bindings() {
		let src = r#"[{
			profile: "/interaction_profiles/valve/index_controller",
			click: { left: "/user/hand/left/input/trigger/value", right: "/user/hand/right/input/trigger/value",
				threshold_right: [0.4, 0.6] },
			show_hide: { double_click: true, left: ["/user/hand/left/input/a/click", "/user/hand/left/input/system/click"] },
			space_reset: { left: "/user/hand/left/input/a/click", chord: "/user/hand/right/input/trackpad/force" },
			click_modifier_right: { right: "/user/hand/right/input/trackpad/touch" },
			click_modifier_position: { right: "/user/hand/right/input/trackpad" },
		}]"#;
		let p: Vec<OpenXrInputProfile> = serde_json5::from_str(src).unwrap();
		let b = p[0].effective_bindings();

		let clicks: Vec<_> = b.iter().filter(|b| b.action == XrBindingAction::Click).collect();
		assert_eq!(clicks.len(), 2);
		let right = clicks.iter().find(|b| b.hand == XrBindingHand::Right).unwrap();
		assert_eq!(right.inputs[0].threshold, Some([0.4, 0.6]));

		// several paths on one legacy action-hand = separate bindings (OR)
		let sh: Vec<_> = b.iter().filter(|b| b.action == XrBindingAction::ShowHide).collect();
		assert_eq!(sh.len(), 2);
		assert!(sh.iter().all(|b| b.taps == XrTapCount::Double));

		// legacy chord = extra input of the same binding (AND)
		let reset = b.iter().find(|b| b.action == XrBindingAction::SpaceReset).unwrap();
		assert_eq!(reset.inputs.len(), 2);
		assert!(reset.inputs[1].path.ends_with("trackpad/force"));

		// legacy click_modifier_position = region input on the modifier binding
		let modr = b.iter().find(|b| b.action == XrBindingAction::ClickModifierRight).unwrap();
		assert_eq!(modr.inputs.len(), 2);
		assert_eq!(modr.inputs[1].region, Some(XrRegion::Bottom));

		// migrate + roundtrip keeps the same bindings
		let mut m = p[0].clone();
		m.migrate_to_bindings();
		assert!(m.click.is_none() && m.click_modifier_position.is_none());
		let json = serde_json::to_string(&m).unwrap();
		let back: OpenXrInputProfile = serde_json5::from_str(&json).unwrap();
		assert_eq!(back.effective_bindings(), b);
	}

	#[test]
	fn regions() {
		assert!(XrRegion::Bottom.contains(0.0, -0.3, 0.0));
		assert!(!XrRegion::Bottom.contains(0.0, 0.0, 0.0));
		assert!(XrRegion::Top.contains(0.2, 0.3, 0.1));
		assert!(XrRegion::Center.contains(0.1, 0.2, 0.5));
		assert!(XrRegion::North.contains(0.1, 0.8, 0.5));
		assert!(!XrRegion::North.contains(0.8, 0.1, 0.5));
		assert!(XrRegion::East.contains(0.8, 0.1, 0.5));
		assert!(XrRegion::South.contains(0.0, -0.9, 0.5));
		assert!(!XrRegion::South.contains(0.0, -0.3, 0.5));
	}

	#[test]
	fn path_kinds() {
		assert_eq!(xr_path_kind("/user/hand/right/input/trackpad/dpad_up"), XrPathKind::Bool);
		assert_eq!(xr_path_kind("/user/hand/right/input/a/touch"), XrPathKind::Bool);
		assert_eq!(xr_path_kind("/user/hand/right/input/trackpad/force"), XrPathKind::Analog);
		assert_eq!(xr_path_kind("/user/hand/right/input/thumbstick/y"), XrPathKind::Analog);
		assert_eq!(xr_path_kind("/user/hand/right/input/trackpad"), XrPathKind::Vec2);
	}

	#[test]
	fn defaults_convert() {
		let p: Vec<OpenXrInputProfile> = serde_json5::from_str(DEFAULT_XR_INPUT_PROFILES).unwrap();
		for profile in p.iter().filter(|p| !p.profile.contains("eye_gaze")) {
			assert!(!profile.effective_bindings().is_empty(), "{}", profile.profile);
		}
	}

	#[test]
	fn defaults_parse() {
		let p: Vec<OpenXrInputProfile> = serde_json5::from_str(DEFAULT_XR_INPUT_PROFILES).unwrap();
		assert!(!p.is_empty());
	}
}
