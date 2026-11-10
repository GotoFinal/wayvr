//! OpenXR bindings editor: a list of generic bindings for one controller profile.
//!
//! A binding = action + pointer + any number of inputs (all must be active: chords of any size,
//! inputs from either hand) + tap count.
//! Every input has its own settings: threshold for analog/2D inputs, region and dead zone for 2D
//! positions, and inversion. Legacy per-action entries are converted to bindings when opened.

use glam::Vec2;
use std::rc::Rc;
use strum::{EnumProperty, IntoEnumIterator};
use wgui::{
	assets::AssetPathRef,
	components::{
		button::{ButtonClickEvent, ComponentButton},
		slider::{ComponentSlider, ValueIndex},
	},
	i18n::Translation,
	layout::{Layout, WidgetID},
	parser::{Fetchable, ParseDocumentParams, ParserState, TemplateParams},
	task::Tasks,
	widget::label::WidgetLabel,
	windowing::context_menu::{self, TickResult},
};
use wlx_common::{
	config_io,
	openxr_actions::{
		OneOrMany, OpenXrInputProfile, XrBinding, XrBindingAction, XrBindingHand, XrBindingInput, XrPathKind, XrRegion,
		XrTapCount, load_xr_input_profiles, xr_path_kind,
	},
	openxr_bindings_schema::{
		DEFAULT_BUTTON_THRESHOLDS, XrControllerProfile, XrInputComponent, XrInputSide, XrInputSubpathKind,
	},
};

use crate::{
	frontend::{FrontendTask, FrontendTasks},
	tab::settings::horiz_cell,
	util::{
		openxr_bindings::BindingsDropdown,
		popup_manager::{MountPopupOnceParams, MountPopupOnceParamsExtra, PopupHolder, PopupPadding},
		wgui_simple,
	},
	views::{ViewTrait, ViewUpdateParams},
};

#[derive(Clone)]
enum Task {
	Save,
	Cancel,
	OpenContextMenu(Vec2, Vec<context_menu::Cell>),
	AddBinding,
	RemoveBinding(usize),
	AddInput(usize),
	RemoveInput(usize, usize),
	/// binding, input, 0 = release / 1 = press, value
	SetThreshold(usize, usize, usize, f32),
	SetDeadzone(usize, usize, f32),
}

pub struct Params<'a> {
	pub layout: &'a mut Layout,
	pub parent_id: WidgetID,
	pub controller_profile: &'static XrControllerProfile,
	pub close_callback: Box<dyn FnOnce()>,
}

pub struct View {
	parser_state: ParserState,
	tasks: Tasks<Task>,
	list_parent: WidgetID,
	profiles: Vec<OpenXrInputProfile>,
	cur_profile_idx: usize,
	context_menu: context_menu::ContextMenu,
	controller_profile: &'static XrControllerProfile,
	close_callback: Option<Box<dyn FnOnce()>>,
}

