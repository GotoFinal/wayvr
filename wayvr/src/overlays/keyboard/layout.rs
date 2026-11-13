use std::{collections::HashMap, collections::HashSet, str::FromStr, sync::Arc, sync::LazyLock};

use anyhow::Context;
use regex::Regex;
use serde::{Deserialize, Serialize};
use wlx_common::keyboard::KeyboardModel;

use crate::subsystem::hid::{
    ALTGR, CAPS_LOCK, DEFAULT_XKB_MODEL, KEYS_TO_MODS, KeyModifier, KeyType, NUM_LOCK, SHIFT, VirtualKey,
    XkbKeymap, get_key_type,
};

/// Modifiers that change what a key types (and so its labels).
pub(super) const LABEL_MODS: [KeyModifier; 3] = [SHIFT, CAPS_LOCK, ALTGR];

/// Index into [`KeyData::typed`] for the label-relevant part of `mods`.
pub(super) fn typed_index(mods: KeyModifier) -> usize {
    LABEL_MODS
        .iter()
        .enumerate()
        .filter(|(_, m)| mods & **m != 0)
        .map(|(i, _)| 1 << i)
        .sum()
}

/// What `vk` types for every combination of [`LABEL_MODS`].
fn typed_table(keymap: &XkbKeymap, vk: VirtualKey) -> Box<[String; 8]> {
    Box::new(std::array::from_fn(|i| {
        let mods = LABEL_MODS
            .iter()
            .enumerate()
            .filter(|(b, _)| i & (1 << b) != 0)
            .fold(0, |acc, (_, m)| acc | m);
        let s = keymap.label_for_key(vk, mods);
        // Tab, Return, Space... type nothing worth showing
        if s.chars().all(|c| c.is_control() || c.is_whitespace()) {
            String::new()
        } else {
            s
        }
    }))
}

use super::KeyButtonData;

static MACRO_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([A-Za-z0-9_-]+)(?: +(UP|DOWN))?$").unwrap()); // want panic

#[derive(Debug, Deserialize, Serialize, Clone)]
#[allow(clippy::struct_field_names)]
pub struct Layout {
    pub(super) row_size: f32,
    pub(super) key_sizes: Vec<Vec<f32>>,
    pub(super) main_layout: Vec<Vec<Option<String>>>,
    /// Height of each row in key units (default 1); missing rows are 1.
    #[serde(default)]
    pub(super) row_heights: Vec<f32>,
    #[serde(default)]
    pub(super) exec_commands: HashMap<String, Vec<String>>,
    #[serde(default)]
    pub(super) macros: HashMap<String, Vec<String>>,
    #[serde(default)]
    pub(super) labels: HashMap<String, Vec<String>>,
    pub(super) auto_labels: Option<bool>,
    #[serde(default = "default_model")]
    pub(super) model: String,
    #[serde(default = "default_native_layout")]
    pub(super) native_layout: String,
    #[serde(default)]
    pub(super) non_modifiers: Vec<String>,
    #[serde(skip, default)]
    non_modifier_keys: HashSet<VirtualKey>,
    /// Second key grid, switched to and from with any key named `LAYOUT_TOGGLE*`.
    #[serde(default)]
    pub(super) alt_layout: Option<LayoutGrid>,
    /// When AltGr characters are shown on the keys.
    #[serde(default)]
    pub(super) altgr_labels: AltGrLabels,
    /// Only these characters are shown as AltGr labels (None = all the keymap has).
    #[serde(default)]
    pub(super) altgr_label_chars: Option<String>,
}

fn default_model() -> String {
    DEFAULT_XKB_MODEL.into()
}

fn default_native_layout() -> String {
    "us".into()
}

/// A key grid: same meaning as the top-level `row_size`, `key_sizes`, `main_layout`.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct LayoutGrid {
    pub(super) row_size: f32,
    pub(super) key_sizes: Vec<Vec<f32>>,
    pub(super) main_layout: Vec<Vec<Option<String>>>,
    #[serde(default)]
    pub(super) row_heights: Vec<f32>,
}

#[derive(Debug, Default, Deserialize, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AltGrLabels {
    /// Next to the normal/Shift characters on every key (upstream behaviour).
    #[default]
    Always,
    /// Only while AltGr is held: the keyboard switches to an AltGr view.
    Held,
    /// Never.
    Never,
}

