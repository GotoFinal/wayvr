use std::sync::Arc;
use wayvr_ipc::{
	packet_client::WvrProcessLaunchParams,
	packet_server::{WvrProcess, WvrProcessHandle, WvrWindow, WvrWindowHandle},
};

use crate::{DesktopBackend, XrBackend, config::GeneralConfig, desktop_finder::DesktopFinder};

#[derive(Clone)]
pub struct MonadoClient {
	pub id: i64,
	pub name: String,
	pub is_primary: bool,
	pub is_active: bool,
	pub is_visible: bool,
	pub is_focused: bool,
	pub is_overlay: bool,
	pub is_io_active: bool,
}

// see `wayvr/src/subsystem/monado_metrics/proto.rs` for documentation
#[derive(Debug)]
pub struct MonadoDumpSessionFrame {
	pub session_id: i64,
	pub frame_id: i64,
	pub predicted_frame_time_ns: u64,
	pub predicted_wake_up_time_ns: u64,
	pub predicted_gpu_done_time_ns: u64,
	pub predicted_display_time_ns: u64,
	pub predicted_display_period_ns: u64,
	pub display_time_ns: u64,
	pub when_predicted_ns: u64,
	pub when_wait_woke_ns: u64,
	pub when_begin_ns: u64,
	pub when_delivered_ns: u64,
	pub when_gpu_done_ns: u64,
	pub discarded: bool,
}

#[derive(Clone, Copy)]
pub enum DashPlayspaceTask {
	FixFloor,
	Recenter,
	Reset,
	SaveCenter,
	ResetCenter,
}

#[derive(Clone, Copy)]
pub enum DashBackendTask {
	ShowBindingsUI,
}

#[derive(Clone, Copy)]
pub struct InterfaceFeats {
	pub xr_backend: XrBackend,
	pub desktop_backend: DesktopBackend,
	pub monado: bool,
	pub passthru: bool,
	pub whisper: bool,
}

impl InterfaceFeats {
	pub fn default_for_backend(xr_backend: XrBackend) -> Self {
		Self {
			xr_backend,
			desktop_backend: DesktopBackend::Headless,
			monado: false,
			passthru: false,
			whisper: false,
		}
	}
}

#[derive(Clone, Copy, Default)]
pub struct HmdStats {
	pub rotations_rad: f32, // total raw in radians
	pub session_time_ms: u64,
	pub ipd: f32,
}

/// The settings of Monado's dynamic resolution: Monado changes the render scale by itself to keep
/// a frame rate (local Monado dev build, libmonado API 1.15).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonadoDynamicResolution {
	pub enabled: bool,
	/// The frame rate to keep.
	pub target_fps: f32,
	/// Lowest and highest render scale in percent of the pixel count.
	pub min_percent: f32,
	pub max_percent: f32,
	/// Seconds the frame rate has to be too low before the scale is lowered.
	pub lower_after_s: f32,
	/// Seconds the GPU has to have room before the scale is raised.
	pub raise_after_s: f32,
	/// How busy the scale may make the GPU, in percent of the time (50 to 100).
	pub gpu_target_percent: f32,
}

/// What Monado's dynamic resolution is doing right now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonadoDynamicResolutionState {
	/// Another program told it to leave the render scale alone for now.
	pub suspended: bool,
	/// 0 off, 1 suspended, 2 no app renders, 3 settling after a change, 4 steady, 5 GPU bound,
	/// 6 below the target but not GPU bound, 7 the GPU has room, 8 the GPU's load can not be read.
	pub state: u32,
	/// Frame rate of the main app, zero if none renders.
	pub fps: f32,
	/// Share of the time the GPU is busy, in percent, as its driver tells it.
	pub gpu_load_percent: f32,
}

