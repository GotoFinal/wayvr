mod space;
mod sys;

pub use semver::Version;
pub use space::*;
pub use sys::BlockFlags;
pub use sys::ClientState;
use sys::MndColorHsv;
pub use sys::MndProperty;
pub use sys::MndResult;

use dlopen2::wrapper::Container;
use flagset::FlagSet;
use serde::Deserialize;
use std::env;
use std::ffi::*;
use std::fmt::Debug;
use std::fs;
use std::ops::Range;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::path::PathBuf;
use std::ptr;
use std::sync::LazyLock;
use std::vec;
use sys::MndRootPtr;
use sys::MonadoApi;

pub static CRATE_VERSION: LazyLock<Version> =
	LazyLock::new(|| Version::parse(env!("CARGO_PKG_VERSION")).unwrap());

fn get_api_version(api: &Container<MonadoApi>) -> Version {
	let mut major = 0;
	let mut minor = 0;
	let mut patch = 0;
	unsafe { api.mnd_api_get_version(&mut major, &mut minor, &mut patch) };

	Version::new(major as u64, minor as u64, patch as u64)
}

#[derive(Debug, Clone, Deserialize)]
struct RuntimeJSON {
	runtime: RuntimeInfo,
}
#[derive(Debug, Clone, Deserialize)]
struct RuntimeInfo {
	#[serde(rename = "library_path")]
	_library_path: PathBuf,
	#[serde(rename = "MND_libmonado_path")]
	libmonado_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy)]
pub struct BatteryStatus {
	pub present: bool,
	pub charging: bool,
	pub charge: f32,
}

#[derive(Debug, Clone, Copy)]
pub enum DeviceRole {
	Head,
	Eyes,
	Left,
	Right,
	Gamepad,
	HandTrackingLeft,
	HandTrackingRight,
}

impl From<DeviceRole> for &'static str {
	fn from(value: DeviceRole) -> Self {
		match value {
			DeviceRole::Head => "head",
			DeviceRole::Eyes => "eyes",
			DeviceRole::Left => "left",
			DeviceRole::Right => "right",
			DeviceRole::Gamepad => "gamepad",
			DeviceRole::HandTrackingLeft => "hand-tracking-left",
			DeviceRole::HandTrackingRight => "hand-tracking-right",
		}
	}
}