impl ViewTrait for View {
	fn update(&mut self, par: &mut ViewUpdateParams) -> anyhow::Result<()> {
		let mut needs_refresh = false;

		for task in self.tasks.drain() {
			match task {
				Task::Save => {
					let content = serde_json::to_string_pretty(&self.profiles)
						.map_err(|e| anyhow::anyhow!("Failed to serialize profiles: {e}"))?;
					config_io::save("openxr_actions.json5", &content)
						.map_err(|e| anyhow::anyhow!("Failed to save bindings: {e}"))?;

					if let Some(close_callback) = self.close_callback.take() {
						close_callback();
					}
				}
				Task::Cancel => {
					if let Some(close_callback) = self.close_callback.take() {
						close_callback();
					}
				}
				Task::OpenContextMenu(position, cells) => {
					self.context_menu.open(context_menu::OpenParams {
						on_custom_attribs: None,
						position: position.into(),
						blueprint: context_menu::Blueprint::Cells(Rc::new(cells)),
					});
				}
				Task::AddBinding => {
					let profile = self.controller_profile;
					let hand = if profile.find_userpath(XrInputSide::Right).is_some() {
						XrBindingHand::Right
					} else {
						XrBindingHand::Left
					};
					let input = default_input(profile, side_for_hand(hand));
					self.bindings_mut().push(XrBinding {
						action: XrBindingAction::Click,
						hand,
						inputs: input.into_iter().collect(),
						taps: XrTapCount::Single,
					});
					needs_refresh = true;
				}
				Task::RemoveBinding(bi) => {
					if bi < self.bindings_mut().len() {
						self.bindings_mut().remove(bi);
					}
					needs_refresh = true;
				}
				Task::AddInput(bi) => {
					let profile = self.controller_profile;
					if let Some(b) = self.bindings_mut().get_mut(bi)
						&& let Some(input) = default_input(profile, side_for_hand(b.hand))
					{
						b.inputs.push(input);
					}
					needs_refresh = true;
				}
				Task::RemoveInput(bi, ii) => {
					if let Some(b) = self.bindings_mut().get_mut(bi)
						&& ii < b.inputs.len()
					{
						b.inputs.remove(ii);
					}
					needs_refresh = true;
				}
				Task::SetThreshold(bi, ii, which, value) => {
					if let Some(input) = self.input_mut(bi, ii) {
						let t = input.threshold.get_or_insert(DEFAULT_BUTTON_THRESHOLDS);
						t[which] = value;
					}
				}
				Task::SetDeadzone(bi, ii, value) => {
					if let Some(input) = self.input_mut(bi, ii) {
						input.deadzone = Some(value);
					}
				}
			}
		}

		// dropdown selections: "op;binding;input;value"
		if let TickResult::Action(context_menu::Action::Named(name)) =
			self.context_menu.tick(par.layout, &mut self.parser_state)?
			&& let [op, bi, ii, value] = name.splitn(4, ';').collect::<Vec<_>>()[..]
			&& let Ok(bi) = bi.parse::<usize>()
		{
			let ii = ii.parse::<usize>().ok();
			self.apply_choice(op, bi, ii, value);
			needs_refresh = true;
		}

		if needs_refresh {
			self.refresh(par.layout)?;
		}

		Ok(())
	}
}

impl View {
	pub fn new(params: Params) -> anyhow::Result<Self> {
		let doc_params = &ParseDocumentParams::builtin("gui/view/bindings.xml");

		let mut profiles = load_xr_input_profiles();

		let cur_profile_idx = profiles
			.iter()
			.position(|i| i.profile.as_str() == &*params.controller_profile.profile_id)
			.unwrap_or_else(|| {
				let idx = profiles.len();
				profiles.push(OpenXrInputProfile {
					profile: params.controller_profile.profile_id.to_string(),
					..Default::default()
				});
				idx
			});

		// the editor works on generic bindings only
		profiles[cur_profile_idx].migrate_to_bindings();

		let parser_state = wgui::parser::parse_from_assets(doc_params, params.layout, params.parent_id)?;
		let list_parent = parser_state.fetch_widget(&params.layout.state, "list_parent")?.id;
		let tasks = Tasks::new();

		tasks.handle_button(
			&parser_state.fetch_component_as::<ComponentButton>("btn_save")?,
			Task::Save,
		);
		tasks.handle_button(
			&parser_state.fetch_component_as::<ComponentButton>("btn_cancel")?,
			Task::Cancel,
		);

		let mut me = Self {
			parser_state,
			tasks,
			list_parent,
			profiles,
			cur_profile_idx,
			context_menu: context_menu::ContextMenu::default(),
			controller_profile: params.controller_profile,
			close_callback: Some(params.close_callback),
		};

		me.ensure_pose_and_haptics();
		me.refresh(params.layout)?;

		Ok(me)
	}

	fn bindings_mut(&mut self) -> &mut Vec<XrBinding> {
		&mut self.profiles[self.cur_profile_idx].bindings
	}