pub trait DashInterface<T> {
	fn window_list(&mut self, data: &mut T) -> anyhow::Result<Vec<WvrWindow>>;
	fn window_set_visible(&mut self, data: &mut T, handle: WvrWindowHandle, visible: bool) -> anyhow::Result<()>;
	fn window_request_close(&mut self, data: &mut T, handle: WvrWindowHandle) -> anyhow::Result<()>;
	fn process_get(&mut self, data: &mut T, handle: WvrProcessHandle) -> Option<WvrProcess>;
	fn process_launch(
		&mut self,
		data: &mut T,
		auto_start: bool,
		params: WvrProcessLaunchParams,
	) -> anyhow::Result<WvrProcessHandle>;
	fn process_list(&mut self, data: &mut T) -> anyhow::Result<Vec<WvrProcess>>;
	fn process_terminate(&mut self, data: &mut T, handle: WvrProcessHandle) -> anyhow::Result<()>;
	fn monado_client_list(&mut self, data: &mut T, filtered: bool) -> anyhow::Result<Vec<MonadoClient>>;
	fn monado_client_focus(&mut self, data: &mut T, client_id: i64) -> anyhow::Result<()>;
	fn monado_brightness_get(&mut self, data: &mut T) -> Option<f32>;
	fn monado_brightness_set(&mut self, data: &mut T, brightness: f32) -> Option<()>;
	/// Default client render scale in percent of the recommended pixel count, 10..500 (local
	/// Monado dev build). None if unsupported.
	fn monado_view_scale_get(&mut self, data: &mut T) -> Option<f32>;
	fn monado_view_scale_set(&mut self, data: &mut T, percent: f32) -> Option<()>;
	/// Size in pixels of one eye view apps currently render at. None if unknown.
	fn monado_view_size_get(&mut self, data: &mut T) -> Option<[u32; 2]>;
	/// Default client frame divisor, 1 = full frame rate, 2 = half... None if unsupported.
	fn monado_frame_divisor_get(&mut self, data: &mut T) -> Option<u32>;
	fn monado_frame_divisor_set(&mut self, data: &mut T, divisor: u32) -> Option<()>;
	/// Monado's supersample filter (local Monado dev build). None if unsupported.
	fn monado_supersample_filter_get(&mut self, data: &mut T) -> Option<bool>;
	fn monado_supersample_filter_set(&mut self, data: &mut T, enabled: bool) -> Option<()>;
	/// Monado's dynamic resolution (local Monado dev build). None if unsupported.
	fn monado_dynamic_resolution_get(&mut self, data: &mut T) -> Option<MonadoDynamicResolution>;
	fn monado_dynamic_resolution_set(&mut self, data: &mut T, settings: MonadoDynamicResolution) -> Option<()>;
	fn monado_dynamic_resolution_state(&mut self, data: &mut T) -> Option<MonadoDynamicResolutionState>;
	fn monado_metrics_set_enabled(&mut self, data: &mut T, enabled: bool) -> bool;
	fn monado_metrics_dump_session_frames(&mut self, data: &mut T) -> Vec<MonadoDumpSessionFrame>;
	fn playspace_task(&mut self, data: &mut T, task: DashPlayspaceTask) -> anyhow::Result<()>;
	fn backend_task(&mut self, data: &mut T, task: DashBackendTask) -> anyhow::Result<()>;
	fn desktop_finder<'a>(&'a mut self, data: &'a mut T) -> &'a mut DesktopFinder;
	fn general_config<'a>(&'a mut self, data: &'a mut T) -> &'a mut GeneralConfig;
	fn config_changed(&mut self, data: &mut T, kind: ConfigChangeKind);
	fn restart(&mut self, data: &mut T);
	fn close(&mut self, data: &mut T);
	fn toggle_dashboard(&mut self, data: &mut T);
	fn get_feats(&mut self, data: &mut T) -> InterfaceFeats;
	fn hmd_stats(&mut self, data: &mut T) -> HmdStats;
	fn enumerate_vulkan_devices(&mut self, data: &mut T) -> anyhow::Result<Vec<String>>;
	fn get_version_string(&self, data: &mut T) -> String;
}

#[derive(Default, Clone)]
pub enum ConfigChangeKind {
	OverlayConfig,
	EnvironmentBlend,
	WguiColorPaletteChange,
	WvrServerConfig,
	KeyboardModel,
	KeyboardLayouts,
	WatchContents,
	/// Custom panel was added/removed
	CustomPanel(Arc<str>),
	/// Marks the config for saving but doesn't notify any components
	#[default]
	Other,
}

pub type BoxDashInterface<T> = Box<dyn DashInterface<T>>;