#[cfg(unix)]
fn find_system_library(lib: &str) -> Option<PathBuf> {
	let lib = CString::new(lib).expect("library name isn't a valid C string");

	let handle = unsafe { libc::dlopen(lib.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
	if handle.is_null() {
		return None;
	}

	struct Handle(*mut c_void);
	impl Drop for Handle {
		fn drop(&mut self) {
			unsafe { libc::dlclose(self.0) };
		}
	}
	let handle = Handle(handle);

	#[cfg(target_pointer_width = "32")]
	use libc::Elf32_Addr as ElfAddr;

	#[cfg(target_pointer_width = "64")]
	use libc::Elf64_Addr as ElfAddr;

	#[repr(C)]
	struct LinkMap {
		addr: ElfAddr,
		name: *mut c_char,
		ld: *mut (),
		next: *mut LinkMap,
		prev: *mut LinkMap,
	}

	let mut link_map = std::mem::MaybeUninit::<*mut LinkMap>::zeroed();
	let r = unsafe {
		libc::dlinfo(
			handle.0,
			libc::RTLD_DI_LINKMAP,
			link_map.as_mut_ptr() as *mut _,
		)
	};

	if r != 0 {
		return None;
	}

	let link_map = unsafe { &*link_map.assume_init() };
	let path = unsafe { CStr::from_ptr(link_map.name) };

	path.to_str().map(PathBuf::from).ok()
}

#[cfg(not(unix))]
fn find_system_library(lib: &str) -> Option<PathBuf> {
	None
}

fn resolve_runtime_library(lib: &Path, runtime_json_path: &Path) -> Result<PathBuf, String> {
	// Resolve relative to the real file, not the symlink.
	let mut runtime_path = std::fs::canonicalize(runtime_json_path)
		.map_err(|err| format!("Failed to canonicalize runtime json path: {}", err.kind()))?;
	runtime_path.pop();

	let path = runtime_path.join(lib);

	// Relative paths are always resolved relative to the location of active_runtime.json.
	if lib.components().count() > 1 {
		return Ok(path);
	}

	// Attempt to resolve bare filenames through the system's library search path.
	let lib = lib
		.to_str()
		.ok_or_else(|| "Library name contains invalid Unicode characters".to_string())?;

	if let Some(system_path) = find_system_library(lib) {
		return Ok(system_path);
	}

	// Fall back to the relative-path resolution mechanism if we can't locate the library in the system search path.
	Ok(path)
}

#[derive(Clone)]
struct DeviceData {
	index: u32,
	/// non-unique numeric representation of device name, see: xrt_device_name
	name_id: u32,
	name: String,
}
/// The settings of Monado's dynamic resolution (`mnd_root_set_dynamic_resolution`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DynamicResolution {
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

/// What Monado's dynamic resolution is doing (`mnd_root_get_dynamic_resolution_state`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DynamicResolutionState {
	pub suspended: bool,
	/// `mnd_dynamic_resolution_state_t`: 0 off, 1 suspended, 2 no app, 3 settling, 4 steady,
	/// 5 GPU bound, 6 below the target but not GPU bound, 7 the GPU has room, 8 the GPU's load can not be read.
	pub state: u32,
	/// Frame rate of the main app, zero if none renders.
	pub fps: f32,
	/// Share of the time the GPU is busy, in percent, as its driver tells it.
	pub gpu_load_percent: f32,
}

pub struct Monado {
	api: Container<MonadoApi>,
	root: MndRootPtr,
	version: Version,
}
impl Monado {
	pub fn auto_connect() -> Result<Self, String> {
		if let Ok(libmonado_path) = env::var("LIBMONADO_PATH") {
			match fs::metadata(&libmonado_path) {
				Ok(metadata) if metadata.is_file() => {
					return Self::create(libmonado_path).map_err(|e| format!("{e:?}"));
				}
				_ => return Err("LIBMONADO_PATH does not point to a valid file".into()),
			}
		}

		let override_runtime = std::env::var_os("XR_RUNTIME_JSON").map(PathBuf::from);
		let possible_config_files = xdg::BaseDirectories::new()
			.ok()
			.into_iter()
			.flat_map(|b| b.find_config_files("openxr/1/active_runtime.json"))
			.rev();
		let override_runtime = override_runtime
			.into_iter()
			.chain(possible_config_files)
			.find_map(|p| {
				Some((
					serde_json::from_str::<RuntimeJSON>(&std::fs::read_to_string(&p).ok()?).ok()?,
					p,
				))
			});

		let Some((runtime_json, runtime_json_path)) = override_runtime else {
			return Err("Couldn't find the active runtime json".to_string());
		};

		let Some(libmonado_path) = runtime_json.runtime.libmonado_path else {
			return Err("Couldn't find libmonado path in active runtime json".to_string());
		};

		let path = resolve_runtime_library(&libmonado_path, &runtime_json_path)?;

		Self::create(path).map_err(|e| format!("{e:?}"))
	}
	pub fn create<S: AsRef<OsStr>>(libmonado_so: S) -> Result<Self, MndResult> {
		let api = unsafe { Container::<MonadoApi>::load(libmonado_so) }
			.map_err(|_| MndResult::ErrorConnectingFailed)?;
		let version = get_api_version(&api);
		let mut root = std::ptr::null_mut();
		unsafe {
			api.mnd_root_create(&mut root).to_result()?;
		}
		Ok(Monado { api, root, version })
	}

	pub fn get_api_version(&self) -> Version {
		self.version.clone()
	}
	/// Default client render scale in percent of the recommended pixel count (each side scales
	/// with the square root). Returns the requested value while a change is in flight, the
	/// applied one afterwards. Needs the local Monado dev build (API 1.12).
	pub fn get_default_view_scale(&self) -> Result<f32, MndResult> {
		let mut out = 0.0f32;
		unsafe {
			self.api
				.mnd_root_get_default_view_scale(self.root, &mut out)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()?;
		}
		Ok(out)
	}
	/// Set the default client render scale in percent of the pixel count, [10, 500]. Returns at
	/// once; Monado applies it shortly after and may settle on a lower value.
	pub fn set_default_view_scale(&self, percent: f32) -> Result<(), MndResult> {
		unsafe {
			self.api
				.mnd_root_set_default_view_scale(self.root, percent)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()
		}
	}
	/// Size in pixels of one eye view the client is told to render at: its recommended view
	/// configuration if one is set (the default view scale sets one), else the system default.
	pub fn client_view_size(&self, client_id: u32) -> Result<(u32, u32), MndResult> {
		let mut default = [sys::MndViewConfigView::default(); sys::MND_MAX_VIEWS];
		let mut recommended = sys::MndRecommendedViewConfig::default();
		unsafe {
			self.api
				.mnd_root_get_client_system_view_config(
					self.root,
					client_id,
					sys::MND_VIEW_TYPE_STEREO,
					default.as_mut_ptr(),
					&mut recommended,
				)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()?;
		}
		let view = if recommended.valid {
			recommended.view_configs[0]
		} else {
			default[0]
		};
		Ok((view.width_pixels, view.height_pixels))
	}
	/// Default client frame divisor (render every Nth display frame).
	pub fn get_default_frame_divisor(&self) -> Result<u32, MndResult> {
		let mut out = 0u32;
		unsafe {
			self.api
				.mnd_root_get_default_frame_divisor(self.root, &mut out)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()?;
		}
		Ok(out)
	}
	/// Set the default client frame divisor, [1, 4].
	pub fn set_default_frame_divisor(&self, divisor: u32) -> Result<(), MndResult> {
		unsafe {
			self.api
				.mnd_root_set_default_frame_divisor(self.root, divisor)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()
		}
	}
	/// Is the compositor's supersample filter on: app images larger than the view are read with
	/// several samples per pixel. Needs the local Monado dev build (API 1.14).
	pub fn get_supersample_filter(&self) -> Result<bool, MndResult> {
		let mut out = false;
		unsafe {
			self.api
				.mnd_root_get_supersample_filter(self.root, &mut out)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()?;
		}
		Ok(out)
	}
	/// Switch the compositor's supersample filter on or off, from the next frame.
	pub fn set_supersample_filter(&self, enabled: bool) -> Result<(), MndResult> {
		unsafe {
			self.api
				.mnd_root_set_supersample_filter(self.root, enabled)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()
		}
	}

	/// The settings of Monado's dynamic resolution. Needs the local Monado dev build (API 1.15).
	pub fn get_dynamic_resolution(&self) -> Result<DynamicResolution, MndResult> {
		let mut out = DynamicResolution::default();
		unsafe {
			self.api
				.mnd_root_get_dynamic_resolution(
					self.root,
					&mut out.enabled,
					&mut out.target_fps,
					&mut out.min_percent,
					&mut out.max_percent,
					&mut out.lower_after_s,
					&mut out.raise_after_s,
					&mut out.gpu_target_percent,
				)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()?;
		}
		Ok(out)
	}
	/// Set dynamic resolution up. Monado brings values out of range into it and keeps the
	/// settings over a restart.
	pub fn set_dynamic_resolution(&self, settings: DynamicResolution) -> Result<(), MndResult> {
		unsafe {
			self.api
				.mnd_root_set_dynamic_resolution(
					self.root,
					settings.enabled,
					settings.target_fps,
					settings.min_percent,
					settings.max_percent,
					settings.lower_after_s,
					settings.raise_after_s,
					settings.gpu_target_percent,
				)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()
		}
	}
	/// Have dynamic resolution leave the render scale alone until told otherwise (not kept
	/// over a restart of Monado, no effect on whether it is turned on).
	pub fn set_dynamic_resolution_suspended(&self, suspended: bool) -> Result<(), MndResult> {
		unsafe {
			self.api
				.mnd_root_set_dynamic_resolution_suspended(self.root, suspended)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()
		}
	}
	/// What dynamic resolution is doing right now.
	pub fn get_dynamic_resolution_state(&self) -> Result<DynamicResolutionState, MndResult> {
		let mut out = DynamicResolutionState::default();
		unsafe {
			self.api
				.mnd_root_get_dynamic_resolution_state(
					self.root,
					&mut out.suspended,
					&mut out.state,
					&mut out.fps,
					&mut out.gpu_load_percent,
				)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()?;
		}
		Ok(out)
	}

	pub fn recenter_local_spaces(&self) -> Result<(), MndResult> {
		unsafe {
			self.api
				.mnd_root_recenter_local_spaces(self.root)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()
		}
	}

	pub fn push_metrics_fd(
		&self,
		fd: std::os::fd::BorrowedFd,
		early_flush: bool,
	) -> Result<(), MndResult> {
		unsafe {
			self.api
				.mnd_root_push_metrics_fd(self.root, fd.as_raw_fd(), early_flush)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()
		}
	}

	fn client_ids(&self) -> Result<impl IntoIterator<Item = u32>, MndResult> {
		unsafe {
			self.api
				.mnd_root_update_client_list(self.root)
				.to_result()?
		};
		let mut count = 0;
		unsafe {
			self.api
				.mnd_root_get_number_clients(self.root, &mut count)
				.to_result()?
		};
		let mut clients: Vec<Option<u32>> = vec::from_elem(None, count as usize);
		for (index, client) in clients.iter_mut().enumerate() {
			let mut id = 0;
			unsafe {
				self.api
					.mnd_root_get_client_id_at_index(self.root, index as u32, &mut id)
					.to_result()?
			};
			client.replace(id);
		}
		Ok(clients.into_iter().flatten())
	}

	pub fn clients<'m>(&'m self) -> Result<impl IntoIterator<Item = Client<'m>>, MndResult> {
		self.client_ids()
			.map(|res| res.into_iter().map(|id| Client { id, monado: self }))
	}

	#[cfg(feature = "arc")]
	pub fn clients_arc(this: &std::sync::Arc<Self>) -> Result<Vec<ClientArc>, MndResult> {
		this.client_ids().map(|res| {
			res.into_iter()
				.map(|id| ClientArc {
					id,
					monado: this.clone(),
				})
				.collect()
		})
	}

	#[cfg(feature = "rc")]
	pub fn clients_rc(this: &std::rc::Rc<Self>) -> Result<Vec<ClientRc>, MndResult> {
		this.client_ids().map(|res| {
			res.into_iter()
				.map(|id| ClientRc {
					id,
					monado: this.clone(),
				})
				.collect()
		})
	}

	fn device_index_from_role_str(&self, role_name: &str) -> Result<u32, MndResult> {
		let c_name = CString::new(role_name).unwrap();
		let mut index = -1;

		unsafe {
			self.api
				.mnd_root_get_device_from_role(self.root, c_name.as_ptr(), &mut index)
				.to_result()?
		};
		if index == -1 {
			return Err(MndResult::ErrorInvalidValue);
		}
		Ok(index as u32)
	}

	// Get device id from role name
	//
	// @param root Opaque libmonado state
	// @param role_name Name of the role
	// @param out_index Pointer to populate with device id
	fn device_from_role_str<'m>(&'m self, role_name: &str) -> Result<Device<'m>, MndResult> {
		let index = self.device_index_from_role_str(role_name)?;
		let mut c_name: *const c_char = std::ptr::null_mut();
		let mut name_id = 0;
		unsafe {
			self.api
				.mnd_root_get_device_info(self.root, index, &mut name_id, &mut c_name)
				.to_result()?
		};
		let name = unsafe {
			CStr::from_ptr(c_name)
				.to_str()
				.map_err(|_| MndResult::ErrorInvalidValue)?
				.to_owned()
		};

		Ok(Device {
			monado: self,
			index,
			name_id,
			name,
		})
	}

	pub fn device_index_from_role(&self, role: DeviceRole) -> Result<u32, MndResult> {
		self.device_index_from_role_str(role.into())
	}

	pub fn device_from_role(&self, role: DeviceRole) -> Result<Device<'_>, MndResult> {
		self.device_from_role_str(role.into())
	}

	fn devices_data(&self) -> Result<impl IntoIterator<Item = DeviceData>, MndResult> {
		let mut count = 0;
		unsafe {
			self.api
				.mnd_root_get_device_count(self.root, &mut count)
				.to_result()?
		};
		let mut devices: Vec<Option<DeviceData>> = vec::from_elem(None, count as usize);
		for (index, device) in devices.iter_mut().enumerate() {
			let index = index as u32;
			let mut name_id = 0;
			let mut c_name: *const c_char = std::ptr::null_mut();
			unsafe {
				self.api
					.mnd_root_get_device_info(self.root, index, &mut name_id, &mut c_name)
					.to_result()?
			};
			let name = unsafe {
				CStr::from_ptr(c_name)
					.to_str()
					.map_err(|_| MndResult::ErrorInvalidValue)?
					.to_owned()
			};
			device.replace(DeviceData {
				index,
				name_id,
				name,
			});
		}
		Ok(devices.into_iter().flatten())
	}

	pub fn devices(&self) -> Result<impl IntoIterator<Item = Device<'_>>, MndResult> {
		self.devices_data().map(|res| {
			res.into_iter().map(|d| Device {
				index: d.index,
				name_id: d.name_id,
				name: d.name,
				monado: self,
			})
		})
	}

	#[cfg(feature = "arc")]
	pub fn devices_arc(this: &std::sync::Arc<Self>) -> Result<Vec<DeviceArc>, MndResult> {
		let data = this.devices_data();
		data.map(|res| {
			res.into_iter()
				.map(|d| DeviceArc {
					index: d.index,
					name_id: d.name_id,
					name: d.name,
					monado: this.clone(),
				})
				.collect()
		})
	}

	#[cfg(feature = "rc")]
	pub fn devices_rc(this: &std::rc::Rc<Self>) -> Result<Vec<DeviceRc>, MndResult> {
		let data = this.devices_data();
		data.map(|res| {
			res.into_iter()
				.map(|d| DeviceRc {
					index: d.index,
					name_id: d.name_id,
					name: d.name,
					monado: this.clone(),
				})
				.collect()
		})
	}

	pub fn set_chroma_key_params(
		&self,
		hue: Range<f32>,
		saturation: Range<f32>,
		value: Range<f32>,
		curve: f32,
		despill: f32,
	) -> Result<(), MndResult> {
		unsafe {
			self.api
				.mnd_root_set_chroma_key_params(
					self.root,
					MndColorHsv {
						h: hue.start,
						s: saturation.start,
						v: value.start,
					},
					MndColorHsv {
						h: hue.end,
						s: saturation.end,
						v: value.end,
					},
					curve,
					despill,
				)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()
		}
	}
}
impl Drop for Monado {
	fn drop(&mut self) {
		unsafe { self.api.mnd_root_destroy(&mut self.root) }
	}
}

