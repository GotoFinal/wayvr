use std::{cell::Cell, collections::HashMap, marker::PhantomData, rc::Rc};

use wgui::{
	components::{
		bar_graph::{ComponentBarGraph, ValueCell},
		button::ComponentButton,
		checkbox::ComponentCheckbox,
		color_selector::{ColorSelectorChangedCallback, ComponentColorSelector},
		slider::{ComponentSlider, SliderValueChangedCallback},
		tabs::ComponentTabs,
	},
	drawing::Color,
	i18n::Translation,
	layout::{Layout, LayoutTask, WidgetID},
	parser::{self, Fetchable, ParseDocumentParams, ParserState, TemplateParams},
	task::Tasks,
	widget::label::WidgetLabel,
};
use wlx_common::{
	config::GeneralConfig,
	dash_interface::{
		self, ConfigChangeKind, MonadoDumpSessionFrame, MonadoDynamicResolution, MonadoDynamicResolutionState,
	},
};

use crate::{frontend::Frontend, tab::Tab};

#[derive(Clone)]
enum TabNameEnum {
	ProcessList,
	GeneralSettings,
	DebugTimings,
}

impl TabNameEnum {
	fn from_string(s: &str) -> Option<Self> {
		match s {
			"process_list" => Some(TabNameEnum::ProcessList),
			"general_settings" => Some(TabNameEnum::GeneralSettings),
			"debug_timings" => Some(TabNameEnum::DebugTimings),
			_ => None,
		}
	}
}

#[derive(Clone)]
enum Task {
	SetBrightness(f32),
	SetRenderScale(f32),
	SetFrameDivisor(u32),
	SetSupersampleFilter(bool),
	SetDynamicResolution(MonadoDynamicResolution),
	SetTab(TabNameEnum),

	// `ProcessList` tab
	ProcessListRefresh,
	ProcessListFocusClient(i64),

	// `DebugTimings` tab
	DebugTimingsRefreshSessionList,
	DebugTimingsSetSessionId(i64),

	GeneralSettingsChromaUpdate,
}

struct SubtabProcessList {
	id_list_parent: WidgetID,
	state: ParserState,
	cells: Vec<parser::ParserData>,
}

struct SubtabGeneralSettings {
	render: RenderControls,
	_state: ParserState,

	slider_keying_curve: Rc<ComponentSlider>,
	slider_keying_despill: Rc<ComponentSlider>,
	slider_keying_hue_range: Rc<ComponentSlider>,
	slider_keying_saturation_range: Rc<ComponentSlider>,
	slider_keying_value_range: Rc<ComponentSlider>,
	cs_keying: Rc<ComponentColorSelector>,
}

struct DebugGraph {
	graph: Rc<ComponentBarGraph>,
}

struct DebugSessionList {
	#[allow(dead_code)]
	buttons: Vec<Rc<ComponentButton>>,
}

struct TimingsSession {
	resolved_name: Option<String>,
	last_frame: MonadoDumpSessionFrame,
}

struct Graphs {
	predicted_display_time: DebugGraph,
	predicted_frame_time: DebugGraph,
	predicted_wake_up_time: DebugGraph,
	predicted_gpu_done_time: DebugGraph,
	predicted_display_period: DebugGraph,
	display_time: DebugGraph,
	when_predicted: DebugGraph,
	when_wait_woke: DebugGraph,
	when_begin: DebugGraph,
	when_delivered: DebugGraph,
	when_gpu_done: DebugGraph,
}

type SessionsMap = HashMap<i64 /* session id */, TimingsSession>;

struct SubtabDebugTimings {
	#[allow(dead_code)]
	state: ParserState,

	graphs: Option<Graphs>,
	session_list: DebugSessionList,
	selected_session_id: Option<i64>,

	id_sessions_list_parent: WidgetID,
	id_timings_parent: WidgetID,

	sessions: SessionsMap,
}

#[allow(clippy::large_enum_variant)]
enum Subtab {
	Empty,
	ProcessList(SubtabProcessList),
	GeneralSettings(SubtabGeneralSettings),
	DebugTimings(SubtabDebugTimings),
}

pub struct TabMonado<T> {
	_state: ParserState,
	tasks: Tasks<Task>,

	marker: PhantomData<T>,

	id_content: WidgetID,
	subtab: Subtab,

	ticks: u32,
}

