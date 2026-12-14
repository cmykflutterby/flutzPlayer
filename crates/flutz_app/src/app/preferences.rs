use super::decoded_peq::{
    default_decoded_peq_preset, load_builtin_decoded_peq_preset,
    normalize_default_decoded_peq_preset,
};
use super::*;
use flutz_chiptune::{
    BoardProfile, ChiptuneMaster, MasterDefaults, Region, RenderMode, MIN_SILENCE_TIMEOUT_MS,
};

#[derive(Debug, Clone, PartialEq)]
pub(super) struct PeqEditState {
    pub(super) preset: PeqPresetFile,
    pub(super) source: PeqConfigSource,
    pub(super) preset_path: Option<PathBuf>,
    pub(super) dirty: bool,
}

impl Default for PeqEditState {
    fn default() -> Self {
        Self {
            preset: default_decoded_peq_preset(48_000, 2),
            source: PeqConfigSource::Inactive,
            preset_path: None,
            dirty: false,
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum PeqConfigSource {
    Inactive,
    Wrapper,
    Default,
    PresetFile,
    BuiltInPreset,
}

impl PeqConfigSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Inactive => "No decoded audio",
            Self::Wrapper => "Embedded",
            Self::Default => "Default",
            Self::PresetFile => "Preset file",
            Self::BuiltInPreset => "Built-in preset",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(super) struct DecodedAudioPeqPreferences {
    #[serde(default)]
    pub(super) bypass: bool,
    #[serde(default = "default_preferences_default_peq_preset")]
    pub(super) default_preset: PeqPresetFile,
}

impl Default for DecodedAudioPeqPreferences {
    fn default() -> Self {
        Self {
            bypass: false,
            default_preset: default_preferences_default_peq_preset(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(super) struct WindowViewPrefs {
    #[serde(default)]
    pub(super) playlist_open: bool,
    #[serde(default)]
    pub(super) metadata_open: bool,
    #[serde(default)]
    pub(super) playlist_position: Option<[f32; 2]>,
    #[serde(default)]
    pub(super) playlist_size: Option<[f32; 2]>,
    #[serde(default)]
    pub(super) metadata_position: Option<[f32; 2]>,
    #[serde(default)]
    pub(super) metadata_size: Option<[f32; 2]>,
}

impl Default for WindowViewPrefs {
    fn default() -> Self {
        Self {
            playlist_open: false,
            metadata_open: false,
            playlist_position: None,
            playlist_size: None,
            metadata_position: None,
            metadata_size: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(super) struct PreferencesFile {
    #[serde(default = "default_preferences_default_preset_id")]
    pub(super) default_preset_id: String,
    #[serde(default)]
    pub(super) decoded_audio_peq: DecodedAudioPeqPreferences,
    #[serde(default)]
    pub(super) window: WindowViewPrefs,
    #[serde(default)]
    pub(super) playlist: PlaylistPreferences,
    #[serde(default)]
    pub(super) chiptune: ChiptunePreferences,
}

/// `[playlist]` keys. Values stay as written; unrecognised ones use the code default.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub(super) struct PlaylistPreferences {
    #[serde(default, deserialize_with = "lenient_string")]
    pub(super) repeat_mode: Option<String>,
}

/// `[chiptune]` keys for NSF, NSFe and FNS files. Every field is `Some` after
/// [`FlutzDesktopApp::normalize_preferences`]; missing or unreadable values take the code
/// defaults, numbers are clamped, and unrecognised words are kept as written but read as the
/// default.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub(super) struct ChiptunePreferences {
    #[serde(default, deserialize_with = "lenient_string")]
    pub(super) render_mode: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    pub(super) filter_profile: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    pub(super) native_region: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    pub(super) region: Option<String>,
    #[serde(default, deserialize_with = "lenient_integer")]
    pub(super) default_track_length_ms: Option<i64>,
    #[serde(default, deserialize_with = "lenient_string")]
    pub(super) loop_style: Option<String>,
    #[serde(default, deserialize_with = "lenient_integer")]
    pub(super) loop_iterations: Option<i64>,
    #[serde(default, deserialize_with = "lenient_integer")]
    pub(super) silence_timeout_ms: Option<i64>,
    #[serde(default)]
    pub(super) enhanced_master: ChiptuneMasterPreferences,
    #[serde(default)]
    pub(super) authentic_master: ChiptuneMasterPreferences,
}

/// `[chiptune.enhanced_master]` / `[chiptune.authentic_master]`: the master section a render
/// mode starts with and the mixer `HW` button returns to.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub(super) struct ChiptuneMasterPreferences {
    #[serde(default, deserialize_with = "lenient_float")]
    pub(super) volume_db: Option<f64>,
    #[serde(default, deserialize_with = "lenient_float")]
    pub(super) pan: Option<f64>,
    #[serde(default, deserialize_with = "lenient_float")]
    pub(super) reverb: Option<f64>,
    #[serde(default, deserialize_with = "lenient_float")]
    pub(super) chorus: Option<f64>,
    #[serde(default, deserialize_with = "lenient_float")]
    pub(super) eq_low_db: Option<f64>,
    #[serde(default, deserialize_with = "lenient_float")]
    pub(super) eq_mid_db: Option<f64>,
    #[serde(default, deserialize_with = "lenient_float")]
    pub(super) eq_high_db: Option<f64>,
    #[serde(default, deserialize_with = "lenient_bool")]
    pub(super) limiter_enabled: Option<bool>,
    #[serde(default, deserialize_with = "lenient_float")]
    pub(super) limiter_amount: Option<f64>,
}

const TRACK_LENGTH_MS_RANGE: (i64, i64) = (1_000, 3_600_000);
const LOOP_ITERATIONS_RANGE: (i64, i64) = (1, 255);
const MASTER_PAN_RANGE: (f64, f64) = (-1.0, 1.0);
const MASTER_FX_RANGE: (f64, f64) = (0.0, 100.0);
const MASTER_EQ_RANGE: (f64, f64) = (-24.0, 24.0);
const MASTER_LIMITER_RANGE: (f64, f64) = (0.0, 0.95);

fn master_volume_range() -> (f64, f64) {
    (-60.0, f64::from(MASTER_VOLUME_MAX_DB))
}

fn table_of<T: Serialize>(value: &T) -> toml::Table {
    match toml::Value::try_from(value) {
        Ok(toml::Value::Table(table)) => table,
        _ => toml::Table::new(),
    }
}

fn sub_table(table: &toml::Table, key: &str) -> toml::Table {
    match table.get(key) {
        Some(toml::Value::Table(table)) => table.clone(),
        _ => toml::Table::new(),
    }
}

/// True when the file lacks a key the normalised preferences would write.
fn preferences_missing_keys(preferences: &PreferencesFile, existing: &toml::Table) -> bool {
    fn missing(expected: &toml::Table, actual: &toml::Table) -> bool {
        expected
            .iter()
            .any(|(key, value)| match (value, actual.get(key)) {
                (_, None) => true,
                (toml::Value::Table(expected), Some(toml::Value::Table(actual))) => {
                    missing(expected, actual)
                }
                (toml::Value::Array(expected), Some(toml::Value::Array(actual))) => {
                    expected.iter().zip(actual).any(|pair| match pair {
                        (toml::Value::Table(expected), toml::Value::Table(actual)) => {
                            missing(expected, actual)
                        }
                        _ => false,
                    })
                }
                _ => false,
            })
    }
    missing(&table_of(preferences), existing)
}

/// Builds the commented ini text.
#[derive(Default)]
struct IniWriter {
    text: String,
}

impl IniWriter {
    fn comment(&mut self, line: &str) {
        self.text.push_str("# ");
        self.text.push_str(line);
        self.text.push('\n');
    }

    fn blank(&mut self) {
        self.text.push('\n');
    }

    fn section(&mut self, name: &str, lines: &[&str]) {
        for line in lines {
            self.comment(line);
        }
        self.text.push('[');
        self.text.push_str(name);
        self.text.push_str("]\n\n");
    }

    fn key_value<S: AsRef<str>>(
        &mut self,
        lines: &[S],
        key: &str,
        value: &toml::Value,
        default: &toml::Value,
    ) {
        for line in lines {
            self.comment(line.as_ref());
        }
        self.comment(&format!("Default: {default}"));
        self.text.push_str(&format!("{key} = {value}\n\n"));
    }

    fn table_key<S: AsRef<str>>(
        &mut self,
        lines: &[S],
        table: &toml::Table,
        defaults: &toml::Table,
        key: &str,
    ) {
        if let Some(default) = defaults.get(key) {
            self.key_value(lines, key, table.get(key).unwrap_or(default), default);
        }
    }

    fn optional_table_key(&mut self, lines: &[&str], table: &toml::Table, key: &str) {
        if let Some(value) = table.get(key) {
            for line in lines {
                self.comment(line);
            }
            self.text.push_str(&format!("{key} = {value}\n\n"));
        }
    }

    fn raw(&mut self, text: &str) {
        self.text.push_str(text);
    }

    fn finish(self) -> String {
        self.text
    }
}

fn lenient_string<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error> {
    Ok(match toml::Value::deserialize(deserializer)? {
        toml::Value::String(value) => Some(value),
        _ => None,
    })
}

fn lenient_integer<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<i64>, D::Error> {
    Ok(match toml::Value::deserialize(deserializer)? {
        toml::Value::Integer(value) => Some(value),
        toml::Value::Float(value) if value.is_finite() => Some(value.round() as i64),
        toml::Value::String(text) => {
            let text = text.trim();
            text.parse::<i64>().ok().or_else(|| {
                text.parse::<f64>()
                    .ok()
                    .filter(|value| value.is_finite())
                    .map(|value| value.round() as i64)
            })
        }
        _ => None,
    })
}

fn lenient_float<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<f64>, D::Error> {
    Ok(match toml::Value::deserialize(deserializer)? {
        toml::Value::Integer(value) => Some(value as f64),
        toml::Value::Float(value) => Some(value),
        toml::Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
    .filter(|value| value.is_finite()))
}

fn lenient_bool<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<bool>, D::Error> {
    Ok(match toml::Value::deserialize(deserializer)? {
        toml::Value::Boolean(value) => Some(value),
        toml::Value::Integer(value) => Some(value != 0),
        toml::Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => Some(true),
            "false" | "no" | "off" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    })
}

pub(super) fn render_mode_ini_str(mode: RenderMode) -> &'static str {
    match mode {
        RenderMode::Authentic => "authentic",
        RenderMode::Enhanced => "enhanced",
    }
}

fn render_mode_from_ini(value: &str) -> Option<RenderMode> {
    match value.trim().to_ascii_lowercase().as_str() {
        "authentic" => Some(RenderMode::Authentic),
        "enhanced" => Some(RenderMode::Enhanced),
        _ => None,
    }
}

pub(super) fn board_ini_str(board: BoardProfile) -> &'static str {
    match board {
        BoardProfile::Famicom => "famicom",
        BoardProfile::Nes001 => "nes-001",
        BoardProfile::Raw => "raw",
    }
}

fn board_from_ini(value: &str) -> Option<BoardProfile> {
    match value.trim().to_ascii_lowercase().as_str() {
        "famicom" => Some(BoardProfile::Famicom),
        "nes-001" | "nes001" | "nes_001" => Some(BoardProfile::Nes001),
        "raw" => Some(BoardProfile::Raw),
        _ => None,
    }
}

pub(super) fn region_ini_str(region: Region) -> &'static str {
    match region {
        Region::Ntsc => "ntsc",
        Region::Pal => "pal",
    }
}

fn region_from_ini(value: &str) -> Option<Region> {
    match value.trim().to_ascii_lowercase().as_str() {
        "ntsc" => Some(Region::Ntsc),
        "pal" => Some(Region::Pal),
        _ => None,
    }
}

/// `region` key spelling: `native`, or a forced region.
fn region_policy_ini_str(defaults: &ChiptuneOpenDefaults) -> &'static str {
    if defaults.region_follows_file {
        "native"
    } else {
        region_ini_str(defaults.region)
    }
}

pub(super) fn repeat_mode_ini_str(mode: PlaylistRepeatMode) -> &'static str {
    match mode {
        PlaylistRepeatMode::Off => "off",
        PlaylistRepeatMode::Track => "track",
        PlaylistRepeatMode::Playlist => "playlist",
    }
}

fn repeat_mode_from_ini(value: &str) -> Option<PlaylistRepeatMode> {
    match value.trim().to_ascii_lowercase().as_str() {
        "off" => Some(PlaylistRepeatMode::Off),
        "track" => Some(PlaylistRepeatMode::Track),
        "playlist" => Some(PlaylistRepeatMode::Playlist),
        _ => None,
    }
}

fn clamp_integer(value: Option<i64>, default: i64, (min, max): (i64, i64)) -> Option<i64> {
    Some(value.unwrap_or(default).clamp(min, max))
}

fn clamp_float(value: Option<f64>, default: f64, (min, max): (f64, f64)) -> Option<f64> {
    Some(value.unwrap_or(default).clamp(min, max))
}

impl PlaylistPreferences {
    fn normalize(&mut self) {
        self.repeat_mode.get_or_insert_with(|| {
            repeat_mode_ini_str(PlaylistState::default().repeat_mode).to_owned()
        });
    }

    pub(super) fn repeat_mode(&self) -> PlaylistRepeatMode {
        self.repeat_mode
            .as_deref()
            .and_then(repeat_mode_from_ini)
            .unwrap_or(PlaylistState::default().repeat_mode)
    }
}

impl ChiptuneMasterPreferences {
    fn normalize(&mut self, default: ChiptuneMaster) {
        let controls = default.controls;
        self.volume_db = clamp_float(self.volume_db, controls.volume_db, master_volume_range());
        self.pan = clamp_float(self.pan, default.pan, MASTER_PAN_RANGE);
        self.reverb = clamp_float(self.reverb, controls.reverb, MASTER_FX_RANGE);
        self.chorus = clamp_float(self.chorus, controls.chorus, MASTER_FX_RANGE);
        self.eq_low_db = clamp_float(self.eq_low_db, controls.eq_low_db, MASTER_EQ_RANGE);
        self.eq_mid_db = clamp_float(self.eq_mid_db, controls.eq_mid_db, MASTER_EQ_RANGE);
        self.eq_high_db = clamp_float(self.eq_high_db, controls.eq_high_db, MASTER_EQ_RANGE);
        self.limiter_enabled.get_or_insert(controls.limiter.enabled);
        self.limiter_amount = clamp_float(
            self.limiter_amount,
            controls.limiter.amount,
            MASTER_LIMITER_RANGE,
        );
    }

    /// The master these keys describe; fields not in the ini keep `default`'s values.
    fn master(&self, default: ChiptuneMaster) -> ChiptuneMaster {
        let mut master = default;
        let controls = &mut master.controls;
        controls.volume_db = self.volume_db.unwrap_or(controls.volume_db);
        master.pan = self.pan.unwrap_or(default.pan);
        controls.reverb = self.reverb.unwrap_or(controls.reverb);
        controls.chorus = self.chorus.unwrap_or(controls.chorus);
        controls.eq_low_db = self.eq_low_db.unwrap_or(controls.eq_low_db);
        controls.eq_mid_db = self.eq_mid_db.unwrap_or(controls.eq_mid_db);
        controls.eq_high_db = self.eq_high_db.unwrap_or(controls.eq_high_db);
        controls.limiter.enabled = self.limiter_enabled.unwrap_or(controls.limiter.enabled);
        controls.limiter.amount = self.limiter_amount.unwrap_or(controls.limiter.amount);
        master
    }
}

impl ChiptunePreferences {
    fn normalize(&mut self) {
        let open = ChiptuneOpenDefaults::default();
        let looping = ChiptuneLoopDefaults::default();
        self.render_mode
            .get_or_insert_with(|| render_mode_ini_str(open.render_mode).to_owned());
        self.filter_profile
            .get_or_insert_with(|| board_ini_str(open.board).to_owned());
        self.native_region
            .get_or_insert_with(|| region_ini_str(open.region).to_owned());
        self.region
            .get_or_insert_with(|| region_policy_ini_str(&open).to_owned());
        self.default_track_length_ms = clamp_integer(
            self.default_track_length_ms,
            i64::try_from(open.track_length_ms).unwrap_or(i64::MAX),
            TRACK_LENGTH_MS_RANGE,
        );
        self.loop_style
            .get_or_insert_with(|| looping.style.as_ini_str().to_owned());
        self.loop_iterations = clamp_integer(
            self.loop_iterations,
            i64::from(looping.iterations),
            LOOP_ITERATIONS_RANGE,
        );
        self.silence_timeout_ms = clamp_integer(
            self.silence_timeout_ms,
            i64::from(looping.silence_timeout_ms),
            (0, i64::from(CHIPTUNE_SILENCE_TIMEOUT_MAX_MS)),
        )
        .map(|value| {
            if value == 0 {
                0
            } else {
                value.max(i64::from(MIN_SILENCE_TIMEOUT_MS))
            }
        });
        self.enhanced_master
            .normalize(open.master_defaults.enhanced);
        self.authentic_master
            .normalize(open.master_defaults.authentic);
    }

    pub(super) fn open_defaults(&self) -> ChiptuneOpenDefaults {
        let defaults = ChiptuneOpenDefaults::default();
        let native_region = self
            .native_region
            .as_deref()
            .and_then(region_from_ini)
            .unwrap_or(defaults.region);
        let forced_region = self.region.as_deref().and_then(region_from_ini);
        let follows_file = match self.region.as_deref().map(str::trim) {
            Some(value) if value.eq_ignore_ascii_case("native") => true,
            _ if forced_region.is_some() => false,
            _ => defaults.region_follows_file,
        };
        ChiptuneOpenDefaults {
            render_mode: self
                .render_mode
                .as_deref()
                .and_then(render_mode_from_ini)
                .unwrap_or(defaults.render_mode),
            board: self
                .filter_profile
                .as_deref()
                .and_then(board_from_ini)
                .unwrap_or(defaults.board),
            region: forced_region.unwrap_or(native_region),
            region_follows_file: follows_file,
            track_length_ms: self
                .default_track_length_ms
                .and_then(|value| u64::try_from(value).ok())
                .unwrap_or(defaults.track_length_ms),
            master_defaults: MasterDefaults {
                authentic: self
                    .authentic_master
                    .master(defaults.master_defaults.authentic),
                enhanced: self
                    .enhanced_master
                    .master(defaults.master_defaults.enhanced),
            },
        }
    }

    pub(super) fn loop_defaults(&self) -> ChiptuneLoopDefaults {
        let defaults = ChiptuneLoopDefaults::default();
        ChiptuneLoopDefaults {
            style: self
                .loop_style
                .as_deref()
                .and_then(ChiptuneLoopStyle::from_ini_str)
                .unwrap_or(defaults.style),
            iterations: self
                .loop_iterations
                .and_then(|value| u8::try_from(value).ok())
                .unwrap_or(defaults.iterations),
            silence_timeout_ms: self
                .silence_timeout_ms
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or(defaults.silence_timeout_ms),
        }
    }
}

pub(super) struct LoadedPreferences {
    pub(super) preferences: PreferencesFile,
    pub(super) warning: Option<PreferencesWarning>,
    pub(super) save_blocked: Option<PreferencesWarning>,
}

#[derive(Clone)]
pub(super) struct PreferencesWarning {
    pub(super) status: &'static str,
    pub(super) detail: String,
}

impl Default for PreferencesFile {
    fn default() -> Self {
        Self {
            default_preset_id: default_preferences_default_preset_id(),
            decoded_audio_peq: DecodedAudioPeqPreferences::default(),
            window: WindowViewPrefs::default(),
            playlist: PlaylistPreferences::default(),
            chiptune: ChiptunePreferences::default(),
        }
    }
}

pub(super) fn default_preferences_default_preset_id() -> String {
    default_preset_set().default_preset().id.to_owned()
}

pub(super) fn default_preferences_default_peq_preset() -> PeqPresetFile {
    normalize_default_decoded_peq_preset(load_builtin_decoded_peq_preset("Default"))
}

impl FlutzDesktopApp {
    pub(super) fn load_or_create_preferences_from_data_dir(
        data_dir: &Path,
        preset_set: &'static PresetSet,
    ) -> LoadedPreferences {
        let path = data_dir.join(Self::preferences_file_name());
        let mut warnings = Vec::new();
        let writable = match flutz_fs_sdl3::ensure_writable_directory(data_dir) {
            Ok(()) => true,
            Err(error) => {
                warnings.push(Self::preferences_write_error(&path, &error));
                false
            }
        };
        let mut save_blocked = None;
        // `None` means no file exists; `Some(table)` holds the keys the file already has.
        let (preferences, existing_keys) = match fs::read_to_string(&path) {
            Ok(text) => match toml::from_str::<toml::Table>(&text).and_then(|table| {
                let preferences =
                    toml::Value::Table(table.clone()).try_into::<PreferencesFile>()?;
                Ok((preferences, table))
            }) {
                Ok((preferences, table)) => (preferences, Some(table)),
                Err(error) => {
                    let warning = PreferencesWarning {
                        status: "Invalid preferences.ini; defaults loaded, file kept",
                        detail: format!(
                            "Could not parse preferences at {}: {error}\nDefault settings are being used. The file is left unchanged and nothing is saved this session; fix or delete it and restart the app.",
                            path.display()
                        ),
                    };
                    warnings.push(warning.clone());
                    save_blocked = Some(warning);
                    (PreferencesFile::default(), Some(toml::Table::new()))
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                (PreferencesFile::default(), None)
            }
            Err(error) => {
                let warning = PreferencesWarning {
                    status: "Cannot read preferences.ini; fix access and restart",
                    detail: format!(
                        "Could not read preferences at {}: {error}\nDefault settings are being used. Existing preferences will not be overwritten; fix access and restart the app.",
                        path.display()
                    ),
                };
                warnings.push(warning.clone());
                save_blocked = Some(warning);
                (PreferencesFile::default(), Some(toml::Table::new()))
            }
        };
        let preferences = Self::normalize_preferences(preferences);
        // Startup writes only a missing file or one missing keys; runtime saves rewrite it whole.
        let needs_write = match &existing_keys {
            None => true,
            Some(table) => preferences_missing_keys(&preferences, table),
        };
        if writable && save_blocked.is_none() && needs_write {
            let rendered = Self::render_preferences_file(&preferences, preset_set);
            if let Err(error) = flutz_fs_sdl3::atomic_write(&path, rendered.as_bytes()) {
                warnings.push(Self::preferences_write_error(&path, &error));
            }
        }
        let warning = if warnings.is_empty() {
            None
        } else {
            let status = save_blocked
                .as_ref()
                .map_or(warnings[0].status, |warning| warning.status);
            Some(PreferencesWarning {
                status,
                detail: warnings
                    .into_iter()
                    .map(|warning| warning.detail)
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            })
        };
        LoadedPreferences {
            preferences,
            warning,
            save_blocked,
        }
    }

    pub(super) fn preferences_file_name() -> &'static str {
        "preferences.ini"
    }

    pub(super) fn preferences_path(&self) -> PathBuf {
        self.data_dir.join(Self::preferences_file_name())
    }

    pub(super) fn render_preferences_file(
        preferences: &PreferencesFile,
        preset_set: &'static PresetSet,
    ) -> String {
        let defaults = Self::normalize_preferences(PreferencesFile::default());
        let mut out = IniWriter::default();
        out.comment("flutzPlayer preferences (TOML format).");
        out.comment("Each setting has a comment above it giving its meaning, allowed values and");
        out.comment("default. Saving a setting from inside the app rewrites this whole file, so");
        out.comment("comments and keys you add by hand are not kept. A missing key is added back");
        out.comment("with its default at the next start. A value the app can't read is left as");
        out.comment("written and the default is used instead.");
        out.blank();

        let mut preset_lines = vec![
            "Multifont preset used when opening plain MIDI files.".to_owned(),
            "Available preset ids:".to_owned(),
        ];
        preset_lines.extend(
            preset_set
                .presets
                .iter()
                .map(|preset| format!("- {} ({})", preset.id, preset.display_name)),
        );
        out.key_value(
            &preset_lines,
            "default_preset_id",
            &toml::Value::String(preferences.default_preset_id.clone()),
            &toml::Value::String(defaults.default_preset_id.clone()),
        );

        out.section(
            "window",
            &["Window layout. The app saves these when you open, close, move or resize a window."],
        );
        let window = table_of(&preferences.window);
        let window_defaults = table_of(&defaults.window);
        for (key, text) in [
            (
                "playlist_open",
                "Playlist window open at startup: true or false.",
            ),
            (
                "metadata_open",
                "Metadata window open at startup: true or false.",
            ),
        ] {
            out.table_key(&[text], &window, &window_defaults, key);
        }
        for (key, text) in [
            (
                "playlist_position",
                "Playlist window position [x, y], in points.",
            ),
            (
                "playlist_size",
                "Playlist window size [width, height], in points.",
            ),
            (
                "metadata_position",
                "Metadata window position [x, y], in points.",
            ),
            (
                "metadata_size",
                "Metadata window size [width, height], in points.",
            ),
        ] {
            out.optional_table_key(
                &[
                    text,
                    "Not written until the window is moved or resized; delete it to reset.",
                ],
                &window,
                key,
            );
        }

        out.section("playlist", &["Playlist behaviour."]);
        let playlist = table_of(&preferences.playlist);
        let playlist_defaults = table_of(&defaults.playlist);
        out.table_key(
            &[
                "Repeat mode a new playlist starts with: \"playlist\" (repeat the whole list),",
                "\"track\" (repeat the current item) or \"off\" (stop at the end of the list).",
                "Saved .fplist playlists keep their own repeat mode.",
            ],
            &playlist,
            &playlist_defaults,
            "repeat_mode",
        );

        out.section(
            "chiptune",
            &["NES and Famicom music: NSF, NSFe and FNS (FamiStudio) files."],
        );
        let chiptune = table_of(&preferences.chiptune);
        let chiptune_defaults = table_of(&defaults.chiptune);
        let (track_min, track_max) = TRACK_LENGTH_MS_RANGE;
        let (loop_min, loop_max) = LOOP_ITERATIONS_RANGE;
        let track_length_range = format!("Range {track_min}-{track_max}.");
        let loop_range = format!("Range {loop_min}-{loop_max}.");
        let silence_range =
            format!("Range 0 (off) or {MIN_SILENCE_TIMEOUT_MS}-{CHIPTUNE_SILENCE_TIMEOUT_MAX_MS}.");
        let chiptune_keys: [(&str, Vec<&str>); 8] = [
            (
                "render_mode",
                vec![
                    "Render mode a file opens in:",
                    "\"authentic\" (stepped output from the original chips, mixed like the hardware)",
                    "or \"enhanced\" (smooth tone generators through the flutz mixer).",
                ],
            ),
            (
                "filter_profile",
                vec![
                    "Console output filter used in authentic mode: \"famicom\", \"nes-001\" (front-loading",
                    "NES) or \"raw\" (no console filtering).",
                ],
            ),
            (
                "native_region",
                vec![
                    "Your console region: \"ntsc\" or \"pal\". Used when region = \"native\" and a file",
                    "declares both regions or neither.",
                ],
            ),
            (
                "region",
                vec![
                    "Playback region: \"native\" (the one region the file declares; Dendy plays as PAL),",
                    "\"ntsc\" or \"pal\" (always play in that region).",
                ],
            ),
            (
                "default_track_length_ms",
                vec![
                    "Length in milliseconds used for a subsong whose length the file doesn't give.",
                    &track_length_range,
                ],
            ),
            (
                "loop_style",
                vec![
                    "How a looping subsong repeats before moving on: \"fixed\" (loop_iterations",
                    "times), \"infinite\" (until you skip) or \"none\" (play once).",
                ],
            ),
            (
                "loop_iterations",
                vec!["Number of loops when loop_style = \"fixed\".", &loop_range],
            ),
            (
                "silence_timeout_ms",
                vec![
                    "A subsong ends after this many milliseconds of continuous silence, once it",
                    "has made sound. 0 turns this off.",
                    &silence_range,
                ],
            ),
        ];
        for (key, lines) in &chiptune_keys {
            out.table_key(lines, &chiptune, &chiptune_defaults, key);
        }

        let (volume_min, volume_max) = master_volume_range();
        let volume_range = format!("Master volume in dB, {volume_min} to {volume_max}.");
        for (mode_key, mode_name) in [
            ("enhanced_master", "Enhanced"),
            ("authentic_master", "Authentic"),
        ] {
            let header = format!(
                "Master section {mode_name} mode starts with. The mixer's HW button returns to these values."
            );
            out.section(&format!("chiptune.{mode_key}"), &[&header]);
            let master = sub_table(&chiptune, mode_key);
            let master_defaults = sub_table(&chiptune_defaults, mode_key);
            for (key, text) in [
                ("volume_db", volume_range.as_str()),
                ("pan", "Master pan, -1 (left) to 1 (right)."),
                ("reverb", "Reverb amount in percent, 0 to 100."),
                ("chorus", "Chorus amount in percent, 0 to 100."),
                ("eq_low_db", "Low EQ band gain in dB, -24 to 24."),
                ("eq_mid_db", "Mid EQ band gain in dB, -24 to 24."),
                ("eq_high_db", "High EQ band gain in dB, -24 to 24."),
                ("limiter_enabled", "Output limiter on: true or false."),
                ("limiter_amount", "Limiter amount, 0 to 0.95."),
            ] {
                out.table_key(&[text], &master, &master_defaults, key);
            }
        }

        out.section(
            "decoded_audio_peq",
            &["Parametric EQ for decoded audio (MP3, FLAC, Ogg, WAV and similar)."],
        );
        let peq = table_of(&preferences.decoded_audio_peq);
        let peq_defaults = table_of(&defaults.decoded_audio_peq);
        out.table_key(
            &["Global Bypass EQ toggle: true or false."],
            &peq,
            &peq_defaults,
            "bypass",
        );
        out.comment("decoded_audio_peq.default_preset: the default decoded-audio EQ, saved by the");
        out.comment(
            "PEQ editor. Band filter_type is \"bell\", \"low-shelf\" or \"high-shelf\"; band",
        );
        out.comment("bandwidth.mode is \"q\" or \"octaves\". channel_layout is \"interleaved\" or \"planar\".");
        #[derive(Serialize)]
        struct PeqPresetSection<'a> {
            decoded_audio_peq: PeqPresetWrapper<'a>,
        }
        #[derive(Serialize)]
        struct PeqPresetWrapper<'a> {
            default_preset: &'a PeqPresetFile,
        }
        out.raw(
            &toml::to_string_pretty(&PeqPresetSection {
                decoded_audio_peq: PeqPresetWrapper {
                    default_preset: &preferences.decoded_audio_peq.default_preset,
                },
            })
            .expect("preferences serialization should succeed"),
        );
        out.finish()
    }

    pub(super) fn normalize_preferences(mut preferences: PreferencesFile) -> PreferencesFile {
        preferences.decoded_audio_peq.default_preset =
            normalize_default_decoded_peq_preset(preferences.decoded_audio_peq.default_preset);
        preferences.playlist.normalize();
        preferences.chiptune.normalize();
        preferences
    }

    pub(super) fn build_preferences(&self) -> PreferencesFile {
        PreferencesFile {
            default_preset_id: self.default_preset_id.clone(),
            decoded_audio_peq: DecodedAudioPeqPreferences {
                bypass: self.decoded_peq_bypass_enabled,
                default_preset: normalize_default_decoded_peq_preset(
                    self.default_decoded_peq_preset.clone(),
                ),
            },
            window: self.window_view_prefs.clone(),
            playlist: self.playlist_preferences.clone(),
            chiptune: self.chiptune_preferences.clone(),
        }
    }

    fn preferences_write_error(path: &Path, error: &std::io::Error) -> PreferencesWarning {
        #[cfg(target_os = "linux")]
        let (status, remediation) = (
            "Prefs not saved: use ~/Applications/flutzPlayer or --data-dir",
            "Move flutzPlayer to a user-owned location such as ~/Applications/flutzPlayer, or choose a writable directory with --data-dir.",
        );
        #[cfg(not(target_os = "linux"))]
        let (status, remediation) = (
            "Prefs not saved: use a writable --data-dir",
            "Move flutzPlayer to a user-owned location, or choose a writable directory with --data-dir.",
        );
        PreferencesWarning {
            status,
            detail: format!(
                "Could not save preferences to {}: {error}\nChanges will be kept only for this session. {remediation}",
                path.display()
            ),
        }
    }

    fn report_preferences_warning(&mut self, warning: PreferencesWarning) {
        if self
            .last_preferences_warning
            .as_ref()
            .map(|previous| previous.detail.as_str())
            != Some(warning.detail.as_str())
        {
            eprintln!("{}", warning.detail);
        }
        self.set_preferences_status(warning.status);
        self.last_preferences_warning = Some(warning);
    }

    pub(super) fn persist_window_view_prefs(&mut self) -> bool {
        if let Some(warning) = self.preferences_save_blocked.clone() {
            self.report_preferences_warning(warning);
            return false;
        }
        let path = self.preferences_path();
        let rendered = Self::render_preferences_file(&self.build_preferences(), self.preset_set);
        match flutz_fs_sdl3::atomic_write(&path, rendered.as_bytes()) {
            Ok(()) => {
                self.last_preferences_warning = None;
                if self.preferences_status_active {
                    self.set_status("Preferences saved");
                }
                true
            }
            Err(error) => {
                self.report_preferences_warning(Self::preferences_write_error(&path, &error));
                false
            }
        }
    }

    pub(super) fn set_playlist_window_open(&mut self, open: bool) {
        if self.playlist_window_open == open {
            return;
        }
        self.playlist_window_open = open;
        self.window_view_prefs.playlist_open = open;
        self.persist_window_view_prefs();
    }

    pub(super) fn set_metadata_window_open(&mut self, open: bool) {
        if self.metadata_popup_open == open {
            return;
        }
        self.metadata_popup_open = open;
        self.window_view_prefs.metadata_open = open;
        self.persist_window_view_prefs();
    }

    pub(super) fn update_playlist_window_geometry(
        &mut self,
        inner_rect: Option<egui::Rect>,
        outer_rect: Option<egui::Rect>,
    ) {
        let mut changed = false;

        if let Some(inner_rect) = inner_rect {
            let size = [inner_rect.width().round(), inner_rect.height().round()];
            if self.window_view_prefs.playlist_size != Some(size) {
                self.window_view_prefs.playlist_size = Some(size);
                changed = true;
            }
        }

        if let Some(outer_rect) = outer_rect {
            let pos = [outer_rect.min.x.round(), outer_rect.min.y.round()];
            if self.window_view_prefs.playlist_position != Some(pos) {
                self.window_view_prefs.playlist_position = Some(pos);
                changed = true;
            }
        }

        if changed {
            self.persist_window_view_prefs();
        }
    }

    pub(super) fn update_metadata_window_geometry(
        &mut self,
        inner_rect: Option<egui::Rect>,
        outer_rect: Option<egui::Rect>,
    ) {
        let mut changed = false;

        if let Some(inner_rect) = inner_rect {
            let size = [inner_rect.width().round(), inner_rect.height().round()];
            if self.window_view_prefs.metadata_size != Some(size) {
                self.window_view_prefs.metadata_size = Some(size);
                changed = true;
            }
        }

        if let Some(outer_rect) = outer_rect {
            let pos = [outer_rect.min.x.round(), outer_rect.min.y.round()];
            if self.window_view_prefs.metadata_position != Some(pos) {
                self.window_view_prefs.metadata_position = Some(pos);
                changed = true;
            }
        }

        if changed {
            self.persist_window_view_prefs();
        }
    }
}