pub trait MonadoRef {
	fn monado(&self) -> &Monado;
}

pub trait ClientLogic: MonadoRef {
	fn id(&self) -> u32;

	fn name(&mut self) -> Result<String, MndResult> {
		let mut string = std::ptr::null();
		let monado = self.monado();
		unsafe {
			monado
				.api
				.mnd_root_get_client_name(monado.root, self.id(), &mut string)
				.to_result()?
		};
		let c_string = unsafe { CStr::from_ptr(string) };
		c_string
			.to_str()
			.map_err(|_| MndResult::ErrorInvalidValue)
			.map(ToString::to_string)
	}
	fn state(&mut self) -> Result<FlagSet<ClientState>, MndResult> {
		let mut state = 0;
		let monado = self.monado();
		unsafe {
			monado
				.api
				.mnd_root_get_client_state(monado.root, self.id(), &mut state)
				.to_result()?
		};
		Ok(unsafe { FlagSet::new_unchecked(state) })
	}
	fn set_primary(&mut self) -> Result<(), MndResult> {
		let monado = self.monado();
		unsafe {
			monado
				.api
				.mnd_root_set_client_primary(monado.root, self.id())
				.to_result()
		}
	}
	fn set_focused(&mut self) -> Result<(), MndResult> {
		let monado = self.monado();
		unsafe {
			monado
				.api
				.mnd_root_set_client_focused(monado.root, self.id())
				.to_result()
		}
	}
	fn set_io_active(&mut self, active: bool) -> Result<(), MndResult> {
		let state = self.state()?;
		if state.contains(ClientState::ClientIoActive) != active {
			let monado = self.monado();
			unsafe {
				monado
					.api
					.mnd_root_toggle_client_io_active(monado.root, self.id())
					.to_result()?;
			}
		}
		Ok(())
	}