impl<T> Tab<T> for TabMonado<T> {
	fn update(&mut self, frontend: &mut Frontend<T>, _time_ms: u32, data: &mut T) -> anyhow::Result<()> {
		for task in self.tasks.drain() {
			match task {
				Task::ProcessListRefresh => {
					if let Subtab::ProcessList(process_list) = &mut self.subtab {
						process_list.refresh(frontend, data, &self.tasks)?;
					}
				}
				Task::ProcessListFocusClient(client_id) => {
					if let Subtab::ProcessList(process_list) = &mut self.subtab {
						process_list.focus_client(frontend, data, client_id, &self.tasks)?;
					}
				}
				Task::DebugTimingsRefreshSessionList => {
					if let Subtab::DebugTimings(tab) = &mut self.subtab {
						tab.refresh_session_list(&mut frontend.layout, &self.tasks)?;
					}
				}
				Task::DebugTimingsSetSessionId(session_id) => {
					if let Subtab::DebugTimings(tab) = &mut self.subtab {
						tab.set_session_id(&mut frontend.layout, session_id)?;
					}
				}
				Task::GeneralSettingsChromaUpdate => {
					if let Subtab::GeneralSettings(tab) = &mut self.subtab {
						tab.chroma_update(frontend.interface.general_config(data));
						frontend
							.interface
							.config_changed(data, ConfigChangeKind::EnvironmentBlend);
					}
				}
				Task::SetBrightness(brightness) => self.set_brightness(frontend, data, brightness),
				Task::SetRenderScale(percent) => {
					frontend.interface.monado_view_scale_set(data, percent);
					if let Subtab::GeneralSettings(tab) = &mut self.subtab {
						tab.render.last_scale = Some(percent);
					}
				}
				Task::SetFrameDivisor(divisor) => {
					frontend.interface.monado_frame_divisor_set(data, divisor);
					if let Subtab::GeneralSettings(tab) = &mut self.subtab {
						tab.render.last_divisor = Some(divisor);
					}
				}
				Task::SetSupersampleFilter(enabled) => {
					frontend.interface.monado_supersample_filter_set(data, enabled);
					if let Subtab::GeneralSettings(tab) = &mut self.subtab {
						tab.render.last_filter = Some(enabled);
					}
				}
				Task::SetDynamicResolution(settings) => {
					frontend.interface.monado_dynamic_resolution_set(data, settings);
				}
				Task::SetTab(tab) => {
					frontend.layout.remove_children(self.id_content);
					match tab {
						TabNameEnum::ProcessList => {
							self.tasks.push(Task::ProcessListRefresh);
							self.subtab = Subtab::ProcessList(SubtabProcessList::new(self.id_content, frontend)?)
						}
						TabNameEnum::GeneralSettings => {
							self.subtab = Subtab::GeneralSettings(SubtabGeneralSettings::new(
								self.id_content,
								frontend,
								data,
								&self.tasks,
							)?)
						}
						TabNameEnum::DebugTimings => {
							self.subtab = Subtab::DebugTimings(SubtabDebugTimings::new(self.id_content, frontend, &self.tasks)?)
						}
					}
				}
			}
		}

		match &mut self.subtab {
			Subtab::Empty => {}
			Subtab::ProcessList(_) => {
				// every few seconds
				if let Subtab::ProcessList(_) = &self.subtab
					&& self.ticks.is_multiple_of(500)
				{
					self.tasks.push(Task::ProcessListRefresh);
				}
			}
			Subtab::GeneralSettings(tab) => {
				// values can also change from elsewhere (vrctl, the VR Controls panel, monado-ctl), and
				// Monado may settle on a lower render scale than the slider asked for (GPU memory):
				// it reports the requested value while a change is in flight, the applied one after
				if self.ticks.is_multiple_of(60) {
					tab.render.refresh(frontend, data);
				}
			}
			Subtab::DebugTimings(timings) => {
				timings.update(&self.tasks, data, frontend)?;
			}
		}

		self.ticks += 1;

		Ok(())
	}
}

const DOC_PARAMS_MONADO: ParseDocumentParams = ParseDocumentParams::builtin("gui/tab/monado.xml");
const DOC_PARAMS_TAB_PROCESS_LIST: ParseDocumentParams =
	ParseDocumentParams::builtin("gui/tab/monado_tab_process_list.xml");
const DOC_PARAMS_TAB_GENERAL_SETTINGS: ParseDocumentParams =
	ParseDocumentParams::builtin("gui/tab/monado_tab_general_settings.xml");
const DOC_PARAMS_TAB_DEBUG_TIMINGS: ParseDocumentParams =
	ParseDocumentParams::builtin("gui/tab/monado_tab_debug_timings.xml");

fn yesno(n: bool) -> &'static str {
	match n {
		true => "yes",
		false => "no",
	}
}

const SLIDER_MULTIPLIER: f32 = 100.0;

