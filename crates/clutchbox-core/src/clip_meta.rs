use crate::events::{EventKind, GameKind};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ClipMetadata {
    pub version: u32,
    pub game: GameKind,
    pub primary_tag: String,
    pub created_at: DateTime<Utc>,
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: String,
    pub audio_tracks: Vec<AudioTrackMeta>,
    pub markers: Vec<ClipMarker>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub favorite: bool,
    #[serde(default)]
    pub map_name: Option<String>,
    #[serde(default)]
    pub champion: Option<String>,
    #[serde(default)]
    pub weapons: Vec<String>,
    #[serde(default)]
    pub match_info: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AudioTrackMeta {
    /// Logical track ID (0 = Game, 1 = Comms/Discord, 2 = Microphone).
    pub track_index: u8,
    /// Actual 0-based audio stream index inside the `.mp4` (`0:a:{stream_index}`).
    /// `None` for legacy sidecars created before v0.2.1 (falls back to Vec position).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_index: Option<u8>,
    pub name: String,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClipMarker {
    /// Offset from the start of the exported `.mp4` in milliseconds.
    pub offset_ms: u64,
    pub kind: EventKind,
    pub label: String,
    pub detail: Option<String>,
}

impl ClipMetadata {
    pub fn save_json(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        fs::write(path, body)
    }

    pub fn load_json(path: &Path) -> std::io::Result<Self> {
        let body = fs::read_to_string(path)?;
        serde_json::from_str(&body)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }
}