	/// Set what this client gets for each kind of IO, on behalf of this connection, until set
	/// again or until this connection closes. Since API version 1.18 (local Monado dev build).
	fn set_io_modes(&mut self, modes: IoModes) -> Result<(), MndResult> {
		let monado = self.monado();
		let raw = modes.to_raw();
		unsafe {
			monado
				.api
				.mnd_root_set_client_io_modes(monado.root, self.id(), raw.as_ptr(), raw.len() as u32)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()?;
		}
		Ok(())
	}

	/// The modes that apply to this client, from every connection. Since API version 1.18.
	fn io_modes(&mut self) -> Result<IoModes, MndResult> {
		let monado = self.monado();
		let mut raw = [0u32; IoModes::COUNT];
		unsafe {
			monado
				.api
				.mnd_root_get_client_io_modes(monado.root, self.id(), raw.as_mut_ptr(), raw.len() as u32)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()?;
		}
		Ok(IoModes::from_raw(raw))
	}

	fn set_io_blocks(&mut self, block_flags: FlagSet<BlockFlags>) -> Result<(), MndResult> {
		let monado = self.monado();
		unsafe {
			monado
				.api
				.mnd_root_set_client_io_blocks(monado.root, self.id(), block_flags.bits())
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()?;
		}
		Ok(())
	}
}

