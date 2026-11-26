use std::collections::HashMap;
use std::path::Path;

use noren_sdk::paths::module_config_path;
use noren_sdk::schema::{
    default_values_for_manifest, ConfigFormat, FieldDef, FieldGroup, FieldKind, FieldValue,
    ModuleManifest,
};
use noren_sdk::storage::{load_config_values, save_config_values};
use windows::core::{w, PCWSTR};
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, VK_BACK, VK_DOWN,
    VK_ESCAPE, VK_LEFT, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7,
    VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB,
    VK_UP,
};

const RUN_SUBKEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE: PCWSTR = w!("noren-notch");

fn field_bool(key: &str, label: &str, default_val: bool, description: Option<&str>) -> FieldDef {
    FieldDef {
        key: key.to_string(),
        label: label.to_string(),
        kind: FieldKind::Boolean,
        description: description.map(ToString::to_string),
        requires_running: false,
        default_bool: Some(default_val),
        default_number: None,
        default_text: None,
        min: None,
        max: None,
        step: None,
        choices: Vec::new(),
        nullable: false,
        placeholder: None,
        command: None,
    }
}

fn field_number(
    key: &str,
    label: &str,
    default_val: f64,
    min: f64,
    max: f64,
    step: f64,
    description: Option<&str>,
) -> FieldDef {
    FieldDef {
        key: key.to_string(),
        label: label.to_string(),
        kind: FieldKind::Number,
        description: description.map(ToString::to_string),
        requires_running: false,
        default_bool: None,
        default_number: Some(default_val),
        default_text: None,
        min: Some(min),
        max: Some(max),
        step: Some(step),
        choices: Vec::new(),
        nullable: false,
        placeholder: None,
        command: None,
    }
}

fn field_choice(
    key: &str,
    label: &str,
    choices: &[&str],
    default_val: &str,
    description: Option<&str>,
) -> FieldDef {
    FieldDef {
        key: key.to_string(),
        label: label.to_string(),
        kind: FieldKind::Choice,
        description: description.map(ToString::to_string),
        requires_running: false,
        default_bool: None,
        default_number: None,
        default_text: Some(default_val.to_string()),
        min: None,
        max: None,
        step: None,
        choices: choices.iter().map(|s| (*s).to_string()).collect(),
        nullable: false,
        placeholder: None,
        command: None,
    }
}

fn field_text(
    key: &str,
    label: &str,
    default_val: &str,
    placeholder: Option<&str>,
    description: Option<&str>,
) -> FieldDef {
    FieldDef {
        key: key.to_string(),
        label: label.to_string(),
        kind: FieldKind::Text,
        description: description.map(ToString::to_string),
        requires_running: false,
        default_bool: None,
        default_number: None,
        default_text: Some(default_val.to_string()),
        min: None,
        max: None,
        step: None,
        choices: Vec::new(),
        nullable: false,
        placeholder: placeholder.map(ToString::to_string),
        command: None,
    }
}

fn field_key_chord(
    key: &str,
    label: &str,
    default_val: &str,
    description: Option<&str>,
) -> FieldDef {
    FieldDef {
        key: key.to_string(),
        label: label.to_string(),
        kind: FieldKind::KeyChord,
        description: description.map(ToString::to_string),
        requires_running: false,
        default_bool: None,
        default_number: None,
        default_text: Some(default_val.to_string()),
        min: None,
        max: None,
        step: None,
        choices: Vec::new(),
        nullable: false,
        placeholder: Some("off (e.g. alt+n)".to_string()),
        command: None,
    }
}

fn field_action(key: &str, label: &str, command: &str, description: Option<&str>) -> FieldDef {
    FieldDef {
        key: key.to_string(),
        label: label.to_string(),
        kind: FieldKind::Action,
        description: description.map(ToString::to_string),
        requires_running: true,
        default_bool: None,
        default_number: None,
        default_text: None,
        min: None,
        max: None,
        step: None,
        choices: Vec::new(),
        nullable: false,
        placeholder: None,
        command: Some(command.to_string()),
    }
}