impl SubtabGeneralSettings {
	fn new<T>(
		parent_id: WidgetID,
		frontend: &mut Frontend<T>,
		data: &mut T,
		tasks: &Tasks<Task>,
	) -> anyhow::Result<Self> {
		let state = wgui::parser::parse_from_assets(&DOC_PARAMS_TAB_GENERAL_SETTINGS, &mut frontend.layout, parent_id)?;

		// get brightness
		let slider_brightness = state.fetch_component_as::<ComponentSlider>("slider_brightness")?;
		if let Some(brightness) = frontend.interface.monado_brightness_get(data) {
			slider_brightness.set_value_primary(&mut frontend.layout.common(), brightness * 100.0);

			slider_brightness.on_value_changed({
				let tasks = tasks.clone();
				Box::new(move |_common, e| {
					tasks.push(Task::SetBrightness(e.value / 100.0));
				})
			});
		}

		let config = frontend.interface.general_config(data);

		let cs_keying = state.fetch_component_as::<ComponentColorSelector>("cs_keying")?;
		let slider_keying_despill = state.fetch_component_as::<ComponentSlider>("slider_keying_despill")?;
		let slider_keying_curve = state.fetch_component_as::<ComponentSlider>("slider_keying_curve")?;
		let slider_keying_hue_range = state.fetch_component_as::<ComponentSlider>("slider_keying_hue_range")?;
		let slider_keying_saturation_range =
			state.fetch_component_as::<ComponentSlider>("slider_keying_saturation_range")?;
		let slider_keying_value_range = state.fetch_component_as::<ComponentSlider>("slider_keying_value_range")?;

		{
			let mut common = frontend.layout.common();

			// set initial values
			let (rgb, range_h, range_s, range_v) = config.chroma_key_params.get_rgb_and_hsv_ranges();
			slider_keying_curve.set_value_primary(&mut common, config.chroma_key_params.curve * SLIDER_MULTIPLIER);
			slider_keying_despill.set_value_primary(&mut common, config.chroma_key_params.despill * SLIDER_MULTIPLIER);
			slider_keying_hue_range.set_value_primary(&mut common, range_h * SLIDER_MULTIPLIER);
			slider_keying_saturation_range.set_value_primary(&mut common, range_s * SLIDER_MULTIPLIER);
			slider_keying_value_range.set_value_primary(&mut common, range_v * SLIDER_MULTIPLIER);
			cs_keying.set_color(&mut common, rgb);

			// prepare callbacks
			fn get_slider_callback(tasks: &Tasks<Task>) -> SliderValueChangedCallback {
				Box::new({
					let tasks = tasks.clone();
					move |_, _| {
						tasks.push(Task::GeneralSettingsChromaUpdate);
					}
				})
			}

			fn get_color_selector_callback(tasks: &Tasks<Task>) -> ColorSelectorChangedCallback {
				Box::new({
					let tasks = tasks.clone();
					move |_, _| {
						tasks.push(Task::GeneralSettingsChromaUpdate);
					}
				})
			}
			slider_keying_curve.on_value_changed(get_slider_callback(tasks));
			slider_keying_despill.on_value_changed(get_slider_callback(tasks));
			slider_keying_hue_range.on_value_changed(get_slider_callback(tasks));
			slider_keying_saturation_range.on_value_changed(get_slider_callback(tasks));
			slider_keying_value_range.on_value_changed(get_slider_callback(tasks));
			cs_keying.on_changed(get_color_selector_callback(tasks));
		}

		let render = RenderControls::new(&state, frontend, data, tasks)?;

		Ok(Self {
			_state: state,
			render,
			slider_keying_curve,
			slider_keying_despill,
			slider_keying_hue_range,
			slider_keying_saturation_range,
			slider_keying_value_range,
			cs_keying,
		})
	}

	fn chroma_update(&mut self, config: &mut GeneralConfig) {
		let val_curve = self.slider_keying_curve.get_value_primary();
		let val_despill = self.slider_keying_despill.get_value_primary();
		let val_range_h = self.slider_keying_hue_range.get_value_primary();
		let val_range_s = self.slider_keying_saturation_range.get_value_primary();
		let val_range_v = self.slider_keying_value_range.get_value_primary();
		let val_rgb = self.cs_keying.get_color();

		config.chroma_key_params.despill = val_despill / SLIDER_MULTIPLIER;
		config.chroma_key_params.curve = val_curve / SLIDER_MULTIPLIER;
		config.chroma_key_params.update_hsv_range_from_rgb(
			val_rgb,
			val_range_h / SLIDER_MULTIPLIER,
			val_range_s / SLIDER_MULTIPLIER,
			val_range_v / SLIDER_MULTIPLIER,
		);
	}
}

fn mount_sessions_list(
	state: &mut ParserState,
	layout: &mut Layout,
	tasks: &Tasks<Task>,
	id_parent: WidgetID,
	sessions: &SessionsMap,
) -> anyhow::Result<DebugSessionList> {
	let mut buttons = Vec::new();
	layout.remove_children(id_parent);

	for (session_id, session) in sessions {
		let mut params = TemplateParams::new();

		params.insert(
			"text",
			format!(
				"{} (ID {})",
				session.resolved_name.as_ref().map_or("Unknown", |s| s.as_str()),
				session_id,
			),
		);

		let data = state.realize_template(
			&DOC_PARAMS_TAB_DEBUG_TIMINGS,
			"SessionButton",
			layout,
			id_parent,
			params,
		)?;

		let button = data.fetch_component_as::<ComponentButton>("button")?;

		button.on_click({
			let tasks = tasks.clone();
			let session_id = *session_id;
			Rc::new(move |_, _| {
				tasks.push(Task::DebugTimingsSetSessionId(session_id));
				Ok(())
			})
		});

		buttons.push(button);
	}

	Ok(DebugSessionList { buttons })
}

fn mount_graph(
	state: &mut ParserState,
	layout: &mut Layout,
	id_parent: WidgetID,
	name: &'static str,
	limits: (f32, f32),
) -> anyhow::Result<DebugGraph> {
	let mut params = TemplateParams::new();
	params.insert("name", name);
	params.insert("limit_min", limits.0.to_string());
	params.insert("limit_max", limits.1.to_string());

	let data = state.realize_template(&DOC_PARAMS_TAB_DEBUG_TIMINGS, "DebugGraph", layout, id_parent, params)?;

	let graph = data.fetch_component_as::<ComponentBarGraph>("graph")?;
	Ok(DebugGraph { graph })
}

fn ns_to_ms(ns: i64) -> f32 {
	(ns / 1000) as f32 / 1000.0
}