/// What a client gets for one kind of IO. When several connections set modes, the strictest
/// applies: `Zero` over `Hold` over `Pass`.
#[repr(u32)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IoMode {
	/// The live values.
	#[default]
	Pass = 0,
	/// The values the client saw when holding started. Poses: the controllers stay where they
	/// were. Not for hand tracking and outputs.
	Hold = 1,
	/// Inputs read as zero, poses as untracked, outputs are dropped.
	Zero = 2,
}

impl IoMode {
	const fn from_raw(raw: u32) -> Self {
		match raw {
			1 => Self::Hold,
			2 => Self::Zero,
			_ => Self::Pass,
		}
	}
}

/// A mode for each kind of IO, see [`ClientLogic::set_io_modes`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IoModes {
	/// Poses of everything but the head.
	pub poses: IoMode,
	pub hand_tracking: IoMode,
	/// Clicks and touches.
	pub buttons: IoMode,
	/// Triggers, grip, force.
	pub triggers: IoMode,
	/// Thumbsticks and trackpads.
	pub thumbsticks: IoMode,
	/// Haptics.
	pub outputs: IoMode,
}

impl IoModes {
	const COUNT: usize = 6;

	const fn to_raw(self) -> [u32; Self::COUNT] {
		[
			self.poses as u32,
			self.hand_tracking as u32,
			self.buttons as u32,
			self.triggers as u32,
			self.thumbsticks as u32,
			self.outputs as u32,
		]
	}

