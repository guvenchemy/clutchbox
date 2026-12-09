use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use clutchbox_core::clip_meta::{AudioTrackMeta, ClipMarker, ClipMetadata};
use clutchbox_core::events::GameKind;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use tracing::warn;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipEntry {
    pub id: String,
    pub filename: String,
    pub game: String,
    pub primary_tag: String,
    pub created_at: String,
    pub duration_ms: u64,
    pub size_bytes: u64,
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
pub struct BulkDeleteResult {
    pub deleted: usize,
    pub freed_bytes: u64,
    pub failed: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct GameStorageStats {
    pub clips: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct StorageSummary {
    pub total_clips: usize,
    pub total_bytes: u64,
    pub favorite_clips: usize,
    pub by_game: HashMap<String, GameStorageStats>,
}

/// Recursively scans `clips_dir` (up to depth 2, skipping hidden `.`-prefixed directories),
/// pairing `.mp4` files with their `.json` sidecars when present, sorted newest first.
pub fn scan_clips(clips_dir: &Path) -> Result<Vec<ClipEntry>> {
    if !clips_dir.exists() {
        return Ok(Vec::new());
    }
    if !clips_dir.is_dir() {
        bail!("clips directory is not a directory: {}", clips_dir.display());
    }

    let mut entries = Vec::new();

    for top in fs::read_dir(clips_dir)
        .with_context(|| format!("failed to read clips directory {}", clips_dir.display()))?
    {
        let top = match top {
            Ok(e) => e,
            Err(err) => {
                warn!(?err, "Skipping unreadable entry in clips directory");
                continue;
            }
        };
        let path = top.path();
        let file_name = top.file_name();
        let name_str = file_name.to_string_lossy();

        if name_str.starts_with('.') {
            continue;
        }

        let Ok(file_type) = top.file_type() else {
            continue;
        };

        if file_type.is_dir() {
            let sub_entries = match fs::read_dir(&path) {
                Ok(rd) => rd,
                Err(err) => {
                    warn!(?err, dir = %path.display(), "Skipping unreadable clip subfolder");
                    continue;
                }
            };
            for child in sub_entries {
                let child = match child {
                    Ok(e) => e,
                    Err(err) => {
                        warn!(?err, dir = %path.display(), "Skipping unreadable entry in subfolder");
                        continue;
                    }
                };
                let child_path = child.path();
                if child.file_type().is_ok_and(|ft| ft.is_file()) && is_mp4_file(&child_path) {
                    if let Some(entry) = build_clip_entry(&child_path, Some(&name_str)) {
                        entries.push(entry);
                    }
                }
            }
        } else if file_type.is_file() && is_mp4_file(&path) {
            if let Some(entry) = build_clip_entry(&path, None) {
                entries.push(entry);
            }
        }
    }

    entries.sort_by(compare_created_at_desc);
    Ok(entries)
}

fn is_mp4_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
}

fn build_clip_entry(mp4_path: &Path, subfolder: Option<&str>) -> Option<ClipEntry> {
    let filename = mp4_path.file_name()?.to_string_lossy().into_owned();
    let id = match subfolder {
        Some(folder) => format!("{folder}/{filename}"),
        None => filename.clone(),
    };

    let file_meta = fs::metadata(mp4_path).ok();
    let size_bytes = file_meta.as_ref().map_or(0, |m| m.len());

    let sidecar_path = mp4_path.with_extension("json");
    if sidecar_path.is_file() {
        match ClipMetadata::load_json(&sidecar_path) {
            Ok(meta) => {
                let game = subfolder
                    .filter(|f| {
                        f.eq_ignore_ascii_case("Exports") || f.eq_ignore_ascii_case("Test")
                    })
                    .map(str::to_string)
                    .unwrap_or_else(|| meta.game.folder_name().to_string());

                return Some(ClipEntry {
                    id,
                    filename,
                    game,
                    primary_tag: meta.primary_tag,
                    created_at: meta.created_at.to_rfc3339(),
                    duration_ms: meta.duration_ms,
                    size_bytes,
                    width: meta.width,
                    height: meta.height,
                    fps: meta.fps,
                    codec: meta.codec,
                    audio_tracks: meta.audio_tracks,
                    markers: meta.markers,
                    title: meta.title,
                    favorite: meta.favorite,
                    map_name: meta.map_name,
                    champion: meta.champion,
                    weapons: meta.weapons,
                    match_info: meta.match_info,
                });
            }
            Err(err) => {
                warn!(
                    ?err,
                    sidecar = %sidecar_path.display(),
                    "Failed to parse clip sidecar JSON; falling back to file metadata"
                );
            }
        }
    }

    let created_dt: DateTime<Utc> = file_created_at(file_meta.as_ref());

    let game = subfolder.unwrap_or("Unknown").to_string();
    let primary_tag = default_primary_tag(subfolder);

    Some(ClipEntry {
        id,
        filename,
        game,
        primary_tag,
        created_at: created_dt.to_rfc3339(),
        duration_ms: 0,
        size_bytes,
        width: 0,
        height: 0,
        fps: 0,
        codec: "unknown".to_string(),
        audio_tracks: Vec::new(),
        markers: Vec::new(),
        title: None,
        favorite: false,
        map_name: None,
        champion: None,
        weapons: Vec::new(),
        match_info: None,
    })
}

fn file_created_at(file_meta: Option<&fs::Metadata>) -> DateTime<Utc> {
    file_meta
        .and_then(|m| m.modified().or_else(|_| m.created()).ok())
        .map(DateTime::<Utc>::from)
        .unwrap_or_else(Utc::now)
}

fn default_primary_tag(subfolder: Option<&str>) -> String {
    if subfolder.is_some_and(|f| f.eq_ignore_ascii_case("Exports")) {
        "export".to_string()
    } else {
        "clip".to_string()
    }
}

fn infer_game_kind(mp4_path: &Path, subfolder: Option<&str>) -> Option<GameKind> {
    if let Some(folder) = subfolder {
        if folder.eq_ignore_ascii_case("cs2") {
            return Some(GameKind::Cs2);
        }
        if folder.eq_ignore_ascii_case("lol") {
            return Some(GameKind::Lol);
        }
    }

    let stem = mp4_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if stem == "cs2" || stem.starts_with("cs2_") || stem.starts_with("cs2-") {
        return Some(GameKind::Cs2);
    }
    if stem == "lol" || stem.starts_with("lol_") || stem.starts_with("lol-") {
        return Some(GameKind::Lol);
    }

    None
}

fn synthesize_clip_metadata(mp4_path: &Path, subfolder: Option<&str>) -> ClipMetadata {
    let file_meta = fs::metadata(mp4_path).ok();
    ClipMetadata {
        version: 1,
        game: infer_game_kind(mp4_path, subfolder).unwrap_or(GameKind::Cs2),
        primary_tag: default_primary_tag(subfolder),
        created_at: file_created_at(file_meta.as_ref()),
        duration_ms: 0,
        width: 0,
        height: 0,
        fps: 0,
        codec: "unknown".to_string(),
        audio_tracks: Vec::new(),
        markers: Vec::new(),
        title: None,
        favorite: false,
        map_name: None,
        champion: None,
        weapons: Vec::new(),
        match_info: None,
    }
}

fn mutate_clip_metadata<F>(clips_dir: &Path, clip_id: &str, mutate: F) -> Result<ClipEntry>
where
    F: FnOnce(&mut ClipMetadata),
{
    let mp4_path = resolve_clip_path(clips_dir, clip_id)?;
    let subfolder = clip_id.rsplit_once('/').map(|(dir, _)| dir);
    let sidecar_path = mp4_path.with_extension("json");

    let mut meta = if sidecar_path.is_file() {
        ClipMetadata::load_json(&sidecar_path)
            .with_context(|| format!("failed to load sidecar {}", sidecar_path.display()))?
    } else {
        synthesize_clip_metadata(&mp4_path, subfolder)
    };

    mutate(&mut meta);
    meta.save_json(&sidecar_path)
        .with_context(|| format!("failed to save sidecar {}", sidecar_path.display()))?;

    build_clip_entry(&mp4_path, subfolder)
        .with_context(|| format!("failed to build clip entry for {clip_id}"))
}

/// Sets the favorite flag on a clip's `.json` sidecar (synthesizing one if absent).
pub fn set_clip_favorite(clips_dir: &Path, clip_id: &str, favorite: bool) -> Result<ClipEntry> {
    mutate_clip_metadata(clips_dir, clip_id, |meta| {
        meta.favorite = favorite;
    })
}

/// Updates the custom title on a clip's `.json` sidecar (trims whitespace, turns empty into `None`,
/// and truncates cleanly to 120 characters; synthesizes a sidecar if absent).
pub fn rename_clip_title(
    clips_dir: &Path,
    clip_id: &str,
    title: Option<String>,
) -> Result<ClipEntry> {
    let normalized = title.and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.chars().take(120).collect())
        }
    });

    mutate_clip_metadata(clips_dir, clip_id, |meta| {
        meta.title = normalized;
    })
}