impl Layout {
    pub(super) fn load(model: KeyboardModel) -> anyhow::Result<Self> {
        let yaml = model
            .layout_yaml()
            .context("keyboard.yaml: Could not read file contents")?;
        let mut layout: Self =
            serde_yaml::from_str(&yaml).context("keyboard.yaml: Not a valid yaml")?;
        layout.post_load()?;
        if let Some(mut alt) = layout.alt() {
            alt.post_load()?;
        }
        Ok(layout)
    }

    /// This layout with the `alt_layout` grid as its keys, if there is one.
    pub(super) fn alt(&self) -> Option<Self> {
        let grid = self.alt_layout.as_ref()?;
        Some(Self {
            row_size: grid.row_size,
            key_sizes: grid.key_sizes.clone(),
            main_layout: grid.main_layout.clone(),
            row_heights: grid.row_heights.clone(),
            alt_layout: None,
            ..self.clone()
        })
    }

    /// AltGr label filtered by `altgr_label_chars` ("" if hidden).
    fn altgr_filtered(&self, s: String) -> String {
        match self.altgr_label_chars.as_deref() {
            Some(allowed) if !s.chars().all(|c| allowed.contains(c)) => String::new(),
            _ => s,
        }
    }

    fn post_load(&mut self) -> anyhow::Result<()> {
        self.non_modifier_keys = self
            .non_modifiers
            .iter()
            .filter_map(|key| {
                if let Ok(vk) = VirtualKey::from_str(key) {
                    Some(vk)
                } else {
                    log::error!("keyboard.yaml: Unknown key '{key}' in non_modifier_keys");
                    None
                }
            })
            .collect();

        anyhow::ensure!(
            !self.key_sizes.is_empty(),
            "keyboard.yaml: The keyboard layout does not define any keys"
        );
        anyhow::ensure!(
            self.row_size > 0.0,
            "keyboard.yaml: row_size must be a positive number"
        );
        anyhow::ensure!(
            self.main_layout.len() == self.key_sizes.len(),
            "keyboard.yaml: The main layout has {} rows, but key_sizes has {}",
            self.main_layout.len(),
            self.key_sizes.len()
        );

        for (i, row) in self.key_sizes.iter().enumerate() {
            let width: f32 = row.iter().sum();
            anyhow::ensure!(
                (width - self.row_size).abs() < 0.001,
                "keyboard.yaml: Row {i} has a width of {width}, but the row size is {}",
                self.row_size
            );
        }

        for (i, row) in self.main_layout.iter().enumerate() {
            anyhow::ensure!(
                row.len() == self.key_sizes[i].len(),
                "keyboard.yaml: Row {i} has {} keys, needs to have {} according to key_sizes",
                row.len(),
                self.key_sizes[i].len()
            );
        }

        Ok(())
    }