	fn input_mut(&mut self, bi: usize, ii: usize) -> Option<&mut XrBindingInput> {
		self.bindings_mut().get_mut(bi)?.inputs.get_mut(ii)
	}

	fn apply_choice(&mut self, op: &str, bi: usize, ii: Option<usize>, value: &str) {
		let profile = self.controller_profile;
		let Some(b) = self.bindings_mut().get_mut(bi) else {
			return;
		};

		match op {
			"action" => {
				if let Ok(a) = XrBindingAction::try_from(value) {
					b.action = a;
				}
			}
			"hand" => {
				if let Ok(h) = XrBindingHand::try_from(value) {
					b.hand = h;
				}
			}
			"taps" => {
				if let Ok(t) = XrTapCount::try_from(value) {
					b.taps = t;
				}
			}
			_ => {
				let Some(input) = ii.and_then(|ii| b.inputs.get_mut(ii)) else {
					return;
				};
				apply_input_choice(input, op, value, profile);
			}
		}
	}

	fn refresh(&mut self, layout: &mut Layout) -> anyhow::Result<()> {
		let mut mp = MacroParams {
			parser_state: &mut self.parser_state,
			doc_params: &ParseDocumentParams::builtin("gui/view/bindings.xml"),
			layout,
			tasks: self.tasks.clone(),
			idx: 0,
		};

		mp.layout.remove_children(self.list_parent);

		let profile = self.controller_profile;
		let bindings = &self.profiles[self.cur_profile_idx].bindings;
		for (bi, binding) in bindings.iter().enumerate() {
			binding_card(&mut mp, self.list_parent, profile, bi, binding)?;
		}

		let cell = horiz_cell(mp.layout, self.list_parent)?;
		button(
			&mut mp,
			cell,
			"APP_SETTINGS.BINDINGS.ADD_BINDING",
			"@/dashboard/add.svg",
			Task::AddBinding,
		)?;

		Ok(())
	}

	fn ensure_pose_and_haptics(&mut self) {
		let cur_profile = &mut self.profiles[self.cur_profile_idx];

		let profile_left = self.controller_profile.find_userpath(XrInputSide::Left);
		let profile_right = self.controller_profile.find_userpath(XrInputSide::Right);

		let action = cur_profile.pose.get_or_insert_default();
		if action.left.is_none() && profile_left.is_some() {
			action.left = Some(OneOrMany::One("/user/hand/left/input/aim/pose".into()));
		}
		if action.right.is_none() && profile_right.is_some() {
			action.right = Some(OneOrMany::One("/user/hand/right/input/aim/pose".into()));
		}

		let action = cur_profile.haptic.get_or_insert_default();
		let has_haptic = |p: Option<&wlx_common::openxr_bindings_schema::XrControllerUserPath>| {
			p.map(|x| x.find_subpath(XrInputSubpathKind::Haptic).is_some())
				.unwrap_or_default()
		};
		if action.left.is_none() && has_haptic(profile_left) {
			action.left = Some(OneOrMany::One("/user/hand/left/output/haptic".into()));
		}
		if action.right.is_none() && has_haptic(profile_right) {
			action.right = Some(OneOrMany::One("/user/hand/right/output/haptic".into()));
		}
	}
}

pub fn mount_popup(
	frontend_tasks: FrontendTasks,
	popup: PopupHolder<View>,
	controller_profile: &'static XrControllerProfile,
) {
	frontend_tasks
		.clone()
		.push(FrontendTask::MountPopupOnce(MountPopupOnceParams::new(
			Translation::from_raw_text(controller_profile.display_name),
			Box::new(move |data| {
				let close_callback = popup.get_close_callback(data.layout);
				let view = View::new(Params {
					layout: data.layout,
					parent_id: data.id_content,
					controller_profile,
					close_callback,
				})?;

				popup.set_view(data.handle, view, None);
				Ok(popup.get_close_callback(data.layout))
			}),
			MountPopupOnceParamsExtra {
				padding: PopupPadding::None,
			},
		)));
}