fn compare_created_at_desc(a: &ClipEntry, b: &ClipEntry) -> Ordering {
    let ord = match (
        DateTime::parse_from_rfc3339(&a.created_at),
        DateTime::parse_from_rfc3339(&b.created_at),
    ) {
        (Ok(da), Ok(db)) => db.cmp(&da),
        _ => b.created_at.cmp(&a.created_at),
    };
    ord.then_with(|| a.id.cmp(&b.id))
}

/// Resolves a clip relative ID (e.g. `"CS2/clip.mp4"`) safely inside `clips_dir`,
/// rejecting empty IDs, backslashes, absolute paths, `..`/`.` traversal, and symlinks escaping `clips_dir`.
pub fn resolve_clip_path(clips_dir: &Path, clip_id: &str) -> Result<PathBuf> {
    if clip_id.trim().is_empty() {
        bail!("clip_id must not be empty");
    }
    if clip_id.contains('\\') || clip_id.contains('\0') {
        bail!("invalid characters in clip_id: {clip_id}");
    }
    if clip_id.starts_with('/') {
        bail!("clip_id must be a relative path: {clip_id}");
    }

    let rel_path = Path::new(clip_id);
    let mut parts = Vec::new();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.is_empty() || s == "." || s == ".." {
                    bail!("invalid path component in clip_id: {clip_id}");
                }
                parts.push(seg);
            }
            _ => bail!("disallowed path component in clip_id: {clip_id}"),
        }
    }

    if parts.is_empty() {
        bail!("clip_id contains no valid path components");
    }

    // Also guard against empty segments like "CS2//clip.mp4" or trailing '/'.
    if clip_id.split('/').any(|seg| seg.is_empty()) {
        bail!("clip_id contains empty path segments: {clip_id}");
    }

    let canon_root = fs::canonicalize(clips_dir)
        .with_context(|| format!("failed to canonicalize clips_dir {}", clips_dir.display()))?;

    let mut candidate = canon_root.clone();
    for part in parts {
        candidate.push(part);
    }

    let canon_target = fs::canonicalize(&candidate)
        .with_context(|| format!("clip file not found: {clip_id}"))?;

    if !canon_target.starts_with(&canon_root) {
        bail!("path traversal rejected for clip_id: {clip_id}");
    }
    if !canon_target.is_file() {
        bail!("resolved clip path is not a file: {clip_id}");
    }

    Ok(canon_target)
}