impl SubtabDebugTimings {
	fn new<T>(parent_id: WidgetID, frontend: &mut Frontend<T>, tasks: &Tasks<Task>) -> anyhow::Result<Self> {
		let mut state = wgui::parser::parse_from_assets(&DOC_PARAMS_TAB_DEBUG_TIMINGS, &mut frontend.layout, parent_id)?;

		let id_timings_parent = state.get_widget_id("timings_parent")?;
		let id_sessions_list_parent = state.get_widget_id("session_list_parent")?;

		let sessions = Default::default();

		let session_list = mount_sessions_list(
			&mut state,
			&mut frontend.layout,
			tasks,
			id_sessions_list_parent,
			&sessions,
		)?;

		Ok(Self {
			state,
			graphs: None,
			session_list,
			id_sessions_list_parent,
			id_timings_parent,
			sessions,
			selected_session_id: None,
		})
	}

	fn set_session_id(&mut self, layout: &mut Layout, session_id: i64) -> anyhow::Result<()> {
		layout.remove_children(self.id_timings_parent);

		let mut graph = |name: &'static str, limits: (f32, f32)| -> anyhow::Result<DebugGraph> {
			mount_graph(&mut self.state, layout, self.id_timings_parent, name, limits)
		};

		// populate graphs
		self.graphs = Some(Graphs {
			predicted_display_time: graph("Predicted display time", (0.0, 30.0))?,
			predicted_frame_time: graph("Predicted frame time", (0.0, 30.0))?,
			predicted_wake_up_time: graph("Predicted wake-up time", (0.0, 30.0))?,
			predicted_gpu_done_time: graph("Predicted GPU done time", (0.0, 30.0))?,
			predicted_display_period: graph("Predicted display period", (0.0, 30.0))?,
			display_time: graph("Display time", (0.0, 30.0))?,
			when_predicted: graph("When predicted", (0.0, 30.0))?,
			when_wait_woke: graph("When wait woke", (0.0, 30.0))?,
			when_begin: graph("When begin", (0.0, 30.0))?,
			when_delivered: graph("When delivered", (0.0, 30.0))?,
			when_gpu_done: graph("When GPU done", (0.0, 30.0))?,
		});

		self.selected_session_id = Some(session_id);

		Ok(())
	}

	fn refresh_session_list(&mut self, layout: &mut Layout, tasks: &Tasks<Task>) -> anyhow::Result<()> {
		self.session_list = mount_sessions_list(
			&mut self.state,
			layout,
			tasks,
			self.id_sessions_list_parent,
			&self.sessions,
		)?;
		Ok(())
	}

	fn update<T>(&mut self, tasks: &Tasks<Task>, data: &mut T, frontend: &mut Frontend<T>) -> anyhow::Result<()> {
		if !frontend.interface.monado_metrics_set_enabled(data, true) {
			return Ok(());
		}

		let frames = frontend.interface.monado_metrics_dump_session_frames(data);
		if frames.is_empty() {
			return Ok(());
		}

		let col_green = Color::new(0.0, 1.0, 0.0, 1.0);

		for frame in frames {
			//log::info!("{:?}", frame);

			match self.sessions.get_mut(&frame.session_id) {
				Some(session) => {
					if let Some(graphs) = &mut self.graphs
						&& let Some(selected_session_id) = self.selected_session_id
						&& selected_session_id == frame.session_id
					{
						let predicted_display_time = ns_to_ms(session.last_frame.predicted_display_time_ns as i64);
						let predicted_frame_time = ns_to_ms(frame.predicted_frame_time_ns as i64);
						let predicted_wake_up_time =
							ns_to_ms(frame.predicted_wake_up_time_ns as i64 - session.last_frame.predicted_wake_up_time_ns as i64);
						let predicted_gpu_done_time =
							ns_to_ms(frame.predicted_gpu_done_time_ns as i64 - session.last_frame.predicted_gpu_done_time_ns as i64);
						let predicted_display_period = ns_to_ms(session.last_frame.predicted_display_period_ns as i64); // 6.944 ms for 144Hz
						let display_time = ns_to_ms(frame.display_time_ns as i64 - session.last_frame.display_time_ns as i64);
						let when_predicted = ns_to_ms(frame.when_predicted_ns as i64 - session.last_frame.when_predicted_ns as i64);
						let when_wait_woke = ns_to_ms(frame.when_wait_woke_ns as i64 - session.last_frame.when_wait_woke_ns as i64);
						let when_begin = ns_to_ms(frame.when_begin_ns as i64 - session.last_frame.when_begin_ns as i64);
						let when_delivered = ns_to_ms(frame.when_delivered_ns as i64 - session.last_frame.when_delivered_ns as i64);
						let when_gpu_done = ns_to_ms(frame.when_gpu_done_ns as i64 - session.last_frame.when_gpu_done_ns as i64);

						graphs.predicted_display_time.graph.push_value(ValueCell {
							value: predicted_display_time,
							color: col_green,
						});

						graphs.predicted_frame_time.graph.push_value(ValueCell {
							value: predicted_frame_time,
							color: col_green,
						});

						graphs.predicted_wake_up_time.graph.push_value(ValueCell {
							value: predicted_wake_up_time,
							color: col_green,
						});

						graphs.predicted_gpu_done_time.graph.push_value(ValueCell {
							value: predicted_gpu_done_time,
							color: col_green,
						});

						graphs.predicted_display_period.graph.push_value(ValueCell {
							value: predicted_display_period,
							color: col_green,
						});

						graphs.display_time.graph.push_value(ValueCell {
							value: display_time,
							color: col_green,
						});

						graphs.when_predicted.graph.push_value(ValueCell {
							value: when_predicted,
							color: col_green,
						});

						graphs.when_wait_woke.graph.push_value(ValueCell {
							value: when_wait_woke,
							color: col_green,
						});

						graphs.when_begin.graph.push_value(ValueCell {
							value: when_begin,
							color: col_green,
						});

						graphs.when_delivered.graph.push_value(ValueCell {
							value: when_delivered,
							color: col_green,
						});

						graphs.when_gpu_done.graph.push_value(ValueCell {
							value: when_gpu_done,
							color: col_green,
						});
					}

					session.last_frame = frame;
				}
				None => {
					self.sessions.insert(
						frame.session_id,
						TimingsSession {
							last_frame: frame,
							resolved_name: None, /* TODO! find client ID from session ID */
						},
					);
					tasks.push(Task::DebugTimingsRefreshSessionList);
				}
			}
		}

		frontend.layout.mark_redraw();

		Ok(())
	}
}