	const fn from_raw(raw: [u32; Self::COUNT]) -> Self {
		Self {
			poses: IoMode::from_raw(raw[0]),
			hand_tracking: IoMode::from_raw(raw[1]),
			buttons: IoMode::from_raw(raw[2]),
			triggers: IoMode::from_raw(raw[3]),
			thumbsticks: IoMode::from_raw(raw[4]),
			outputs: IoMode::from_raw(raw[5]),
		}
	}
}

#[derive(Clone)]
pub struct Client<'m> {
	monado: &'m Monado,
	id: u32,
}
impl MonadoRef for Client<'_> {
	fn monado(&self) -> &Monado {
		self.monado
	}
}
impl ClientLogic for Client<'_> {
	fn id(&self) -> u32 {
		self.id
	}
}

#[cfg(feature = "rc")]
#[derive(Clone)]
pub struct ClientRc {
	monado: std::rc::Rc<Monado>,
	id: u32,
}
#[cfg(feature = "rc")]
impl MonadoRef for ClientRc {
	fn monado(&self) -> &Monado {
		self.monado.as_ref()
	}
}
#[cfg(feature = "rc")]
impl ClientLogic for ClientRc {
	fn id(&self) -> u32 {
		self.id
	}
}

#[cfg(feature = "arc")]
#[derive(Clone)]
pub struct ClientArc {
	monado: std::sync::Arc<Monado>,
	id: u32,
}
#[cfg(feature = "arc")]
impl MonadoRef for ClientArc {
	fn monado(&self) -> &Monado {
		self.monado.as_ref()
	}
}
#[cfg(feature = "arc")]
impl ClientLogic for ClientArc {
	fn id(&self) -> u32 {
		self.id
	}
}

