use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to determine default config directory")]
    NoConfigDir,
    #[error("I/O error reading/writing config: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse config.toml: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("failed to serialize config.toml: {0}")]
    Serialize(#[from] toml::ser::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppConfig {
    pub general: GeneralConfig,
    pub video: VideoConfig,
    pub clipping: ClippingConfig,
    pub audio: AudioConfig,
    pub cs2: Cs2Config,
    pub lol: LolConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            general: GeneralConfig::default(),
            video: VideoConfig::default(),
            clipping: ClippingConfig::default(),
            audio: AudioConfig::default(),
            cs2: Cs2Config::default(),
            lol: LolConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct GeneralConfig {
    pub clips_dir: PathBuf,
    pub start_with_windows: bool,
    pub play_sound_on_clip: bool,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        let clips_dir = directories::UserDirs::new()
            .and_then(|u| u.video_dir().map(|v| v.join("ClutchBox")))
            .unwrap_or_else(|| PathBuf::from("Clips"));
        Self {
            clips_dir,
            start_with_windows: false,
            play_sound_on_clip: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum VideoPreset {
    P720F30,
    P720F60,
    P1080F30,
    P1080F60,
    P1080F120,
    P1440F30,
    P1440F60,
    P2160F30,
    P2160F60,
}

impl VideoPreset {
    pub const ALL: &'static [VideoPreset] = &[
        Self::P720F30,
        Self::P720F60,
        Self::P1080F30,
        Self::P1080F60,
        Self::P1080F120,
        Self::P1440F30,
        Self::P1440F60,
        Self::P2160F30,
        Self::P2160F60,
    ];

    pub fn dimensions_and_fps(self) -> (u32, u32, u32) {
        match self {
            Self::P720F30 => (1280, 720, 30),
            Self::P720F60 => (1280, 720, 60),
            Self::P1080F30 => (1920, 1080, 30),
            Self::P1080F60 => (1920, 1080, 60),
            Self::P1080F120 => (1920, 1080, 120),
            Self::P1440F30 => (2560, 1440, 30),
            Self::P1440F60 => (2560, 1440, 60),
            Self::P2160F30 => (3840, 2160, 30),
            Self::P2160F60 => (3840, 2160, 60),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::P720F30 => "720p 30 FPS",
            Self::P720F60 => "720p 60 FPS",
            Self::P1080F30 => "1080p 30 FPS",
            Self::P1080F60 => "1080p 60 FPS",
            Self::P1080F120 => "1080p 120 FPS",
            Self::P1440F30 => "1440p 30 FPS",
            Self::P1440F60 => "1440p 60 FPS",
            Self::P2160F30 => "4K 30 FPS",
            Self::P2160F60 => "4K 60 FPS",
        }
    }

    /// Recommended H.264 bitrate in Mbps; HEVC/AV1 scale this down automatically.
    pub fn recommended_h264_mbps(self) -> f64 {
        match self {
            Self::P720F30 => 5.0,
            Self::P720F60 => 8.0,
            Self::P1080F30 => 10.0,
            Self::P1080F60 => 16.0,
            Self::P1080F120 => 28.0,
            Self::P1440F30 => 16.0,
            Self::P1440F60 => 24.0,
            Self::P2160F30 => 32.0,
            Self::P2160F60 => 48.0,
        }
    }

    /// Returns presets supported by a monitor's maximum resolution and refresh rate.
    /// Always includes baseline presets up to 1080p60 when the monitor is at least 1080p60.
    pub fn available_for_monitor(max_width: u32, max_height: u32, max_hz: u32) -> Vec<VideoPreset> {
        Self::ALL
            .iter()
            .copied()
            .filter(|preset| {
                let (w, h, fps) = preset.dimensions_and_fps();
                w <= max_width && h <= max_height && fps <= max_hz.max(60)
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    /// Picks the best hardware-supported codec on the current GPU (HEVC -> H.264, or AV1 if opted in).
    Auto,
    H264,
    Hevc,
    Av1,
}

impl VideoCodec {
    pub fn bitrate_multiplier(self) -> f64 {
        match self {
            // Current pipeline encodes H.264; keep Auto at 1.0 so default 1080p60 uses full target bitrate.
            Self::Auto | Self::H264 => 1.0,
            Self::Hevc => 0.72,
            Self::Av1 => 0.60,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CaptureSourceMode {
    /// Captures the selected monitor via DXGI Desktop Duplication (lowest latency).
    #[default]
    Display,
    /// Captures only the active game window via Windows.Graphics.Capture (hides Alt-Tab desktop).
    GameWindow,
}

impl CaptureSourceMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Display => "Monitör (DXGI Desktop)",
            Self::GameWindow => "Sadece Oyun Penceresi (WGC — Alt-Tab Gizli)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct VideoConfig {
    pub preset: VideoPreset,
    pub codec: VideoCodec,
    /// Optional manual video bitrate override in Mbps. `None` picks optimal bitrate for preset + codec.
    pub bitrate_mbps_override: Option<f64>,
    /// Keyframe (GOP) interval in seconds. 1–2s keeps ring-buffer slicing and viewer seeking instant.
    pub keyframe_interval_secs: u32,
    /// Capture source mode: full monitor (DXGI) or game window only (WGC, hides Alt-Tab desktop).
    pub capture_mode: CaptureSourceMode,
    /// Zero-based DXGI monitor index to capture (0 = primary display).
    pub monitor_index: u32,
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            preset: VideoPreset::P1080F60,
            codec: VideoCodec::Auto,
            bitrate_mbps_override: None,
            keyframe_interval_secs: 1,
            capture_mode: CaptureSourceMode::Display,
            monitor_index: 0,
        }
    }
}

impl VideoConfig {
    pub fn effective_bitrate_mbps(&self) -> f64 {
        self.bitrate_mbps_override.unwrap_or_else(|| {
            self.preset.recommended_h264_mbps() * self.codec.bitrate_multiplier()
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ClippingConfig {
    /// Seconds included BEFORE the first detected event in an auto-clip.
    pub pre_roll_secs: u32,
    /// Seconds included AFTER the last detected event in an auto-clip.
    pub post_roll_secs: u32,
    /// If another enabled event happens within this many seconds after post-roll, merge into one clip.
    pub chain_window_secs: u32,
    /// Hard maximum duration for a chained auto-clip (e.g., 30..90s).
    pub max_clip_secs: u32,
    /// Duration for manual instant replay hotkey (selectable between 30s and 60s by default).
    pub manual_replay_secs: u32,
    /// Global hotkey to save a manual instant replay.
    pub manual_hotkey: String,
}

impl Default for ClippingConfig {
    fn default() -> Self {
        Self {
            pre_roll_secs: 10,
            post_roll_secs: 6,
            chain_window_secs: 10,
            max_clip_secs: 60,
            manual_replay_secs: 45,
            manual_hotkey: "Alt+F10".to_string(),
        }
    }
}

impl ClippingConfig {
    /// Required RAM ring buffer duration in seconds to safely cover both auto-clips (including chain window) and manual replay.
    pub fn required_buffer_secs(&self) -> u32 {
        let auto_needed = self.max_clip_secs + self.pre_roll_secs + self.chain_window_secs + 4;
        let manual_needed = self.manual_replay_secs + 4;
        auto_needed.max(manual_needed)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum HypeSensitivity {
    Low,
    #[default]
    Medium,
    High,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct HypeDetectorConfig {
    /// Enable pure-DSP laughter / hype voice moment auto-clipping (~0 MB RAM, <0.05% CPU).
    pub enabled: bool,
    pub sensitivity: HypeSensitivity,
    /// Minimum seconds between consecutive hype triggers to prevent clip spam.
    pub cooldown_secs: u32,
    /// When both Comms (Discord) and Mic are active, prefer simultaneous dual-channel excitement.
    pub require_both_channels_when_available: bool,
}

impl Default for HypeDetectorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            sensitivity: HypeSensitivity::Medium,
            cooldown_secs: 60,
            require_both_channels_when_available: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AudioConfig {
    pub game_track_enabled: bool,
    pub comms_track_enabled: bool,
    /// Process executable name captured on Track 2 via Windows Process Loopback (e.g. "Discord.exe").
    pub comms_process_name: String,
    pub mic_track_enabled: bool,
    /// Optional microphone device name. `None` uses Windows default capture device.
    pub mic_device_name: Option<String>,
    /// Per-track AAC bitrate in kbps.
    pub track_bitrate_kbps: u32,
    /// Pure-DSP laughter / hype moment voice detector settings.
    pub hype_detector: HypeDetectorConfig,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            game_track_enabled: true,
            comms_track_enabled: true,
            comms_process_name: "Discord.exe".to_string(),
            mic_track_enabled: true,
            mic_device_name: None,
            track_bitrate_kbps: 192,
            hype_detector: HypeDetectorConfig::default(),
        }
    }
}

impl AudioConfig {
    pub fn enabled_track_count(&self) -> u32 {
        u32::from(self.game_track_enabled)
            + u32::from(self.comms_track_enabled)
            + u32::from(self.mic_track_enabled)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ScalingMode {
    /// Stretches ANY input aspect ratio (4:3, 1:1, 5:4, 16:10, etc.) to fill the output resolution with zero black bars.
    StretchToFill,
    /// Preserves the exact source aspect ratio with centered black bars (letterbox / pillarbox).
    FitLetterbox,
    /// Preserves aspect ratio by cropping overflow edges to fill the output resolution (useful for 21:9 -> 16:9).
    CropToFill,
}

impl ScalingMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::StretchToFill => "Stretch to Fill (4:3 / 1:1 / 16:10 -> Full)",
            Self::FitLetterbox => "Fit (Keep Aspect Ratio / Letterbox)",
            Self::CropToFill => "Crop to Fill",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Cs2Config {
    pub enabled: bool,
    /// How non-16:9 resolutions (4:3, 1:1, 5:4, 16:10, etc.) are scaled on GPU before encoding.
    pub scaling: ScalingMode,
    pub gsi_port: u16,
    pub gsi_token: String,
    pub events: Cs2EventConfig,
}

impl Default for Cs2Config {
    fn default() -> Self {
        Self {
            enabled: true,
            scaling: ScalingMode::StretchToFill,
            gsi_port: 47321,
            gsi_token: "clutchbox_local_token".to_string(),
            events: Cs2EventConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Cs2EventConfig {
    pub kill: bool,
    pub headshot: bool,
    pub double_kill: bool,
    pub triple_kill: bool,
    pub quad_kill: bool,
    pub ace: bool,
    pub knife_kill: bool,
    pub zeus_kill: bool,
    pub sniper_kill: bool,
    pub deagle_pistol_kill: bool,
    pub grenade_kill: bool,
    pub flashed_kill: bool,
    pub bomb_planted: bool,
    pub bomb_defused: bool,
    pub round_mvp: bool,
    pub death: bool,
}

impl Default for Cs2EventConfig {
    fn default() -> Self {
        Self {
            kill: false,
            headshot: true,
            double_kill: true,
            triple_kill: true,
            quad_kill: true,
            ace: true,
            knife_kill: true,
            zeus_kill: true,
            sniper_kill: true,
            deagle_pistol_kill: false,
            grenade_kill: true,
            flashed_kill: true,
            bomb_planted: false,
            bomb_defused: true,
            round_mvp: true,
            death: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct LolConfig {
    pub enabled: bool,
    /// How non-16:9 resolutions (16:10, 21:9, etc.) are scaled on GPU before encoding.
    pub scaling: ScalingMode,
    pub poll_interval_ms: u64,
    pub events: LolEventConfig,
}

impl Default for LolConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            scaling: ScalingMode::FitLetterbox,
            poll_interval_ms: 500,
            events: LolEventConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct LolEventConfig {
    pub kill: bool,
    pub double_kill: bool,
    pub triple_kill: bool,
    pub quadra_kill: bool,
    pub penta_kill: bool,
    pub first_blood: bool,
    pub shutdown: bool,
    pub assist: bool,
    pub death: bool,
    pub ace: bool,
    pub dragon_kill: bool,
    pub dragon_steal: bool,
    pub baron_kill: bool,
    pub baron_steal: bool,
    pub herald_kill: bool,
    pub voidgrubs_kill: bool,
    pub turret_kill: bool,
    pub inhibitor_kill: bool,
}

impl Default for LolEventConfig {
    fn default() -> Self {
        Self {
            kill: false,
            double_kill: true,
            triple_kill: true,
            quadra_kill: true,
            penta_kill: true,
            first_blood: true,
            shutdown: true,
            assist: false,
            death: false,
            ace: true,
            dragon_kill: false,
            dragon_steal: true,
            baron_kill: true,
            baron_steal: true,
            herald_kill: false,
            voidgrubs_kill: false,
            turret_kill: false,
            inhibitor_kill: false,
        }
    }
}

impl AppConfig {
    /// Estimates the peak in-game RAM ring buffer size in MiB for the active configuration.
    pub fn estimate_ring_buffer_mib(&self) -> f64 {
        let secs = f64::from(self.clipping.required_buffer_secs());
        let video_mbps = self.video.effective_bitrate_mbps();
        let audio_mbps =
            f64::from(self.audio.enabled_track_count() * self.audio.track_bitrate_kbps) / 1000.0;
        let total_bytes = ((video_mbps + audio_mbps) * 1_000_000.0 / 8.0) * secs;
        // Include ~10% headroom for packet metadata and GOP boundary slack.
        (total_bytes * 1.10) / (1024.0 * 1024.0)
    }

    pub fn default_config_path() -> Result<PathBuf, ConfigError> {
        let dirs = ProjectDirs::from("com", "clutchbox", "ClutchBox")
            .ok_or(ConfigError::NoConfigDir)?;
        Ok(dirs.config_dir().join("config.toml"))
    }

    pub fn load_or_create(path: &Path) -> Result<Self, ConfigError> {
        if path.exists() {
            let raw = fs::read_to_string(path)?;
            let cfg: Self = toml::from_str(&raw)?;
            Ok(cfg)
        } else {
            let cfg = Self::default();
            cfg.save(path)?;
            Ok(cfg)
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let serialized = toml::to_string_pretty(self)?;
        fs::write(path, serialized)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_roundtrips_toml() {
        let cfg = AppConfig::default();
        let encoded = toml::to_string_pretty(&cfg).expect("serialize");
        let decoded: AppConfig = toml::from_str(&encoded).expect("deserialize");
        assert_eq!(cfg, decoded);
        assert_eq!(decoded.video.preset, VideoPreset::P1080F60);
        assert_eq!(decoded.cs2.scaling, ScalingMode::StretchToFill);
        assert_eq!(decoded.lol.scaling, ScalingMode::FitLetterbox);
    }

    #[test]
    fn monitor_presets_filter_correctly() {
        let presets_1080_320 = VideoPreset::available_for_monitor(1920, 1080, 320);
        assert!(presets_1080_320.contains(&VideoPreset::P720F30));
        assert!(presets_1080_320.contains(&VideoPreset::P1080F60));
        assert!(presets_1080_320.contains(&VideoPreset::P1080F120));
        assert!(!presets_1080_320.contains(&VideoPreset::P1440F60));

        let presets_1440_144 = VideoPreset::available_for_monitor(2560, 1440, 144);
        assert!(presets_1440_144.contains(&VideoPreset::P1440F60));
        assert!(!presets_1440_144.contains(&VideoPreset::P2160F60));
    }

    #[test]
    fn ram_estimate_is_sane_for_1080p60() {
        let cfg = AppConfig::default();
        let est = cfg.estimate_ring_buffer_mib();
        assert!(est > 70.0 && est < 200.0, "unexpected estimate: {est}");
    }

    #[test]
    fn auto_codec_uses_full_h264_bitrate_and_buffer_includes_chain_window() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.video.codec, VideoCodec::Auto);
        assert!((cfg.video.effective_bitrate_mbps() - 16.0).abs() < f64::EPSILON);

        let expected_secs = cfg.clipping.max_clip_secs
            + cfg.clipping.pre_roll_secs
            + cfg.clipping.chain_window_secs
            + 4;
        assert_eq!(cfg.clipping.required_buffer_secs(), expected_secs);
    }
}