struct MacroParams<'a> {
	pub layout: &'a mut Layout,
	pub parser_state: &'a mut ParserState,
	pub doc_params: &'a ParseDocumentParams<'a>,
	pub tasks: Tasks<Task>,
	pub idx: usize,
}

// ---------------------------------------------------------------------------------------------
// Paths

/// (hand, control, component). Component None = the whole 2D position (trackpad / thumbstick).
#[derive(Clone, Copy)]
struct InputPath {
	side: XrInputSide,
	subpath: XrInputSubpathKind,
	component: Option<XrInputComponent>,
}

impl InputPath {
	fn parse(path: &str) -> Option<Self> {
		let (side, rest) = if let Some(rest) = path.strip_prefix("/user/hand/left/input/") {
			(XrInputSide::Left, rest)
		} else {
			(XrInputSide::Right, path.strip_prefix("/user/hand/right/input/")?)
		};
		let (subpath, component) = match rest.rsplit_once('/') {
			Some((sub, comp)) => (sub, Some(XrInputComponent::try_from(comp).ok()?)),
			None => (rest, None),
		};
		Some(Self {
			side,
			subpath: XrInputSubpathKind::try_from(subpath).ok()?,
			component,
		})
	}

	fn to_path(self) -> String {
		let side = self.side.as_ref();
		let sub = self.subpath.as_ref();
		match self.component {
			Some(c) => format!("/user/hand/{side}/input/{sub}/{}", c.as_ref()),
			None => format!("/user/hand/{side}/input/{sub}"),
		}
	}
}

fn side_for_hand(hand: XrBindingHand) -> XrInputSide {
	match hand {
		XrBindingHand::Left => XrInputSide::Left,
		_ => XrInputSide::Right,
	}
}

fn usable_subpaths(profile: &XrControllerProfile, side: XrInputSide) -> Vec<XrInputSubpathKind> {
	profile
		.find_userpath(side)
		.map(|up| {
			up.paths
				.iter()
				.filter(|x| !x.kind.get_bool("Hidden").unwrap_or_default())
				.filter(|x| !x.components.is_empty())
				.map(|x| x.kind)
				.collect()
		})
		.unwrap_or_default()
}

/// Components of a control; None = 2D position (offered when the control has X and Y).
fn usable_components(
	profile: &XrControllerProfile,
	side: XrInputSide,
	subpath: XrInputSubpathKind,
) -> Vec<Option<XrInputComponent>> {
	let Some(sub) = profile.find_userpath(side).and_then(|up| up.find_subpath(subpath)) else {
		return vec![];
	};
	let mut out: Vec<Option<XrInputComponent>> = sub
		.components
		.iter()
		.filter(|c| !matches!(c, XrInputComponent::Pose))
		.map(|c| Some(*c))
		.collect();
	if sub.components.contains(&XrInputComponent::X) && sub.components.contains(&XrInputComponent::Y) {
		out.push(None);
	}
	out
}

fn default_input(profile: &XrControllerProfile, side: XrInputSide) -> Option<XrBindingInput> {
	let side = if profile.find_userpath(side).is_some() {
		side
	} else {
		[XrInputSide::Left, XrInputSide::Right]
			.into_iter()
			.find(|s| profile.find_userpath(*s).is_some())?
	};
	let subpaths = usable_subpaths(profile, side);
	let subpath = subpaths
		.iter()
		.copied()
		.find(|s| *s == XrInputSubpathKind::Trigger)
		.or_else(|| subpaths.first().copied())?;
	let component = *usable_components(profile, side, subpath).first()?;
	Some(XrBindingInput::new(
		InputPath {
			side,
			subpath,
			component,
		}
		.to_path(),
	))
}