impl SubtabProcessList {
	fn new<T>(parent_id: WidgetID, frontend: &mut Frontend<T>) -> anyhow::Result<Self> {
		let state = wgui::parser::parse_from_assets(&DOC_PARAMS_TAB_PROCESS_LIST, &mut frontend.layout, parent_id)?;
		let id_list_parent = state.get_widget_id("list_parent")?;

		Ok(Self {
			state,
			id_list_parent,
			cells: Vec::new(),
		})
	}

	fn mount_client(
		&mut self,
		layout: &mut Layout,
		client: &dash_interface::MonadoClient,
		tasks: &Tasks<Task>,
	) -> anyhow::Result<()> {
		let mut par = TemplateParams::new();
		par.insert("checked", if client.is_primary { "1" } else { "0" });
		par.insert("name", format!("{} (Client ID: {})", client.name, client.id));
		par.insert("flag_active", yesno(client.is_active));
		par.insert("flag_focused", yesno(client.is_focused));
		par.insert("flag_io_active", yesno(client.is_io_active));
		par.insert("flag_overlay", yesno(client.is_overlay));
		par.insert("flag_primary", yesno(client.is_primary));
		par.insert("flag_visible", yesno(client.is_visible));

		let state_cell =
			self
				.state
				.realize_template(&DOC_PARAMS_TAB_PROCESS_LIST, "Cell", layout, self.id_list_parent, par)?;

		let checkbox = state_cell.fetch_component_as::<ComponentCheckbox>("checkbox")?;
		checkbox.on_toggle({
			let tasks = tasks.clone();
			let client_id = client.id;
			Box::new(move |_common, e| {
				if e.checked {
					tasks.push(Task::ProcessListFocusClient(client_id));
				}
				Ok(())
			})
		});

		self.cells.push(state_cell);

		Ok(())
	}

	fn focus_client<T>(
		&mut self,
		frontend: &mut Frontend<T>,
		data: &mut T,
		client_id: i64,
		tasks: &Tasks<Task>,
	) -> anyhow::Result<()> {
		frontend.interface.monado_client_focus(data, client_id)?;
		tasks.push(Task::ProcessListRefresh);
		Ok(())
	}

	fn refresh<T>(&mut self, frontend: &mut Frontend<T>, data: &mut T, tasks: &Tasks<Task>) -> anyhow::Result<()> {
		log::debug!("refreshing monado client list");

		let clients = frontend.interface.monado_client_list(data, true)?;

		frontend.layout.remove_children(self.id_list_parent);
		self.cells.clear();

		for client in clients {
			self.mount_client(&mut frontend.layout, &client, tasks)?;
		}

		Ok(())
	}
}

impl<T> TabMonado<T> {
	pub fn new(frontend: &mut Frontend<T>, parent_id: WidgetID) -> anyhow::Result<Self> {
		let state = wgui::parser::parse_from_assets(&DOC_PARAMS_MONADO, &mut frontend.layout, parent_id)?;
		let id_content = state.get_widget_id("content")?;
		let tabs = state.fetch_component_as::<ComponentTabs>("tabs")?;

		let tasks = Tasks::<Task>::new();

		tabs.on_select({
			let tasks = tasks.clone();
			Rc::new(move |_common, evt| {
				if let Some(tab) = TabNameEnum::from_string(&evt.name) {
					tasks.push(Task::SetTab(tab));
				}
				Ok(())
			})
		});

		tasks.push(Task::SetTab(TabNameEnum::ProcessList));

		Ok(Self {
			_state: state,
			marker: PhantomData,
			tasks,
			id_content,
			ticks: 0,
			subtab: Subtab::Empty,
		})
	}

	fn set_brightness(&mut self, frontend: &mut Frontend<T>, data: &mut T, brightness: f32) {
		frontend.interface.monado_brightness_set(data, brightness);
	}
}

/// Render resolution and frame rate limit of the local Monado dev build (libmonado API 1.12).
/// With dynamic resolution on, the render scale slider follows the scale Monado picked.
struct RenderControls {
	slider_scale: Option<Rc<ComponentSlider>>,
	slider_divisor: Option<Rc<ComponentSlider>>,
	/// Monado's supersample filter on or off (libmonado API 1.14).
	checkbox_filter: Option<Rc<ComponentCheckbox>>,
	/// Last value set from here or seen from Monado; the slider is only moved when Monado differs.
	last_scale: Option<f32>,
	last_divisor: Option<u32>,
	last_filter: Option<bool>,
	/// Label next to the render scale slider: the per-eye resolution Monado applied.
	id_label_res: Option<WidgetID>,
	last_size: Option<[u32; 2]>,
	/// Set while moving a slider from code, so the change callback doesn't echo it back.
	suppress: Rc<Cell<bool>>,
	dynres: Option<DynresControls>,
}

