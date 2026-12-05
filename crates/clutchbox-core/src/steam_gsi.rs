use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const GSI_FILENAME: &str = "gamestate_integration_clutchbox.cfg";

#[derive(Debug, Error)]
pub enum GsiInstallError {
    #[error("CS2 installation directory could not be located")]
    Cs2NotFound,
    #[error("I/O error writing GSI config: {0}")]
    Io(#[from] std::io::Error),
}

/// Generates the official Valve CS2 Game State Integration config file.
pub fn generate_gsi_cfg(port: u16, token: &str) -> String {
    format!(
        r#""ClutchBox CS2 Integration"
{{
    "uri"           "http://127.0.0.1:{port}/cs2/gsi"
    "timeout"       "5.0"
    "buffer"        "0.05"
    "throttle"      "0.05"
    "heartbeat"     "30.0"
    "auth"
    {{
        "token"     "{token}"
    }}
    "data"
    {{
        "provider"            "1"
        "map"                 "1"
        "round"               "1"
        "player_id"           "1"
        "player_state"        "1"
        "player_weapons"      "1"
        "player_match_stats"  "1"
    }}
}}
"#
    )
}

/// Parses Steam's `libraryfolders.vdf` content and returns all configured Steam library paths.
pub fn parse_library_folders_vdf(vdf_content: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for line in vdf_content.lines() {
        let trimmed = line.trim();
        let tokens = extract_quoted_tokens(trimmed);
        if tokens.len() == 2 && tokens[0].eq_ignore_ascii_case("path") {
            let unescaped = tokens[1].replace("\\\\", "\\");
            if !unescaped.is_empty() {
                paths.push(PathBuf::from(unescaped));
            }
        }
    }
    paths
}

fn extract_quoted_tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            let mut buf = String::new();
            while let Some(inner) = chars.next() {
                if inner == '\\' {
                    if let Some(next) = chars.next() {
                        if next == '"' {
                            buf.push('"');
                        } else {
                            buf.push('\\');
                            buf.push(next);
                        }
                    }
                } else if inner == '"' {
                    break;
                } else {
                    buf.push(inner);
                }
            }
            out.push(buf);
        }
    }
    out
}

/// Searches candidate Steam root folders (and their `libraryfolders.vdf`) for CS2's `game/csgo/cfg` folder.
pub fn find_cs2_cfg_dir(steam_roots: &[PathBuf]) -> Option<PathBuf> {
    let mut library_roots: Vec<PathBuf> = Vec::new();

    for root in steam_roots {
        if !library_roots.contains(root) {
            library_roots.push(root.clone());
        }
        let vdf_path = root.join("steamapps").join("libraryfolders.vdf");
        if let Ok(content) = fs::read_to_string(&vdf_path) {
            for lib in parse_library_folders_vdf(&content) {
                if !library_roots.contains(&lib) {
                    library_roots.push(lib);
                }
            }
        }
    }

    for lib in library_roots {
        let cfg_dir = lib
            .join("steamapps")
            .join("common")
            .join("Counter-Strike Global Offensive")
            .join("game")
            .join("csgo")
            .join("cfg");
        if cfg_dir.is_dir() {
            return Some(cfg_dir);
        }
    }

    None
}

/// Writes `gamestate_integration_clutchbox.cfg` into the located CS2 `cfg` directory.
pub fn install_gsi_cfg_into(cs2_cfg_dir: &Path, port: u16, token: &str) -> Result<PathBuf, GsiInstallError> {
    if !cs2_cfg_dir.is_dir() {
        return Err(GsiInstallError::Cs2NotFound);
    }
    let target = cs2_cfg_dir.join(GSI_FILENAME);
    let content = generate_gsi_cfg(port, token);
    fs::write(&target, content)?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_steam_libraryfolders_vdf() {
        let sample = r#"
"libraryfolders"
{
    "0"
    {
        "path"      "C:\\Program Files (x86)\\Steam"
        "label"     ""
    }
    "1"
    {
        "path"      "D:\\SteamLibrary"
        "apps"
        {
            "730"   "123456"
        }
    }
}
"#;
        let libs = parse_library_folders_vdf(sample);
        assert_eq!(libs.len(), 2);
        assert_eq!(libs[0], PathBuf::from(r"C:\Program Files (x86)\Steam"));
        assert_eq!(libs[1], PathBuf::from(r"D:\SteamLibrary"));
    }

    #[test]
    fn generates_valid_gsi_cfg() {
        let cfg = generate_gsi_cfg(47321, "secret_tok");
        assert!(cfg.contains("http://127.0.0.1:47321/cs2/gsi"));
        assert!(cfg.contains("\"token\"     \"secret_tok\""));
        assert!(cfg.contains("\"player_state\"        \"1\""));
    }
}