pub trait DeviceLogic: MonadoRef {
	fn index(&self) -> u32;
	fn battery_status(&self) -> Result<BatteryStatus, MndResult> {
		let mut present: bool = Default::default();
		let mut charging: bool = Default::default();
		let mut charge: f32 = Default::default();
		let monado = self.monado();
		unsafe {
			monado
				.api
				.mnd_root_get_device_battery_status(
					monado.root,
					self.index(),
					&mut present,
					&mut charging,
					&mut charge,
				)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()?;
		}
		Ok(BatteryStatus {
			present,
			charging,
			charge,
		})
	}
	fn serial(&self) -> Result<String, MndResult> {
		self.get_info_string(MndProperty::PropertySerialString)
	}
	fn get_info_bool(&self, property: MndProperty) -> Result<bool, MndResult> {
		let mut value: bool = Default::default();
		let monado = self.monado();
		unsafe {
			monado
				.api
				.mnd_root_get_device_info_bool(monado.root, self.index(), property, &mut value)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()?
		}
		Ok(value)
	}
	fn get_info_u32(&self, property: MndProperty) -> Result<u32, MndResult> {
		let mut value: u32 = Default::default();
		let monado = self.monado();
		unsafe {
			monado
				.api
				.mnd_root_get_device_info_u32(monado.root, self.index(), property, &mut value)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()?
		}
		Ok(value)
	}
	fn get_info_i32(&self, property: MndProperty) -> Result<i32, MndResult> {
		let mut value: i32 = Default::default();
		let monado = self.monado();
		unsafe {
			monado
				.api
				.mnd_root_get_device_info_i32(monado.root, self.index(), property, &mut value)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()?
		}
		Ok(value)
	}
	fn get_info_f32(&self, property: MndProperty) -> Result<f32, MndResult> {
		let mut value: f32 = Default::default();
		let monado = self.monado();
		unsafe {
			monado
				.api
				.mnd_root_get_device_info_float(monado.root, self.index(), property, &mut value)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()?
		}
		Ok(value)
	}
	fn get_info_string(&self, property: MndProperty) -> Result<String, MndResult> {
		let mut cstr_ptr = ptr::null_mut();
		let monado = self.monado();

		unsafe {
			monado
				.api
				.mnd_root_get_device_info_string(monado.root, self.index(), property, &mut cstr_ptr)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()?
		}

		unsafe { Ok(CStr::from_ptr(cstr_ptr).to_string_lossy().to_string()) }
	}
	fn brightness(&self) -> Result<f32, MndResult> {
		let mut brightness: f32 = Default::default();
		let monado = self.monado();
		unsafe {
			monado
				.api
				.mnd_root_get_device_brightness(monado.root, self.index(), &mut brightness)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()?;
		}
		Ok(brightness)
	}
	fn set_brightness(&self, brightness: f32, relative: bool) -> Result<(), MndResult> {
		let monado = self.monado();
		unsafe {
			monado
				.api
				.mnd_root_set_device_brightness(monado.root, self.index(), brightness, relative)
				.ok_or(MndResult::ErrorInvalidVersion)?
				.to_result()
		}
	}
}

