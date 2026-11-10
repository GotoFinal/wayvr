use strum::EnumProperty;
use wgui::i18n::Translation;
use wlx_common::openxr_bindings_schema::{XrInputComponent, XrInputSubpathKind};

/// Display names for controller schema items (used by the bindings editor dropdowns).
pub trait BindingsDropdown {
	fn translation(&self) -> Translation;
}

impl BindingsDropdown for XrInputSubpathKind {
	fn translation(&self) -> Translation {
		self
			.get_str("Translation")
			.map(Translation::from_translation_key)
			.unwrap_or_else(|| Translation::from_raw_text(wlx_common::locale::capitalize_string(self.as_ref())))
	}
}

impl BindingsDropdown for XrInputComponent {
	fn translation(&self) -> Translation {
		self
			.get_str("Translation")
			.map(Translation::from_translation_key)
			.or_else(|| self.get_str("Text").map(Translation::from_raw_text))
			.unwrap_or_else(|| Translation::from_raw_text(self.as_ref()))
	}
}