/// Change one part of an input's path, keeping the rest where it still exists, and drop settings
/// that do not apply to the new kind of input.
fn apply_input_choice(input: &mut XrBindingInput, op: &str, value: &str, profile: &XrControllerProfile) {
	match op {
		"region" => {
			input.region = XrRegion::try_from(value).ok();
			input.deadzone = None;
			return;
		}
		"invert" => {
			input.invert = value == "inverted";
			return;
		}
		_ => {}
	}

	let Some(mut p) = InputPath::parse(&input.path) else {
		// unparseable (hand-written) path: rebuild from scratch on the chosen hand
		if op == "side"
			&& let Ok(side) = XrInputSide::try_from(value)
			&& let Some(new) = default_input(profile, side)
		{
			input.path = new.path;
		}
		return;
	};

	match op {
		"side" => {
			let Ok(side) = XrInputSide::try_from(value) else {
				return;
			};
			p.side = side;
			let subs = usable_subpaths(profile, side);
			if !subs.contains(&p.subpath) {
				let Some(first) = subs.first() else { return };
				p.subpath = *first;
			}
		}
		"subpath" => {
			let Ok(sub) = XrInputSubpathKind::try_from(value) else {
				return;
			};
			p.subpath = sub;
		}
		"comp" => {
			p.component = if value == "position" {
				None
			} else {
				match XrInputComponent::try_from(value) {
					Ok(c) => Some(c),
					Err(_) => return,
				}
			};
		}
		_ => {
			log::warn!("Unknown input op {op}");
			return;
		}
	}

	let comps = usable_components(profile, p.side, p.subpath);
	if !comps.contains(&p.component) {
		let Some(first) = comps.first() else { return };
		p.component = *first;
	}

	input.path = p.to_path();
	match xr_path_kind(&input.path) {
		XrPathKind::Bool => {
			input.threshold = None;
			input.region = None;
			input.deadzone = None;
		}
		XrPathKind::Analog => {
			input.region = None;
			input.deadzone = None;
		}
		XrPathKind::Vec2 => {}
	}
}

// ---------------------------------------------------------------------------------------------
// Widgets

fn binding_card(
	mp: &mut MacroParams,
	parent: WidgetID,
	profile: &XrControllerProfile,
	bi: usize,
	binding: &XrBinding,
) -> anyhow::Result<()> {
	let id = mp.idx.to_string();
	mp.idx += 1;
	let mut params = TemplateParams::new();
	params.insert("id", id.as_str());
	mp.parser_state
		.instantiate_template(mp.doc_params, "BindingCard", mp.layout, parent, params)?;
	let card = mp.parser_state.get_widget_id(&id)?;

	// --- action line
	let row = horiz_cell(mp.layout, card)?;
	dropdown(
		mp,
		row,
		"APP_SETTINGS.BINDINGS.ACTION_HELP",
		"180",
		action_title(binding.action),
		XrBindingAction::iter()
			.map(|a| (format!("action;{bi};-;{}", a.as_ref()), action_title(a)))
			.collect(),
	)?;

	let hands: Vec<XrBindingHand> = XrBindingHand::iter()
		.filter(|h| match h {
			XrBindingHand::Left => profile.find_userpath(XrInputSide::Left).is_some(),
			XrBindingHand::Right => profile.find_userpath(XrInputSide::Right).is_some(),
			XrBindingHand::Handsfree => true,
			// the controller schema has no headset inputs: keep existing headset bindings only
			XrBindingHand::Head => binding.hand == XrBindingHand::Head,
		})
		.collect();
	dropdown(
		mp,
		row,
		"APP_SETTINGS.BINDINGS.POINTER_HELP",
		"100",
		hand_title(binding.hand),
		hands
			.into_iter()
			.map(|h| (format!("hand;{bi};-;{}", h.as_ref()), hand_title(h)))
			.collect(),
	)?;

	dropdown(
		mp,
		row,
		"APP_SETTINGS.BINDINGS.CLICK.TYPE",
		"100",
		taps_title(binding.taps),
		XrTapCount::iter()
			.map(|t| (format!("taps;{bi};-;{}", t.as_ref()), taps_title(t)))
			.collect(),
	)?;

	button(
		mp,
		row,
		"APP_SETTINGS.BINDINGS.DELETE_BINDING",
		"@/dashboard/trash.svg",
		Task::RemoveBinding(bi),
	)?;

	// --- inputs (all must be active)
	for (ii, input) in binding.inputs.iter().enumerate() {
		input_row(mp, card, profile, bi, ii, input, binding.action)?;
	}

	let row = horiz_cell(mp.layout, card)?;
	button(
		mp,
		row,
		"APP_SETTINGS.BINDINGS.ADD_INPUT",
		"@/dashboard/add.svg",
		Task::AddInput(bi),
	)?;

	Ok(())
}