/// Deletes a clip `.mp4` and its companion `.json` sidecar (if present) after validating `clip_id`.
pub fn delete_clip(clips_dir: &Path, clip_id: &str) -> Result<()> {
    let mp4_path = resolve_clip_path(clips_dir, clip_id)?;
    fs::remove_file(&mp4_path)
        .with_context(|| format!("failed to remove clip {}", mp4_path.display()))?;

    let sidecar_path = mp4_path.with_extension("json");
    if sidecar_path != mp4_path && sidecar_path.is_file() {
        fs::remove_file(&sidecar_path)
            .with_context(|| format!("failed to remove sidecar {}", sidecar_path.display()))?;
    }

    Ok(())
}

/// Deletes multiple clips in bulk, reporting total freed `.mp4` bytes and per-clip failures.
pub fn delete_clips_bulk(clips_dir: &Path, clip_ids: &[String]) -> BulkDeleteResult {
    let mut result = BulkDeleteResult {
        deleted: 0,
        freed_bytes: 0,
        failed: Vec::new(),
    };

    for clip_id in clip_ids {
        let size_bytes = match resolve_clip_path(clips_dir, clip_id) {
            Ok(mp4_path) => fs::metadata(&mp4_path).map(|m| m.len()).unwrap_or(0),
            Err(err) => {
                result.failed.push(format!("{clip_id}: {err}"));
                continue;
            }
        };

        match delete_clip(clips_dir, clip_id) {
            Ok(()) => {
                result.deleted += 1;
                result.freed_bytes = result.freed_bytes.saturating_add(size_bytes);
            }
            Err(err) => {
                result.failed.push(format!("{clip_id}: {err}"));
            }
        }
    }

    result
}