/// Monado's dynamic resolution (libmonado API 1.15): the switch, its settings and what it is doing.
/// Monado keeps the settings; the controls show them and follow changes made elsewhere.
struct DynresControls {
	checkbox: Rc<ComponentCheckbox>,
	slider_target_fps: Rc<ComponentSlider>,
	slider_min_scale: Rc<ComponentSlider>,
	slider_max_scale: Rc<ComponentSlider>,
	slider_lower_after: Rc<ComponentSlider>,
	slider_raise_after: Rc<ComponentSlider>,
	slider_gpu_target: Rc<ComponentSlider>,
	/// What the controls show: last set from here or seen from Monado.
	shown: Rc<Cell<MonadoDynamicResolution>>,
	id_label_state: Option<WidgetID>,
	last_state_text: String,
}

impl DynresControls {
	fn new<T>(
		state: &ParserState,
		frontend: &mut Frontend<T>,
		tasks: &Tasks<Task>,
		suppress: &Rc<Cell<bool>>,
		settings: MonadoDynamicResolution,
	) -> anyhow::Result<Self> {
		let shown = Rc::new(Cell::new(settings));

		let checkbox = state.fetch_component_as::<ComponentCheckbox>("checkbox_dynamic_resolution")?;
		checkbox.on_toggle({
			let tasks = tasks.clone();
			let shown = shown.clone();
			Box::new(move |_common, e| {
				let mut settings = shown.get();
				settings.enabled = e.checked;
				shown.set(settings);
				tasks.push(Task::SetDynamicResolution(settings));
				Ok(())
			})
		});

		// a slider that changes one of the settings and sends all of them
		let slider = |id: &str, apply: fn(&mut MonadoDynamicResolution, f32)| -> anyhow::Result<Rc<ComponentSlider>> {
			let slider = state.fetch_component_as::<ComponentSlider>(id)?;
			slider.on_value_changed({
				let tasks = tasks.clone();
				let shown = shown.clone();
				let suppress = suppress.clone();
				Box::new(move |_common, e| {
					if suppress.get() {
						return;
					}
					let mut settings = shown.get();
					apply(&mut settings, e.value.round());
					shown.set(settings);
					tasks.push(Task::SetDynamicResolution(settings));
				})
			});
			Ok(slider)
		};

		let this = Self {
			checkbox,
			slider_target_fps: slider("slider_dynres_target_fps", |s, v| s.target_fps = v)?,
			slider_min_scale: slider("slider_dynres_min_scale", |s, v| s.min_percent = v)?,
			slider_max_scale: slider("slider_dynres_max_scale", |s, v| s.max_percent = v)?,
			slider_lower_after: slider("slider_dynres_lower_after", |s, v| s.lower_after_s = v)?,
			slider_raise_after: slider("slider_dynres_raise_after", |s, v| s.raise_after_s = v)?,
			slider_gpu_target: slider("slider_dynres_gpu_target", |s, v| s.gpu_target_percent = v)?,
			shown,
			id_label_state: state.get_widget_id("label_dynres_state").ok(),
			last_state_text: String::new(),
		};
		this.show(frontend, suppress, settings);
		Ok(this)
	}

	/// Put the controls where the settings are, without sending anything.
	fn show<T>(&self, frontend: &mut Frontend<T>, suppress: &Rc<Cell<bool>>, settings: MonadoDynamicResolution) {
		self.shown.set(settings);
		let mut common = frontend.layout.common();
		// Setting it from code does not call the toggle callback.
		self.checkbox.set_checked(&mut common, settings.enabled);
		suppress.set(true);
		for (slider, value) in [
			(&self.slider_target_fps, settings.target_fps),
			(&self.slider_min_scale, settings.min_percent),
			(&self.slider_max_scale, settings.max_percent),
			(&self.slider_lower_after, settings.lower_after_s),
			(&self.slider_raise_after, settings.raise_after_s),
			(&self.slider_gpu_target, settings.gpu_target_percent),
		] {
			slider.set_value_primary(&mut common, value);
		}
		suppress.set(false);
	}

	/// Pick up settings changed elsewhere (monado-ctl), or brought into range by Monado, and what
	/// dynamic resolution is doing.
	fn refresh<T>(&mut self, frontend: &mut Frontend<T>, data: &mut T, suppress: &Rc<Cell<bool>>) {
		if let Some(settings) = frontend.interface.monado_dynamic_resolution_get(data)
			&& settings != self.shown.get()
		{
			self.show(frontend, suppress, settings);
		}

		let Some(id) = self.id_label_state else {
			return;
		};
		let text = frontend
			.interface
			.monado_dynamic_resolution_state(data)
			.map_or_else(String::new, |state| dynres_state_text(&state));
		if text == self.last_state_text {
			return;
		}
		let mut common = frontend.layout.common();
		if let Ok(mut label) = common.state.widgets.cast_as::<WidgetLabel>(id) {
			label.set_text(&mut common, Translation::from_raw_text(text.as_str()));
		}
		self.last_state_text = text;
	}
}