/// Declarative settings manifest installed into `%APPDATA%\Noren\manifests\notch.toml`.
pub fn build_notch_manifest() -> ModuleManifest {
    ModuleManifest {
        id: "notch".to_string(),
        name: "Notch".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        executable: std::env::current_exe()
            .ok()
            .map(|p| p.to_string_lossy().into_owned()),
        config_format: ConfigFormat::Toml,
        config_file: "config.toml".to_string(),
        groups: vec![
            FieldGroup {
                id: "trigger".to_string(),
                title: "Hot Edge & Trigger".to_string(),
                fields: vec![
                    field_number(
                        "hot_edge_width_pct",
                        "Hot-Edge Width (%)",
                        35.0,
                        15.0,
                        80.0,
                        5.0,
                        Some("Centered top-edge trigger width as a percentage of screen width."),
                    ),
                    field_number(
                        "edge_dwell_ms",
                        "Edge Dwell Delay (ms)",
                        180.0,
                        0.0,
                        600.0,
                        20.0,
                        Some("How long the cursor must rest on the top center edge before opening."),
                    ),
                    field_number(
                        "hide_delay_ms",
                        "Auto-Hide Delay (ms)",
                        380.0,
                        100.0,
                        1200.0,
                        20.0,
                        Some("Delay before sliding closed after the cursor leaves the notch."),
                    ),
                    field_key_chord(
                        "hotkey",
                        "Toggle Hotkey",
                        "",
                        Some("Optional global hotkey (e.g. alt+n). Leave empty or 'off' to disable."),
                    ),
                    field_action(
                        "open_notch",
                        "Open Notch Now",
                        "dashboard",
                        Some("Open the notch immediately on the Dashboard tab."),
                    ),
                ],
            },
            FieldGroup {
                id: "dashboard".to_string(),
                title: "Dashboard & Weather".to_string(),
                fields: vec![
                    field_bool(
                        "clock_24h",
                        "24-Hour Clock",
                        true,
                        Some("Use 24-hour time instead of 12-hour AM/PM."),
                    ),
                    field_text(
                        "weather_city",
                        "Weather City",
                        "",
                        Some("Auto-detect via IP when empty"),
                        Some("City name for Open-Meteo weather (leave empty for IP auto-detect)."),
                    ),
                    field_choice(
                        "weather_unit",
                        "Temperature Unit",
                        &["C", "F"],
                        "C",
                        Some("Display temperature in Celsius (°C) or Fahrenheit (°F)."),
                    ),
                ],
            },
            FieldGroup {
                id: "media".to_string(),
                title: "Media & Lyrics".to_string(),
                fields: vec![
                    field_bool(
                        "visualizer_enabled",
                        "Audio Visualizer",
                        true,
                        Some("Show WASAPI loopback 24-band spectrum visualizer while media plays."),
                    ),
                    field_bool(
                        "lyrics_enabled",
                        "Live Lyrics (LRCLIB)",
                        true,
                        Some("Fetch synced/plain lyrics from LRCLIB for the current track."),
                    ),
                ],
            },
            FieldGroup {
                id: "osd".to_string(),
                title: "Workspace OSD".to_string(),
                fields: vec![field_number(
                    "osd_duration_ms",
                    "Workspace OSD Duration (ms)",
                    1200.0,
                    400.0,
                    4000.0,
                    100.0,
                    Some("How long the compact Workspace OSD pill stays visible on switch."),
                )],
            },
        ],
        advanced_editors: Vec::new(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotchConfig {
    pub edge_dwell_ms: u32,
    pub hide_delay_ms: u32,
    pub hot_edge_width_pct: u32,
    pub clock_24h: bool,
    pub weather_city: String,
    pub weather_unit: String,
    pub visualizer_enabled: bool,
    pub lyrics_enabled: bool,
    pub osd_duration_ms: u32,
    pub hotkey: String,
}

impl Default for NotchConfig {
    fn default() -> Self {
        Self {
            edge_dwell_ms: 180,
            hide_delay_ms: 380,
            hot_edge_width_pct: 35,
            clock_24h: true,
            weather_city: String::new(),
            weather_unit: "C".to_string(),
            visualizer_enabled: true,
            lyrics_enabled: true,
            osd_duration_ms: 1200,
            hotkey: String::new(),
        }
    }
}

impl NotchConfig {
    pub fn from_values(vals: &HashMap<String, FieldValue>) -> Self {
        let mut cfg = Self::default();
        for (k, v) in vals {
            cfg.apply_field_update(k, v);
        }
        cfg
    }

    pub fn apply_field_update(&mut self, key: &str, value: &FieldValue) -> bool {
        match (key, value) {
            ("edge_dwell_ms", FieldValue::Number(n)) => {
                self.edge_dwell_ms = (*n as u32).clamp(0, 600);
                true
            }
            ("hide_delay_ms", FieldValue::Number(n)) => {
                self.hide_delay_ms = (*n as u32).clamp(100, 1200);
                true
            }
            ("hot_edge_width_pct", FieldValue::Number(n)) => {
                self.hot_edge_width_pct = (*n as u32).clamp(15, 80);
                true
            }
            ("clock_24h", FieldValue::Bool(b)) => {
                self.clock_24h = *b;
                true
            }
            ("weather_city", FieldValue::Text(s)) => {
                self.weather_city = s.trim().to_string();
                true
            }
            ("weather_unit", FieldValue::Text(s)) => {
                self.weather_unit = if s.trim().eq_ignore_ascii_case("F") {
                    "F".to_string()
                } else {
                    "C".to_string()
                };
                true
            }
            ("visualizer_enabled", FieldValue::Bool(b)) => {
                self.visualizer_enabled = *b;
                true
            }
            ("lyrics_enabled", FieldValue::Bool(b)) => {
                self.lyrics_enabled = *b;
                true
            }
            ("osd_duration_ms", FieldValue::Number(n)) => {
                self.osd_duration_ms = (*n as u32).clamp(400, 4000);
                true
            }
            ("hotkey", FieldValue::Text(s)) => {
                self.hotkey = s.trim().to_string();
                true
            }
            _ => false,
        }
    }

    #[allow(dead_code)]
    pub fn to_values(&self) -> HashMap<String, FieldValue> {
        let mut map = default_values_for_manifest(&build_notch_manifest());
        map.insert(
            "edge_dwell_ms".to_string(),
            FieldValue::Number(self.edge_dwell_ms as f64),
        );
        map.insert(
            "hide_delay_ms".to_string(),
            FieldValue::Number(self.hide_delay_ms as f64),
        );
        map.insert(
            "hot_edge_width_pct".to_string(),
            FieldValue::Number(self.hot_edge_width_pct as f64),
        );
        map.insert("clock_24h".to_string(), FieldValue::Bool(self.clock_24h));
        map.insert(
            "weather_city".to_string(),
            FieldValue::Text(self.weather_city.clone()),
        );
        map.insert(
            "weather_unit".to_string(),
            FieldValue::Text(self.weather_unit.clone()),
        );
        map.insert(
            "visualizer_enabled".to_string(),
            FieldValue::Bool(self.visualizer_enabled),
        );
        map.insert(
            "lyrics_enabled".to_string(),
            FieldValue::Bool(self.lyrics_enabled),
        );
        map.insert(
            "osd_duration_ms".to_string(),
            FieldValue::Number(self.osd_duration_ms as f64),
        );
        map.insert("hotkey".to_string(), FieldValue::Text(self.hotkey.clone()));
        map
    }

    pub fn load() -> Self {
        let manifest = build_notch_manifest();
        let path = module_config_path("notch", "config.toml");
        Self::load_from_path(&path, &manifest)
    }

    pub fn load_from_path(path: &Path, manifest: &ModuleManifest) -> Self {
        let vals = load_config_values(path, manifest)
            .unwrap_or_else(|_| default_values_for_manifest(manifest));
        Self::from_values(&vals)
    }

    #[allow(dead_code)]
    pub fn save(&self) -> Result<(), String> {
        let manifest = build_notch_manifest();
        let path = module_config_path("notch", "config.toml");
        save_config_values(&path, &manifest, &self.to_values()).map_err(|e| e.to_string())
    }

    pub fn apply_updates_at(
        path: &Path,
        manifest: &ModuleManifest,
        updates: HashMap<String, FieldValue>,
    ) -> Result<Self, String> {
        let mut vals = load_config_values(path, manifest).map_err(|e| e.to_string())?;
        for (k, v) in updates {
            vals.insert(k, v);
        }
        save_config_values(path, manifest, &vals).map_err(|e| e.to_string())?;
        Ok(Self::from_values(&vals))
    }
}

/// Parses a human-readable hotkey chord like `"alt+n"` into Win32 `RegisterHotKey` inputs.
pub fn parse_hotkey_chord(s: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let trimmed = s.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed == "off" || trimmed == "none" {
        return None;
    }

    let parts: Vec<&str> = trimmed
        .split('+')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() < 2 {
        return None;
    }

    let mut mods = HOT_KEY_MODIFIERS(0);
    for m in &parts[..parts.len() - 1] {
        match *m {
            "win" => mods |= MOD_WIN,
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            _ => return None,
        }
    }
    if mods == HOT_KEY_MODIFIERS(0) {
        return None;
    }

    let key = parts[parts.len() - 1];
    let vk: u32 = match key {
        "space" => VK_SPACE.0 as u32,
        "tab" => VK_TAB.0 as u32,
        "enter" | "return" => VK_RETURN.0 as u32,
        "esc" | "escape" => VK_ESCAPE.0 as u32,
        "backspace" | "back" => VK_BACK.0 as u32,
        "up" => VK_UP.0 as u32,
        "down" => VK_DOWN.0 as u32,
        "left" => VK_LEFT.0 as u32,
        "right" => VK_RIGHT.0 as u32,
        "/" | "slash" => VK_OEM_2.0 as u32,
        "\\" | "backslash" => VK_OEM_5.0 as u32,
        ";" => VK_OEM_1.0 as u32,
        "'" => VK_OEM_7.0 as u32,
        "," => VK_OEM_COMMA.0 as u32,
        "." => VK_OEM_PERIOD.0 as u32,
        "[" => VK_OEM_4.0 as u32,
        "]" => VK_OEM_6.0 as u32,
        "-" => VK_OEM_MINUS.0 as u32,
        "=" => VK_OEM_PLUS.0 as u32,
        "`" => VK_OEM_3.0 as u32,
        s if s.len() == 1 => {
            let b = s.as_bytes()[0];
            if b.is_ascii_lowercase() {
                b.to_ascii_uppercase() as u32
            } else if b.is_ascii_digit() {
                b as u32
            } else {
                return None;
            }
        }
        s if s.starts_with('f') => {
            let num: u32 = s[1..].parse().ok()?;
            if (1..=12).contains(&num) {
                0x70 + (num - 1)
            } else {
                return None;
            }
        }
        _ => return None,
    };

    Some((mods | MOD_NOREPEAT, vk))
}

pub fn autostart_enabled() -> bool {
    let mut size: u32 = 0;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            RUN_VALUE,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
    };
    status.is_ok() && size > 2
}

pub fn set_autostart(enabled: bool) -> Result<(), String> {
    if enabled {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let quoted = format!("\"{}\"", exe.display());
        let wide: Vec<u16> = quoted.encode_utf16().chain(Some(0)).collect();
        let bytes_len = (wide.len() * std::mem::size_of::<u16>()) as u32;
        let status = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_SUBKEY,
                RUN_VALUE,
                REG_SZ.0,
                Some(wide.as_ptr().cast()),
                bytes_len,
            )
        };
        if status.is_err() {
            return Err(format!("RegSetKeyValueW failed: {status:?}"));
        }
    } else {
        let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_SUBKEY, RUN_VALUE) };
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn manifest_and_config_roundtrip() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("noren_notch_cfg_test_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("config.toml");

        let manifest = build_notch_manifest();
        assert_eq!(manifest.id, "notch");
        assert_eq!(manifest.config_format, ConfigFormat::Toml);
        let toml_str = toml::to_string_pretty(&manifest).unwrap();
        let parsed: ModuleManifest = toml::from_str(&toml_str).unwrap();
        assert_eq!(parsed.id, "notch");

        let mut updates = HashMap::new();
        updates.insert("edge_dwell_ms".to_string(), FieldValue::Number(240.0));
        updates.insert("hide_delay_ms".to_string(), FieldValue::Number(500.0));
        updates.insert("hot_edge_width_pct".to_string(), FieldValue::Number(45.0));
        updates.insert("clock_24h".to_string(), FieldValue::Bool(false));
        updates.insert(
            "weather_city".to_string(),
            FieldValue::Text("Tokyo".to_string()),
        );
        updates.insert("weather_unit".to_string(), FieldValue::Text("F".to_string()));
        updates.insert("visualizer_enabled".to_string(), FieldValue::Bool(false));
        updates.insert("lyrics_enabled".to_string(), FieldValue::Bool(true));
        updates.insert("osd_duration_ms".to_string(), FieldValue::Number(1600.0));
        updates.insert("hotkey".to_string(), FieldValue::Text("alt+n".to_string()));

        let applied = NotchConfig::apply_updates_at(&cfg_path, &manifest, updates).unwrap();
        assert_eq!(applied.edge_dwell_ms, 240);
        assert_eq!(applied.hide_delay_ms, 500);
        assert_eq!(applied.hot_edge_width_pct, 45);
        assert!(!applied.clock_24h);
        assert_eq!(applied.weather_city, "Tokyo");
        assert_eq!(applied.weather_unit, "F");
        assert!(!applied.visualizer_enabled);
        assert!(applied.lyrics_enabled);
        assert_eq!(applied.osd_duration_ms, 1600);
        assert_eq!(applied.hotkey, "alt+n");

        let reloaded = NotchConfig::load_from_path(&cfg_path, &manifest);
        assert_eq!(reloaded, applied);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_hotkey_chord_cases() {
        let (mods, vk) = parse_hotkey_chord("alt+n").unwrap();
        assert_eq!(mods, MOD_ALT | MOD_NOREPEAT);
        assert_eq!(vk, b'N' as u32);

        let (mods2, vk2) = parse_hotkey_chord("Ctrl + Shift + F9").unwrap();
        assert_eq!(mods2, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT);
        assert_eq!(vk2, 0x78);

        assert!(parse_hotkey_chord("").is_none());
        assert!(parse_hotkey_chord("off").is_none());
        assert!(parse_hotkey_chord("none").is_none());
        assert!(parse_hotkey_chord("n").is_none());
    }
}