#[derive(Clone)]
pub struct Device<'m> {
	monado: &'m Monado,
	pub index: u32,
	/// non-unique numeric representation of device name, see: xrt_device_name
	pub name_id: u32,
	pub name: String,
}
impl Device<'_> {}
impl Debug for Device<'_> {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Device")
			.field("id", &self.name_id)
			.field("name", &self.name)
			.finish()
	}
}
impl MonadoRef for Device<'_> {
	fn monado(&self) -> &Monado {
		self.monado
	}
}
impl DeviceLogic for Device<'_> {
	fn index(&self) -> u32 {
		self.index
	}
}

#[cfg(feature = "rc")]
#[derive(Clone)]
pub struct DeviceRc {
	monado: std::rc::Rc<Monado>,
	pub index: u32,
	/// non-unique numeric representation of device name, see: xrt_device_name
	pub name_id: u32,
	pub name: String,
}
#[cfg(feature = "rc")]
impl MonadoRef for DeviceRc {
	fn monado(&self) -> &Monado {
		self.monado.as_ref()
	}
}
#[cfg(feature = "rc")]
impl DeviceLogic for DeviceRc {
	fn index(&self) -> u32 {
		self.index
	}
}

#[cfg(feature = "arc")]
#[derive(Clone)]
pub struct DeviceArc {
	monado: std::sync::Arc<Monado>,
	pub index: u32,
	/// non-unique numeric representation of device name, see: xrt_device_name
	pub name_id: u32,
	pub name: String,
}
#[cfg(feature = "arc")]
impl MonadoRef for DeviceArc {
	fn monado(&self) -> &Monado {
		self.monado.as_ref()
	}
}
#[cfg(feature = "arc")]
impl DeviceLogic for DeviceArc {
	fn index(&self) -> u32 {
		self.index
	}
}

#[test]
fn test_dump_info() {
	let monado = Monado::auto_connect().unwrap();
	dbg!(monado.get_api_version());
	println!();

	for mut client in monado.clients().unwrap() {
		dbg!(client.name().unwrap(), client.state().unwrap());
		println!();
	}
	for device in monado.devices().unwrap() {
		let _ = dbg!(device.name_id, &device.name, device.serial());
		println!();
	}
	for tracking_origin in monado.tracking_origins().unwrap() {
		dbg!(
			tracking_origin.id,
			&tracking_origin.name,
			tracking_origin.get_offset().unwrap()
		);
		println!();
	}
}