/// What Monado's dynamic resolution is doing, for the label next to its checkbox.
fn dynres_state_text(state: &MonadoDynamicResolutionState) -> String {
	let what = match state.state {
		0 => return String::new(),
		1 => return "Suspended by another program".into(),
		2 => return "No app is rendering".into(),
		3 => return "Settling after a change".into(),
		4 => "Steady",
		5 => "GPU bound",
		6 => "Below target, not GPU bound",
		7 => "GPU has room",
		8 => return "Does nothing: the GPU's load can not be read".into(),
		_ => return String::new(),
	};
	format!("{what}: {:.0} fps, GPU {:.0}% busy", state.fps, state.gpu_load_percent)
}

impl RenderControls {
	fn new<T>(
		state: &ParserState,
		frontend: &mut Frontend<T>,
		data: &mut T,
		tasks: &Tasks<Task>,
	) -> anyhow::Result<Self> {
		let suppress = Rc::new(Cell::new(false));
		let scale = frontend.interface.monado_view_scale_get(data);
		let divisor = frontend.interface.monado_frame_divisor_get(data);

		let slider_scale = match scale {
			Some(percent) => {
				let slider = state.fetch_component_as::<ComponentSlider>("slider_render_scale")?;
				slider.set_value_primary(&mut frontend.layout.common(), percent);
				slider.on_value_changed({
					let tasks = tasks.clone();
					let suppress = suppress.clone();
					Box::new(move |_common, e| {
						if !suppress.get() {
							tasks.push(Task::SetRenderScale(e.value));
						}
					})
				});
				Some(slider)
			}
			None => {
				let row = state.get_widget_id("render_scale_row")?;
				frontend.layout.tasks.push(LayoutTask::SetWidgetVisible(row, false));
				None
			}
		};

		let slider_divisor = match divisor {
			Some(divisor) => {
				let slider = state.fetch_component_as::<ComponentSlider>("slider_frame_divisor")?;
				slider.set_value_primary(&mut frontend.layout.common(), divisor as f32);
				slider.on_value_changed({
					let tasks = tasks.clone();
					let suppress = suppress.clone();
					Box::new(move |_common, e| {
						if !suppress.get() {
							tasks.push(Task::SetFrameDivisor(e.value.round().clamp(1.0, 4.0) as u32));
						}
					})
				});
				Some(slider)
			}
			None => {
				let row = state.get_widget_id("frame_divisor_row")?;
				frontend.layout.tasks.push(LayoutTask::SetWidgetVisible(row, false));
				None
			}
		};

		let filter = frontend.interface.monado_supersample_filter_get(data);
		let checkbox_filter = match filter {
			Some(enabled) => {
				let checkbox = state.fetch_component_as::<ComponentCheckbox>("checkbox_supersample_filter")?;
				checkbox.set_checked(&mut frontend.layout.common(), enabled);
				checkbox.on_toggle({
					let tasks = tasks.clone();
					Box::new(move |_common, e| {
						tasks.push(Task::SetSupersampleFilter(e.checked));
						Ok(())
					})
				});
				Some(checkbox)
			}
			None => {
				let row = state.get_widget_id("supersample_filter_row")?;
				frontend.layout.tasks.push(LayoutTask::SetWidgetVisible(row, false));
				None
			}
		};

		let id_label_res = match slider_scale {
			Some(_) => state.get_widget_id("label_render_res").ok(),
			None => None,
		};

		let dynres = match frontend.interface.monado_dynamic_resolution_get(data) {
			Some(settings) => Some(DynresControls::new(state, frontend, tasks, &suppress, settings)?),
			None => {
				let row = state.get_widget_id("dynamic_resolution_row")?;
				frontend.layout.tasks.push(LayoutTask::SetWidgetVisible(row, false));
				None
			}
		};

		let mut this = Self {
			slider_scale,
			slider_divisor,
			checkbox_filter,
			last_scale: scale,
			last_divisor: divisor,
			last_filter: filter,
			id_label_res,
			last_size: None,
			suppress,
			dynres,
		};
		this.refresh_size_label(frontend, data);
		if let Some(dynres) = &mut this.dynres {
			dynres.refresh(frontend, data, &this.suppress);
		}
		Ok(this)
	}

	/// Show the per-eye resolution apps currently render at next to the render scale slider.
	fn refresh_size_label<T>(&mut self, frontend: &mut Frontend<T>, data: &mut T) {
		let Some(id) = self.id_label_res else {
			return;
		};
		let size = frontend.interface.monado_view_size_get(data);
		if size == self.last_size {
			return;
		}
		self.last_size = size;
		let text = size.map_or_else(String::new, |[w, h]| format!("{w} x {h}"));
		let mut common = frontend.layout.common();
		if let Ok(mut label) = common.state.widgets.cast_as::<WidgetLabel>(id) {
			label.set_text(&mut common, Translation::from_raw_text(text));
		}
	}