fn input_row(
	mp: &mut MacroParams,
	parent: WidgetID,
	profile: &XrControllerProfile,
	bi: usize,
	ii: usize,
	input: &XrBindingInput,
	action: XrBindingAction,
) -> anyhow::Result<()> {
	let row = horiz_cell(mp.layout, parent)?;
	let kind = xr_path_kind(&input.path);

	let Some(p) = InputPath::parse(&input.path) else {
		// hand-written path the schema does not know: show it, allow replacing or removing it
		wgui_simple::create_label(mp.layout, row, Translation::from_raw_text(input.path.as_str()))?;
		side_dropdown(mp, row, profile, bi, ii, None)?;
		button(
			mp,
			row,
			"APP_SETTINGS.BINDINGS.REMOVE_INPUT",
			"@/dashboard/remove_circle.svg",
			Task::RemoveInput(bi, ii),
		)?;
		return Ok(());
	};

	wgui_simple::create_icon(
		mp.layout,
		row,
		Vec2::new(28.0, 28.0),
		AssetPathRef::BuiltIn(&format!("dashboard/hand_{}.svg", p.side.as_ref())),
	)?;
	side_dropdown(mp, row, profile, bi, ii, Some(p.side))?;

	dropdown(
		mp,
		row,
		"APP_SETTINGS.BINDINGS.SUBPATH",
		"100",
		BindingsDropdown::translation(&p.subpath),
		usable_subpaths(profile, p.side)
			.into_iter()
			.map(|s| {
				(
					format!("subpath;{bi};{ii};{}", s.as_ref()),
					BindingsDropdown::translation(&s),
				)
			})
			.collect(),
	)?;

	dropdown(
		mp,
		row,
		"APP_SETTINGS.BINDINGS.COMPONENT",
		"100",
		comp_title(p.component),
		usable_components(profile, p.side, p.subpath)
			.into_iter()
			.map(|c| {
				let v = c.map_or_else(|| "position".to_string(), |c| c.as_ref().to_string());
				(format!("comp;{bi};{ii};{v}"), comp_title(c))
			})
			.collect(),
	)?;

	let is_scroll_value = action == XrBindingAction::Scroll && kind != XrPathKind::Bool && input.region.is_none();

	if kind == XrPathKind::Vec2 {
		let items = std::iter::once(None)
			.chain(XrRegion::iter().map(Some))
			.map(|r| {
				let v = r.map_or_else(|| "none".to_string(), |r| r.as_ref().to_string());
				(format!("region;{bi};{ii};{v}"), region_title(r))
			})
			.collect();
		dropdown(
			mp,
			row,
			"APP_SETTINGS.BINDINGS.REGION_HELP",
			"110",
			region_title(input.region),
			items,
		)?;
	}

	match (kind, input.region) {
		(XrPathKind::Vec2, Some(region)) => {
			let dz = input.deadzone.unwrap_or(region.default_deadzone());
			value_slider(mp, row, "APP_SETTINGS.BINDINGS.DEADZONE", dz, bi, ii)?;
		}
		(XrPathKind::Analog | XrPathKind::Vec2, None) if !is_scroll_value => {
			threshold_slider(mp, row, input.threshold, bi, ii)?;
		}
		_ => {}
	}

	if !is_scroll_value {
		let cur = if input.invert { "inverted" } else { "normal" };
		dropdown(
			mp,
			row,
			"APP_SETTINGS.BINDINGS.INVERT_HELP",
			"90",
			invert_title(cur),
			["normal", "inverted"]
				.into_iter()
				.map(|v| (format!("invert;{bi};{ii};{v}"), invert_title(v)))
				.collect(),
		)?;
	}

	button(
		mp,
		row,
		"APP_SETTINGS.BINDINGS.REMOVE_INPUT",
		"@/dashboard/remove_circle.svg",
		Task::RemoveInput(bi, ii),
	)?;

	Ok(())
}