    /// `altgr_view`: build the AltGr view (keys show their AltGr characters), see [`AltGrLabels::Held`].
    pub(super) fn get_key_data(
        &self,
        keymap: Option<&XkbKeymap>,
        has_altgr: bool,
        altgr_view: bool,
        col: usize,
        row: usize,
        keyboard_layouts: &[Arc<str>],
    ) -> Option<KeyData> {
        let key = self.main_layout[row][col].as_ref()?;
        let mut label = Vec::with_capacity(3);
        let mut typed = None;
        let mut cap_type = KeyCapType::Letter;
        let button_state: KeyButtonData;
        let has_altgr = has_altgr && self.altgr_labels == AltGrLabels::Always;

        if key.starts_with("LAYOUT_TOGGLE") {
            return Some(KeyData {
                label: self.label_for_key(key),
                typed: None,
                button_state: KeyButtonData::LayoutToggle,
                cap_type: KeyCapType::Other,
            });
        }

        if key == "KEYMAP_CYCLE" {
            button_state = KeyButtonData::KeymapSwitch {
                layouts: keyboard_layouts.to_vec(),
            };
            let layout_name = keymap
                .as_ref()
                .map_or("Layout", |m| m.get_layout_code().as_ref());
            return Some(KeyData {
                label: vec![layout_name.into()],
                typed: None,
                button_state,
                cap_type: KeyCapType::Other,
            });
        }

        if let Ok(vk) = VirtualKey::from_str(key) {
            if let Some(keymap) = keymap.as_ref() {
                if matches!(get_key_type(vk), KeyType::Symbol) {
                    typed = Some(typed_table(keymap, vk));
                }
                match get_key_type(vk) {
                    KeyType::Symbol if altgr_view => {
                        // AltGr view: only the (allowed) AltGr characters
                        let a = self.altgr_filtered(self.keymap_label(keymap, key, vk, ALTGR));
                        let a_shift = self.altgr_filtered(keymap.label_for_key(vk, ALTGR | SHIFT));
                        if a.chars().next().is_some_and(char::is_alphabetic) {
                            cap_type = KeyCapType::Letter;
                            label.push(a_shift);
                        } else {
                            cap_type = KeyCapType::Symbol;
                            label.push(a);
                            label.push(if a_shift == label.last().cloned().unwrap_or_default() {
                                String::new()
                            } else {
                                a_shift
                            });
                        }
                    }
                    KeyType::Symbol => {
                        let label0 = self.keymap_label(keymap, key, vk, 0);
                        let label1 = self.keymap_label(keymap, key, vk, SHIFT);

                        if label0.chars().next().is_some_and(char::is_alphabetic) {
                            label.push(label1);
                            let altgr = self.altgr_filtered(self.keymap_label(keymap, key, vk, ALTGR));
                            if has_altgr && !altgr.is_empty() {
                                cap_type = KeyCapType::LetterAltGr;
                                label.push(altgr);
                            } else {
                                cap_type = KeyCapType::Letter;
                            }
                        } else {
                            label.push(label0);
                            label.push(label1);
                            let altgr = self.altgr_filtered(self.keymap_label(keymap, key, vk, ALTGR));
                            if has_altgr && !altgr.is_empty() {
                                label.push(altgr);
                                cap_type = KeyCapType::SymbolAltGr;
                            } else {
                                cap_type = KeyCapType::Symbol;
                            }
                        }
                    }
                    KeyType::NumPad => {
                        label.push(self.keymap_label(keymap, key, vk, NUM_LOCK));
                    }
                    KeyType::Special => {
                        cap_type = KeyCapType::Special;
                        match vk {
                            VirtualKey::RShift | VirtualKey::LShift => {
                                label.push("shift".into());
                            }
                            VirtualKey::RSuper | VirtualKey::LSuper => {
                                label.push("super".into());
                            }
                            VirtualKey::KP_Enter => {
                                label.push("return".into());
                            }
                            _ => label.push(format!("{vk:?}").to_lowercase()),
                        }
                    }
                    KeyType::Other => {
                        cap_type = KeyCapType::Other;
                    }
                }
            }

            let is_non_modifier = self.non_modifier_keys.contains(&vk);
            if !is_non_modifier && let Some(mods) = KEYS_TO_MODS.get(vk) {
                button_state = KeyButtonData::Modifier {
                    modifier: *mods,
                    sticky: false.into(),
                };
            } else {
                button_state = KeyButtonData::Key {
                    vk,
                    pressed: false.into(),
                };
            }
        } else if let Some(macro_verbs) = self.macros.get(key) {
            button_state = KeyButtonData::Macro {
                verbs: key_events_for_macro(macro_verbs),
            };
        } else if let Some(exec_args) = self.exec_commands.get(key) {
            let mut iter = exec_args.iter().cloned();
            if let Some(program) = iter.next() {
                button_state = KeyButtonData::Exec {
                    program,
                    args: iter.by_ref().take_while(|arg| arg[..] != *"null").collect(),
                    release_program: iter.next(),
                    release_args: iter.collect(),
                };
            } else {
                log::error!("Keyboard: EXEC args empty for {key}");
                return None;
            }
        } else {
            log::error!("Unknown key: {key}");
            return None;
        }

        if label.is_empty() {
            label = self.label_for_key(key);
        }

        Some(KeyData {
            label,
            typed,
            button_state,
            cap_type,
        })
    }