	/// Pick up changes made outside the dashboard, and a render scale Monado lowered after a set.
	fn refresh<T>(&mut self, frontend: &mut Frontend<T>, data: &mut T) {
		if let Some(slider) = &self.slider_scale
			&& let Some(percent) = frontend.interface.monado_view_scale_get(data)
			&& self.last_scale.is_none_or(|last| (last - percent).abs() > 0.01)
		{
			self.last_scale = Some(percent);
			self.suppress.set(true);
			slider.set_value_primary(&mut frontend.layout.common(), percent);
			self.suppress.set(false);
		}
		if let Some(slider) = &self.slider_divisor
			&& let Some(divisor) = frontend.interface.monado_frame_divisor_get(data)
			&& self.last_divisor != Some(divisor)
		{
			self.last_divisor = Some(divisor);
			self.suppress.set(true);
			slider.set_value_primary(&mut frontend.layout.common(), divisor as f32);
			self.suppress.set(false);
		}
		// Setting it from code does not call the toggle callback.
		if let Some(checkbox) = &self.checkbox_filter
			&& let Some(enabled) = frontend.interface.monado_supersample_filter_get(data)
			&& self.last_filter != Some(enabled)
		{
			self.last_filter = Some(enabled);
			checkbox.set_checked(&mut frontend.layout.common(), enabled);
		}
		self.refresh_size_label(frontend, data);
		if let Some(dynres) = &mut self.dynres {
			dynres.refresh(frontend, data, &self.suppress);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::frontend::InitParams;
	use wgui::{
		gfx::{WGfx, WGfxCreateInfo},
		i18n::Locale,
		theme::WguiTheme,
	};
	use wlx_common::{dash_interface_emulated::DashInterfaceEmulated, locale::WayVRLangProvider};

	/// The dynamic resolution controls of the general settings: built from the layout, they show
	/// Monado's settings, send what is changed here and follow what is changed elsewhere.
	#[test]
	fn dynamic_resolution_controls_show_set_and_follow() -> anyhow::Result<()> {
		let gfx = match WGfx::new(&WGfxCreateInfo::default()) {
			Ok(gfx) => gfx,
			Err(e) => {
				eprintln!("skipped, no Vulkan device for the emulated dashboard interface: {e:?}");
				return Ok(());
			}
		};
		let lang_provider = WayVRLangProvider::default();
		let locale = Locale::from_env(&lang_provider);
		let mut frontend = Frontend::<()>::new(InitParams {
			interface: Box::new(DashInterfaceEmulated::new(gfx, &locale)),
			show_welcome: false,
			has_monado: true,
			lang_provider: &lang_provider,
			theme: Rc::new(WguiTheme::default()),
			color_palette: "Default",
			executor: wlx_common::async_executor::create_local(),
		})?;
		let data = &mut ();

		let parent = frontend.layout.content_root_widget;
		let mut tab = TabMonado::<()>::new(&mut frontend, parent)?;
		tab.tasks.push(Task::SetTab(TabNameEnum::GeneralSettings));
		tab.update(&mut frontend, 0, data)?;

		type Controls = (
			Rc<ComponentCheckbox>,
			Rc<ComponentSlider>,
			Rc<ComponentSlider>,
			Rc<ComponentSlider>,
		);
		let controls = |tab: &TabMonado<()>| -> Controls {
			let Subtab::GeneralSettings(settings) = &tab.subtab else {
				panic!("the general settings were not made");
			};
			let dynres = settings.render.dynres.as_ref().expect("no dynamic resolution controls");
			(
				dynres.checkbox.clone(),
				dynres.slider_target_fps.clone(),
				dynres.slider_min_scale.clone(),
				dynres.slider_gpu_target.clone(),
			)
		};
		let (checkbox, slider_target_fps, slider_min_scale, slider_gpu_target) = controls(&tab);

		// they show what Monado has
		let at_start = frontend.interface.monado_dynamic_resolution_get(data).unwrap();
		assert!(!at_start.enabled);
		assert!(!checkbox.get_checked());
		assert_eq!(slider_target_fps.get_value_primary(), at_start.target_fps);
		assert_eq!(slider_min_scale.get_value_primary(), at_start.min_percent);
		assert_eq!(slider_gpu_target.get_value_primary(), at_start.gpu_target_percent);

		// a slider moved here sets that one value in Monado and leaves the others
		slider_target_fps.set_value_primary(&mut frontend.layout.common(), 60.0);
		tab.update(&mut frontend, 0, data)?;
		let set = frontend.interface.monado_dynamic_resolution_get(data).unwrap();
		assert_eq!(set.target_fps, 60.0);
		assert_eq!(
			MonadoDynamicResolution {
				target_fps: at_start.target_fps,
				..set
			},
			at_start
		);

		// a change made elsewhere moves the controls, and is not sent back as a change of ours
		let elsewhere = MonadoDynamicResolution {
			enabled: true,
			target_fps: 72.0,
			min_percent: 80.0,
			gpu_target_percent: 95.0,
			..set
		};
		frontend.interface.monado_dynamic_resolution_set(data, elsewhere);
		for _ in 0..61 {
			tab.update(&mut frontend, 0, data)?;
		}
		assert!(checkbox.get_checked());
		assert_eq!(slider_target_fps.get_value_primary(), 72.0);
		assert_eq!(slider_min_scale.get_value_primary(), 80.0);
		assert_eq!(slider_gpu_target.get_value_primary(), 95.0);
		assert_eq!(
			frontend.interface.monado_dynamic_resolution_get(data).unwrap(),
			elsewhere
		);

		// and what dynamic resolution is doing is said next to the checkbox
		let Subtab::GeneralSettings(settings) = &tab.subtab else {
			unreachable!();
		};
		let text = &settings.render.dynres.as_ref().unwrap().last_state_text;
		assert!(text.starts_with("GPU bound"), "state text: {text:?}");

		Ok(())
	}
}