fn side_dropdown(
	mp: &mut MacroParams,
	row: WidgetID,
	profile: &XrControllerProfile,
	bi: usize,
	ii: usize,
	current: Option<XrInputSide>,
) -> anyhow::Result<()> {
	let side_title = |s: Option<XrInputSide>| {
		Translation::from_translation_key(match s {
			Some(XrInputSide::Left) => "APP_SETTINGS.BINDINGS.LEFT",
			Some(XrInputSide::Right) => "APP_SETTINGS.BINDINGS.RIGHT",
			None => "APP_SETTINGS.OPTION.NONE",
		})
	};
	let items = [XrInputSide::Left, XrInputSide::Right]
		.into_iter()
		.filter(|s| profile.find_userpath(*s).is_some())
		.map(|s| (format!("side;{bi};{ii};{}", s.as_ref()), side_title(Some(s))))
		.collect();
	dropdown(
		mp,
		row,
		"APP_SETTINGS.BINDINGS.INPUT_HAND_HELP",
		"70",
		side_title(current),
		items,
	)
}

/// A dropdown whose items carry their own "op;binding;input;value" action strings.
fn dropdown(
	mp: &mut MacroParams,
	parent: WidgetID,
	tooltip: &str,
	min_width: &str,
	current: Translation,
	items: Vec<(String, Translation)>,
) -> anyhow::Result<()> {
	let id = mp.idx.to_string();
	mp.idx += 1;

	let mut params = TemplateParams::new();
	params.insert("id", id.as_str());
	params.insert("tooltip", tooltip);
	params.insert("min_width", min_width);
	mp.parser_state
		.instantiate_template(mp.doc_params, "DropdownButton", mp.layout, parent, params)?;

	{
		let mut label = mp
			.parser_state
			.fetch_widget_as::<WidgetLabel>(&mp.layout.state, &format!("{id}_value"))?;
		label.set_text_simple(&mut mp.layout.state.globals.get(), current);
	}

	let cells: Rc<[context_menu::Cell]> = items
		.into_iter()
		.map(|(action, title)| {
			context_menu::Cell::Button(context_menu::Button {
				title,
				action: context_menu::Action::Named(action.into()),
				..Default::default()
			})
		})
		.collect();

	let btn = mp.parser_state.fetch_component_as::<ComponentButton>(&id)?;
	btn.on_click(Rc::new({
		let tasks = mp.tasks.clone();
		move |_common, e: ButtonClickEvent| {
			tasks.push(Task::OpenContextMenu(
				e.mouse_pos_absolute.unwrap_or_default(),
				cells.to_vec(),
			));
			Ok(())
		}
	}));

	Ok(())
}

fn button(mp: &mut MacroParams, parent: WidgetID, translation: &str, icon: &str, task: Task) -> anyhow::Result<()> {
	let id = mp.idx.to_string();
	mp.idx += 1;

	let mut params = TemplateParams::new();
	params.insert("id", id.as_str());
	params.insert("translation", translation);
	params.insert("icon", icon);
	mp.parser_state
		.instantiate_template(mp.doc_params, "SmallButton", mp.layout, parent, params)?;

	let btn = mp.parser_state.fetch_component_as::<ComponentButton>(&id)?;
	mp.tasks.handle_button(&btn, task);
	Ok(())
}