    fn keymap_label(
        &self,
        keymap: &XkbKeymap,
        key: &str,
        vk: VirtualKey,
        modifier: KeyModifier,
    ) -> String {
        let label = keymap.label_for_key(vk, modifier);
        if label.is_empty() {
            let index = match modifier {
                SHIFT => 1,
                ALTGR => 2,
                _ => 0,
            };
            self.label_for_key(key)
                .into_iter()
                .nth(index)
                .unwrap_or_default()
        } else {
            label
        }
    }

    fn label_for_key(&self, key: &str) -> Vec<String> {
        if let Some(label) = self.labels.get(key) {
            return label.clone();
        }
        if key.is_empty() {
            return vec![];
        }
        if key.len() == 1 {
            return vec![key.to_string().to_lowercase()];
        }
        let mut key = key;
        if key.starts_with("KP_") {
            key = &key[3..];
        }
        if key.contains('_') {
            key = key.split('_').next().unwrap_or_else(|| {
                log::error!("keyboard.yaml: Key '{key}' must not start or end with '_'!");
                "???"
            });
        }
        vec![format!(
            "{}{}",
            key.chars().next().unwrap().to_uppercase(), // safe because we checked is_empty
            &key[1..].to_lowercase()
        )]
    }
}

fn key_events_for_macro(macro_verbs: &Vec<String>) -> Vec<(VirtualKey, bool)> {
    let mut key_events = vec![];
    for verb in macro_verbs {
        if let Some(caps) = MACRO_REGEX.captures(verb) {
            if let Ok(virtual_key) = VirtualKey::from_str(&caps[1]) {
                if let Some(state) = caps.get(2) {
                    if state.as_str() == "UP" {
                        key_events.push((virtual_key, false));
                    } else if state.as_str() == "DOWN" {
                        key_events.push((virtual_key, true));
                    } else {
                        log::error!(
                            "Unknown key state in macro: {}, looking for UP or DOWN.",
                            state.as_str()
                        );
                        return vec![];
                    }
                } else {
                    key_events.push((virtual_key, true));
                    key_events.push((virtual_key, false));
                }
            } else {
                log::error!("Unknown virtual key: {}", &caps[1]);
                return vec![];
            }
        }
    }
    key_events
}

pub(super) struct KeyData {
    pub(super) label: Vec<String>,
    /// What the key types per [`typed_index`] (keys that type characters, with a keymap).
    pub(super) typed: Option<Box<[String; 8]>>,
    pub(super) button_state: KeyButtonData,
    pub(super) cap_type: KeyCapType,
}

#[derive(Debug)]
pub enum KeyCapType {
    /// Label an SVG
    Special,
    /// Label is in center of keycap
    Letter,
    /// Label on the top
    /// AltGr symbol on bottom
    LetterAltGr,
    /// Primary symbol on bottom
    /// Shift symbol on top
    Symbol,
    /// Primary symbol on bottom-left
    /// Shift symbol on top-left
    /// AltGr symbol on bottom-right
    SymbolAltGr,
    /// Label has text in the center, e.g. Home
    Other,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlays::keyboard::label_shows;

    #[test]
    fn typed_table_pl() {
        let keymap = XkbKeymap::from_model_layout_variant(DEFAULT_XKB_MODEL, "pl", "").unwrap();
        let a = typed_table(&keymap, VirtualKey::A);
        assert_eq!(a[typed_index(0)], "a");
        assert_eq!(a[typed_index(SHIFT)], "A");
        assert_eq!(a[typed_index(CAPS_LOCK)], "A");
        assert_eq!(a[typed_index(SHIFT | CAPS_LOCK)], "a");
        assert_eq!(a[typed_index(ALTGR)], "ą");
        assert_eq!(a[typed_index(ALTGR | SHIFT)], "Ą");
        let n1 = typed_table(&keymap, VirtualKey::N1);
        assert_eq!(n1[typed_index(0)], "1");
        assert_eq!(n1[typed_index(SHIFT)], "!");
        assert_eq!(n1[typed_index(CAPS_LOCK)], "1");
        assert_eq!(typed_table(&keymap, VirtualKey::Tab)[0], "");
    }

    #[test]
    fn label_matching() {
        assert!(label_shows("A", "a"));
        assert!(label_shows("!", "!"));
        assert!(!label_shows("1", "!"));
        assert!(!label_shows("", ""));
    }
}