/// Computes total clips, disk usage, favorites count, and per-game breakdown across `clips`.
pub fn compute_storage_summary(clips: &[ClipEntry]) -> StorageSummary {
    let mut summary = StorageSummary::default();
    for clip in clips {
        summary.total_clips += 1;
        summary.total_bytes = summary.total_bytes.saturating_add(clip.size_bytes);
        if clip.favorite {
            summary.favorite_clips += 1;
        }
        let stats = summary.by_game.entry(clip.game.clone()).or_default();
        stats.clips += 1;
        stats.bytes = stats.bytes.saturating_add(clip.size_bytes);
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use clutchbox_core::events::{EventKind, GameKind};
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempTestDir {
        path: PathBuf,
    }

    impl TempTestDir {
        fn new(label: &str) -> Self {
            let n = TEST_COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "clutchbox_viewer_lib_{label}_{}_{}",
                std::process::id(),
                n
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp dir");
            Self { path: dir }
        }
    }

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn write_sample_sidecar(mp4_path: &Path, game: GameKind, tag: &str, created_at: DateTime<Utc>) {
        let meta = ClipMetadata {
            version: 1,
            game,
            primary_tag: tag.to_string(),
            created_at,
            duration_ms: 15_000,
            width: 1920,
            height: 1080,
            fps: 60,
            codec: "h264".to_string(),
            audio_tracks: vec![AudioTrackMeta {
                track_index: 0,
                stream_index: None,
                name: "Game".to_string(),
                source: "cs2.exe".to_string(),
            }],
            markers: vec![ClipMarker {
                offset_ms: 5_000,
                kind: EventKind::Cs2Ace,
                label: "ACE".to_string(),
                detail: None,
            }],
            title: None,
            favorite: false,
            map_name: None,
            champion: None,
            weapons: Vec::new(),
            match_info: None,
        };
        meta.save_json(&mp4_path.with_extension("json"))
            .expect("write sidecar");
    }

    #[test]
    fn scans_sorts_and_falls_back_when_sidecar_missing() {
        let root = TempTestDir::new("scan");
        let cs2_dir = root.path.join("CS2");
        let lol_dir = root.path.join("LoL");
        let hidden_dir = root.path.join(".cache");
        let exports_dir = root.path.join("Exports");
        fs::create_dir_all(&cs2_dir).unwrap();
        fs::create_dir_all(&lol_dir).unwrap();
        fs::create_dir_all(&hidden_dir).unwrap();
        fs::create_dir_all(&exports_dir).unwrap();

        let older_mp4 = cs2_dir.join("older.mp4");
        fs::write(&older_mp4, b"older-bytes").unwrap();
        write_sample_sidecar(
            &older_mp4,
            GameKind::Cs2,
            "hs",
            Utc.with_ymd_and_hms(2025, 1, 1, 10, 0, 0).unwrap(),
        );

        let newer_mp4 = lol_dir.join("newer.mp4");
        fs::write(&newer_mp4, b"newer-bytes-123").unwrap();
        write_sample_sidecar(
            &newer_mp4,
            GameKind::Lol,
            "penta_kill",
            Utc.with_ymd_and_hms(2025, 2, 1, 12, 0, 0).unwrap(),
        );

        // Missing sidecar fallback in Exports
        let export_mp4 = exports_dir.join("trimmed.mp4");
        fs::write(&export_mp4, b"export-bytes").unwrap();

        // Hidden .cache directory must be skipped
        fs::write(hidden_dir.join("ignored.mp4"), b"ignored").unwrap();

        let clips = scan_clips(&root.path).expect("scan_clips");
        assert_eq!(clips.len(), 3);
        assert!(clips.iter().all(|c| !c.id.contains(".cache")));

        // Verify newest first among known sidecar dates (export was created "now", so it's newest)
        let lol_pos = clips.iter().position(|c| c.id == "LoL/newer.mp4").unwrap();
        let cs2_pos = clips.iter().position(|c| c.id == "CS2/older.mp4").unwrap();
        assert!(lol_pos < cs2_pos, "LoL newer clip must appear before CS2 older clip");

        let export_clip = clips
            .iter()
            .find(|c| c.id == "Exports/trimmed.mp4")
            .expect("export clip present");
        assert_eq!(export_clip.game, "Exports");
        assert_eq!(export_clip.primary_tag, "export");
        assert_eq!(export_clip.codec, "unknown");
        assert_eq!(export_clip.size_bytes, 12);
    }

    #[test]
    fn rejects_path_traversal_and_allows_valid_paths() {
        let root = TempTestDir::new("traversal");
        let clips_dir = root.path.join("clips");
        let cs2_dir = clips_dir.join("CS2");
        fs::create_dir_all(&cs2_dir).unwrap();

        let secret = root.path.join("secret.mp4");
        fs::write(&secret, b"secret").unwrap();

        let valid = cs2_dir.join("ace.mp4");
        fs::write(&valid, b"valid").unwrap();

        assert!(resolve_clip_path(&clips_dir, "").is_err());
        assert!(resolve_clip_path(&clips_dir, "../secret.mp4").is_err());
        assert!(resolve_clip_path(&clips_dir, "CS2/../../secret.mp4").is_err());
        assert!(resolve_clip_path(&clips_dir, "..\\secret.mp4").is_err());
        assert!(resolve_clip_path(&clips_dir, "CS2\\ace.mp4").is_err());
        assert!(resolve_clip_path(&clips_dir, "/etc/passwd").is_err());
        assert!(resolve_clip_path(&clips_dir, "CS2//ace.mp4").is_err());

        let resolved = resolve_clip_path(&clips_dir, "CS2/ace.mp4").expect("valid clip path");
        assert_eq!(resolved, fs::canonicalize(&valid).unwrap());
    }

    #[test]
    fn deletes_clip_and_sidecar() {
        let root = TempTestDir::new("delete");
        let cs2_dir = root.path.join("CS2");
        fs::create_dir_all(&cs2_dir).unwrap();

        let mp4 = cs2_dir.join("clip.mp4");
        fs::write(&mp4, b"video").unwrap();
        write_sample_sidecar(&mp4, GameKind::Cs2, "ace", Utc::now());
        let json = mp4.with_extension("json");
        assert!(mp4.exists() && json.exists());

        delete_clip(&root.path, "CS2/clip.mp4").expect("delete_clip");
        assert!(!mp4.exists());
        assert!(!json.exists());
    }

    #[test]
    fn sets_clip_favorite_and_synthesizes_missing_sidecar() {
        let root = TempTestDir::new("favorite");
        let cs2_dir = root.path.join("CS2");
        let exports_dir = root.path.join("Exports");
        fs::create_dir_all(&cs2_dir).unwrap();
        fs::create_dir_all(&exports_dir).unwrap();

        let cs2_mp4 = cs2_dir.join("ace.mp4");
        fs::write(&cs2_mp4, b"cs2-bytes").unwrap();
        write_sample_sidecar(&cs2_mp4, GameKind::Cs2, "ace", Utc::now());

        let updated = set_clip_favorite(&root.path, "CS2/ace.mp4", true).expect("favorite cs2");
        assert!(updated.favorite);
        assert_eq!(updated.primary_tag, "ace");

        let unset = set_clip_favorite(&root.path, "CS2/ace.mp4", false).expect("unfavorite cs2");
        assert!(!unset.favorite);

        // Sidecar-less export MP4 should synthesize a valid sidecar
        let export_mp4 = exports_dir.join("trimmed.mp4");
        fs::write(&export_mp4, b"export-bytes").unwrap();
        assert!(!export_mp4.with_extension("json").exists());

        let fav_export =
            set_clip_favorite(&root.path, "Exports/trimmed.mp4", true).expect("favorite export");
        assert!(fav_export.favorite);
        assert_eq!(fav_export.game, "Exports");
        assert_eq!(fav_export.primary_tag, "export");
        assert!(export_mp4.with_extension("json").exists());

        // Path traversal must be rejected
        assert!(set_clip_favorite(&root.path, "../outside.mp4", true).is_err());
    }

    #[test]
    fn renames_clip_title_with_trim_empty_and_truncation() {
        let root = TempTestDir::new("rename");
        let lol_dir = root.path.join("LoL");
        fs::create_dir_all(&lol_dir).unwrap();

        let mp4 = lol_dir.join("penta.mp4");
        fs::write(&mp4, b"lol-bytes").unwrap();

        let renamed = rename_clip_title(
            &root.path,
            "LoL/penta.mp4",
            Some("   Insane Baron Steal   ".to_string()),
        )
        .expect("rename");
        assert_eq!(renamed.title.as_deref(), Some("Insane Baron Steal"));
        assert_eq!(renamed.game, "LoL");
        assert!(mp4.with_extension("json").exists());

        // Long multi-byte string truncated cleanly to 120 chars
        let long_title = "ğ".repeat(140);
        let truncated =
            rename_clip_title(&root.path, "LoL/penta.mp4", Some(long_title)).expect("truncate");
        assert_eq!(truncated.title.as_ref().map(|s| s.chars().count()), Some(120));

        // Whitespace-only title becomes None
        let cleared =
            rename_clip_title(&root.path, "LoL/penta.mp4", Some("   \t\n  ".to_string()))
                .expect("clear whitespace");
        assert_eq!(cleared.title, None);

        assert!(rename_clip_title(&root.path, "../evil.mp4", Some("bad".to_string())).is_err());
    }

    #[test]
    fn deletes_clips_bulk_and_reports_freed_bytes_and_failures() {
        let root = TempTestDir::new("bulk_delete");
        let cs2_dir = root.path.join("CS2");
        fs::create_dir_all(&cs2_dir).unwrap();

        let clip1 = cs2_dir.join("one.mp4");
        let clip2 = cs2_dir.join("two.mp4");
        fs::write(&clip1, b"12345").unwrap();
        fs::write(&clip2, b"1234567890").unwrap();
        write_sample_sidecar(&clip1, GameKind::Cs2, "1k", Utc::now());

        let result = delete_clips_bulk(
            &root.path,
            &[
                "CS2/one.mp4".to_string(),
                "CS2/missing.mp4".to_string(),
                "../escape.mp4".to_string(),
                "CS2/two.mp4".to_string(),
            ],
        );

        assert_eq!(result.deleted, 2);
        assert_eq!(result.freed_bytes, 15);
        assert_eq!(result.failed.len(), 2);
        assert!(!clip1.exists());
        assert!(!clip1.with_extension("json").exists());
        assert!(!clip2.exists());
    }

    #[test]
    fn computes_storage_summary_by_game_and_favorites() {
        let root = TempTestDir::new("storage_summary");
        let cs2_dir = root.path.join("CS2");
        let lol_dir = root.path.join("LoL");
        fs::create_dir_all(&cs2_dir).unwrap();
        fs::create_dir_all(&lol_dir).unwrap();

        let c1 = cs2_dir.join("a.mp4");
        let c2 = cs2_dir.join("b.mp4");
        let l1 = lol_dir.join("c.mp4");
        fs::write(&c1, vec![0u8; 100]).unwrap();
        fs::write(&c2, vec![0u8; 250]).unwrap();
        fs::write(&l1, vec![0u8; 400]).unwrap();

        write_sample_sidecar(&c1, GameKind::Cs2, "ace", Utc::now());
        write_sample_sidecar(&c2, GameKind::Cs2, "hs", Utc::now());
        write_sample_sidecar(&l1, GameKind::Lol, "penta_kill", Utc::now());

        set_clip_favorite(&root.path, "CS2/a.mp4", true).unwrap();
        set_clip_favorite(&root.path, "LoL/c.mp4", true).unwrap();

        let clips = scan_clips(&root.path).unwrap();
        let summary = compute_storage_summary(&clips);

        assert_eq!(summary.total_clips, 3);
        assert_eq!(summary.total_bytes, 750);
        assert_eq!(summary.favorite_clips, 2);
        assert_eq!(
            summary.by_game.get("CS2"),
            Some(&GameStorageStats {
                clips: 2,
                bytes: 350,
            })
        );
        assert_eq!(
            summary.by_game.get("LoL"),
            Some(&GameStorageStats {
                clips: 1,
                bytes: 400,
            })
        );
    }

    #[test]
    fn infers_game_kind_only_from_known_folder_or_filename_prefix() {
        assert_eq!(
            infer_game_kind(Path::new("/clips/CS2/ace.mp4"), Some("CS2")),
            Some(GameKind::Cs2)
        );
        assert_eq!(
            infer_game_kind(Path::new("/clips/LoL/penta.mp4"), Some("LoL")),
            Some(GameKind::Lol)
        );
        assert_eq!(
            infer_game_kind(Path::new("/clips/Exports/lol_penta_trim.mp4"), Some("Exports")),
            Some(GameKind::Lol)
        );
        assert_eq!(
            infer_game_kind(Path::new("/clips/cs2_clutch.mp4"), None),
            Some(GameKind::Cs2)
        );
        assert_eq!(
            infer_game_kind(Path::new("/clips/Exports/trimmed.mp4"), Some("Exports")),
            None
        );
        assert_eq!(
            infer_game_kind(Path::new("/clips/lollipop.mp4"), None),
            None
        );
    }
}