fn threshold_slider(
	mp: &mut MacroParams,
	parent: WidgetID,
	current: Option<[f32; 2]>,
	bi: usize,
	ii: usize,
) -> anyhow::Result<()> {
	let id = mp.idx.to_string();
	mp.idx += 1;
	let current = current.unwrap_or(DEFAULT_BUTTON_THRESHOLDS);

	let mut params = TemplateParams::new();
	params.insert("id", id.as_str());
	params.insert("tooltip", "APP_SETTINGS.BINDINGS.THRESHOLD");
	params.insert("value", format!("{:.2}", current[0]));
	params.insert("value2", format!("{:.2}", current[1]));
	params.insert("min", "0.0");
	params.insert("max", "1.0");
	params.insert("step", "0.05");
	mp.parser_state
		.instantiate_template(mp.doc_params, "ThresholdSlider", mp.layout, parent, params)?;

	let slider = mp.parser_state.fetch_component_as::<ComponentSlider>(&id)?;
	slider.on_value_changed(Box::new({
		let tasks = mp.tasks.clone();
		move |_common, e| {
			let which = if matches!(e.index, ValueIndex::Primary) { 0 } else { 1 };
			tasks.push(Task::SetThreshold(bi, ii, which, e.value));
		}
	}));
	Ok(())
}

fn value_slider(
	mp: &mut MacroParams,
	parent: WidgetID,
	tooltip: &str,
	value: f32,
	bi: usize,
	ii: usize,
) -> anyhow::Result<()> {
	let id = mp.idx.to_string();
	mp.idx += 1;

	let mut params = TemplateParams::new();
	params.insert("id", id.as_str());
	params.insert("tooltip", tooltip);
	params.insert("value", format!("{value:.2}"));
	params.insert("min", "0.0");
	params.insert("max", "0.9");
	params.insert("step", "0.05");
	mp.parser_state
		.instantiate_template(mp.doc_params, "ValueSlider", mp.layout, parent, params)?;

	let slider = mp.parser_state.fetch_component_as::<ComponentSlider>(&id)?;
	slider.on_value_changed(Box::new({
		let tasks = mp.tasks.clone();
		move |_common, e| tasks.push(Task::SetDeadzone(bi, ii, e.value))
	}));
	Ok(())
}

// ---------------------------------------------------------------------------------------------
// Titles

fn upper_key(prefix: &str, s: &str) -> Translation {
	Translation::from_translation_key(format!("{prefix}.{}", s.to_uppercase()))
}

fn action_title(a: XrBindingAction) -> Translation {
	upper_key("APP_SETTINGS.BINDINGS.ACTION", a.as_ref())
}

fn hand_title(h: XrBindingHand) -> Translation {
	upper_key("APP_SETTINGS.BINDINGS.POINTER", h.as_ref())
}

fn taps_title(t: XrTapCount) -> Translation {
	Translation::from_translation_key(match t {
		XrTapCount::Single => "APP_SETTINGS.BINDINGS.CLICK.ANY",
		XrTapCount::Double => "APP_SETTINGS.BINDINGS.CLICK.DOUBLE",
		XrTapCount::Triple => "APP_SETTINGS.BINDINGS.CLICK.TRIPLE",
	})
}

fn region_title(r: Option<XrRegion>) -> Translation {
	upper_key(
		"APP_SETTINGS.BINDINGS.REGION",
		&r.map_or_else(|| "any".to_string(), |r| r.as_ref().to_string()),
	)
}

fn comp_title(c: Option<XrInputComponent>) -> Translation {
	match c {
		Some(c) => BindingsDropdown::translation(&c),
		None => Translation::from_translation_key("APP_SETTINGS.BINDINGS.COMP.POSITION"),
	}
}

fn invert_title(v: &str) -> Translation {
	upper_key("APP_SETTINGS.BINDINGS.INVERT", v)
}
