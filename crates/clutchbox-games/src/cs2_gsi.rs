use axum::{
    extract::State,
    http::StatusCode,
    routing::post,
    Json, Router,
};
use clutchbox_core::events::{EventKind, GameEvent, GameKind};
use serde::Deserialize;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

#[derive(Debug, Deserialize, Default)]
pub struct Cs2GsiPayload {
    pub provider: Option<Provider>,
    pub map: Option<MapInfo>,
    pub round: Option<RoundInfo>,
    pub player: Option<PlayerInfo>,
    pub auth: Option<AuthInfo>,
}

#[derive(Debug, Deserialize, Default)]
pub struct Provider {
    pub steamid: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct AuthInfo {
    pub token: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct MapInfo {
    pub name: Option<String>,
    pub round: Option<u32>,
}

#[derive(Debug, Deserialize, Default)]
pub struct RoundInfo {
    pub phase: Option<String>,
    pub bomb: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct PlayerInfo {
    pub steamid: Option<String>,
    pub activity: Option<String>,
    pub state: Option<PlayerState>,
    pub weapons: Option<HashMap<String, WeaponInfo>>,
    pub match_stats: Option<MatchStats>,
}

#[derive(Debug, Deserialize, Default)]
pub struct PlayerState {
    pub health: Option<u32>,
    pub flashed: Option<u32>,
    pub round_kills: Option<u32>,
    pub round_killhs: Option<u32>,
}

#[derive(Debug, Deserialize, Default)]
pub struct WeaponInfo {
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub weapon_type: Option<String>,
    pub state: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct MatchStats {
    pub kills: Option<u32>,
    pub assists: Option<u32>,
    pub deaths: Option<u32>,
    pub mvps: Option<u32>,
}

/// Stateful CS2 GSI delta tracker.
/// Ignores spectated teammates (`player.steamid != provider.steamid`) and prevents false fires on mid-match attach.
#[derive(Debug, Default)]
pub struct Cs2StateTracker {
    initialized: bool,
    last_map: Option<String>,
    last_round: Option<u32>,
    last_round_kills: u32,
    last_round_killhs: u32,
    last_total_kills: u32,
    last_deaths: u32,
    last_mvps: u32,
    last_bomb_state: Option<String>,
}

impl Cs2StateTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn process(&mut self, payload: &Cs2GsiPayload, now_ms: u64) -> Vec<GameEvent> {
        let mut events = Vec::new();

        // Track round bomb transitions regardless of whether local player is alive.
        let current_bomb = payload.round.as_ref().and_then(|r| r.bomb.clone());
        if self.initialized && current_bomb != self.last_bomb_state {
            match current_bomb.as_deref() {
                Some("planted") => {
                    events.push(GameEvent::new(
                        GameKind::Cs2,
                        EventKind::Cs2BombPlanted,
                        now_ms,
                        Some("Bomb planted".into()),
                    ));
                }
                Some("defused") => {
                    events.push(GameEvent::new(
                        GameKind::Cs2,
                        EventKind::Cs2BombDefused,
                        now_ms,
                        Some("Bomb defused".into()),
                    ));
                }
                _ => {}
            }
        }
        self.last_bomb_state = current_bomb;

        // Verify local player matches provider SteamID so we never clip spectated teammates.
        let provider_id = payload.provider.as_ref().and_then(|p| p.steamid.as_deref());
        let player = match payload.player.as_ref() {
            Some(p) => p,
            None => return events,
        };
        let player_id = player.steamid.as_deref();
        if let (Some(prov), Some(pl)) = (provider_id, player_id) {
            if prov != pl {
                return events;
            }
        }

        let current_map = payload.map.as_ref().and_then(|m| m.name.clone());
        let current_round = payload.map.as_ref().and_then(|m| m.round);

        let state = player.state.as_ref();
        let stats = player.match_stats.as_ref();

        let round_kills = state.and_then(|s| s.round_kills).unwrap_or(self.last_round_kills);
        let round_killhs = state.and_then(|s| s.round_killhs).unwrap_or(self.last_round_killhs);
        let flashed = state.and_then(|s| s.flashed).unwrap_or(0);

        let total_kills = stats.and_then(|s| s.kills).unwrap_or(self.last_total_kills);
        let deaths = stats.and_then(|s| s.deaths).unwrap_or(self.last_deaths);
        let mvps = stats.and_then(|s| s.mvps).unwrap_or(self.last_mvps);

        // Seed state on first payload or map change so mid-match attach never spams fake events.
        if !self.initialized || (current_map.is_some() && current_map != self.last_map) {
            self.initialized = true;
            self.last_map = current_map;
            self.last_round = current_round;
            self.last_round_kills = round_kills;
            self.last_round_killhs = round_killhs;
            self.last_total_kills = total_kills;
            self.last_deaths = deaths;
            self.last_mvps = mvps;
            return Vec::new();
        }

        // Reset per-round counters when moving to a new round.
        if current_round.is_some() && current_round != self.last_round {
            self.last_round = current_round;
            self.last_round_kills = 0;
            self.last_round_killhs = 0;
        }

        let active_weapon = active_weapon_info(player.weapons.as_ref());
        let weapon_name = active_weapon
            .and_then(|w| w.name.as_deref())
            .unwrap_or("unknown");
        let weapon_type = active_weapon
            .and_then(|w| w.weapon_type.as_deref())
            .unwrap_or("");

        // Detect kills via round_kills (immediate) or total_kills increase.
        let kill_delta = round_kills
            .saturating_sub(self.last_round_kills)
            .max(total_kills.saturating_sub(self.last_total_kills));

        if kill_delta > 0 {
            let clean_weapon = prettify_weapon_name(weapon_name);
            let is_hs = round_killhs > self.last_round_killhs;
            let detail = if is_hs {
                format!("{clean_weapon} (Headshot)")
            } else {
                clean_weapon.clone()
            };

            events.push(GameEvent::new(
                GameKind::Cs2,
                EventKind::Cs2Kill,
                now_ms,
                Some(detail.clone()),
            ));

            if is_hs {
                events.push(GameEvent::new(
                    GameKind::Cs2,
                    EventKind::Cs2Headshot,
                    now_ms,
                    Some(detail.clone()),
                ));
            }

            // Multi-kill milestones in the current round.
            match round_kills {
                2 => events.push(GameEvent::new(
                    GameKind::Cs2,
                    EventKind::Cs2DoubleKill,
                    now_ms,
                    Some(format!("2K ({clean_weapon})")),
                )),
                3 => events.push(GameEvent::new(
                    GameKind::Cs2,
                    EventKind::Cs2TripleKill,
                    now_ms,
                    Some(format!("3K ({clean_weapon})")),
                )),
                4 => events.push(GameEvent::new(
                    GameKind::Cs2,
                    EventKind::Cs2QuadKill,
                    now_ms,
                    Some(format!("4K ({clean_weapon})")),
                )),
                k if k >= 5 => events.push(GameEvent::new(
                    GameKind::Cs2,
                    EventKind::Cs2Ace,
                    now_ms,
                    Some(format!("ACE ({clean_weapon})")),
                )),
                _ => {}
            }

            // Weapon-specific highlights.
            if weapon_type.eq_ignore_ascii_case("Knife") || weapon_name.contains("knife") || weapon_name.contains("bayonet") {
                events.push(GameEvent::new(
                    GameKind::Cs2,
                    EventKind::Cs2KnifeKill,
                    now_ms,
                    Some(clean_weapon.clone()),
                ));
            } else if weapon_name.eq_ignore_ascii_case("weapon_taser") {
                events.push(GameEvent::new(
                    GameKind::Cs2,
                    EventKind::Cs2ZeusKill,
                    now_ms,
                    Some("Zeus x27".into()),
                ));
            } else if weapon_type.eq_ignore_ascii_case("SniperRifle")
                || matches!(
                    weapon_name,
                    "weapon_awp" | "weapon_ssg08" | "weapon_scar20" | "weapon_g3sg1"
                )
            {
                events.push(GameEvent::new(
                    GameKind::Cs2,
                    EventKind::Cs2SniperKill,
                    now_ms,
                    Some(detail.clone()),
                ));
            } else if weapon_type.eq_ignore_ascii_case("Pistol")
                || matches!(weapon_name, "weapon_deagle" | "weapon_revolver")
            {
                events.push(GameEvent::new(
                    GameKind::Cs2,
                    EventKind::Cs2DeaglePistolKill,
                    now_ms,
                    Some(detail.clone()),
                ));
            } else if weapon_type.eq_ignore_ascii_case("Grenade") {
                events.push(GameEvent::new(
                    GameKind::Cs2,
                    EventKind::Cs2GrenadeKill,
                    now_ms,
                    Some(clean_weapon.clone()),
                ));
            }

            // Flashed kill (significant blind level).
            if flashed >= 80 {
                events.push(GameEvent::new(
                    GameKind::Cs2,
                    EventKind::Cs2FlashedKill,
                    now_ms,
                    Some(format!("Flashed ({flashed}/255) {clean_weapon}")),
                ));
            }
        }

        if deaths > self.last_deaths {
            events.push(GameEvent::new(
                GameKind::Cs2,
                EventKind::Cs2Death,
                now_ms,
                None,
            ));
        }

        if mvps > self.last_mvps {
            events.push(GameEvent::new(
                GameKind::Cs2,
                EventKind::Cs2RoundMvp,
                now_ms,
                Some(format!("MVP #{mvps}")),
            ));
        }

        self.last_round_kills = round_kills;
        self.last_round_killhs = round_killhs;
        self.last_total_kills = total_kills;
        self.last_deaths = deaths;
        self.last_mvps = mvps;

        events
    }
}

fn active_weapon_info(weapons: Option<&HashMap<String, WeaponInfo>>) -> Option<&WeaponInfo> {
    weapons?.values().find(|w| {
        w.state
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("active"))
    })
}

fn prettify_weapon_name(raw: &str) -> String {
    let stripped = raw.strip_prefix("weapon_").unwrap_or(raw);
    match stripped {
        "ak47" => "AK-47".into(),
        "m4a1" => "M4A4".into(),
        "m4a1_silencer" => "M4A1-S".into(),
        "deagle" => "Desert Eagle".into(),
        "awp" => "AWP".into(),
        "ssg08" => "SSG 08".into(),
        "usp_silencer" => "USP-S".into(),
        "glock" => "Glock-18".into(),
        "taser" => "Zeus x27".into(),
        "hegrenade" => "HE Grenade".into(),
        "molotov" => "Molotov".into(),
        "incgrenade" => "Incendiary".into(),
        other => other.to_uppercase(),
    }
}

#[derive(Clone)]
struct ServerState {
    expected_token: String,
    tracker: Arc<Mutex<Cs2StateTracker>>,
    tx: mpsc::Sender<GameEvent>,
    clock_start: std::time::Instant,
}

async fn handle_gsi(
    State(state): State<ServerState>,
    Json(payload): Json<Cs2GsiPayload>,
) -> StatusCode {
    if !state.expected_token.is_empty() {
        let got = payload.auth.as_ref().and_then(|a| a.token.as_deref());
        if got != Some(state.expected_token.as_str()) {
            warn!("Rejected CS2 GSI payload with invalid auth token");
            return StatusCode::UNAUTHORIZED;
        }
    }

    let now_ms = state.clock_start.elapsed().as_millis() as u64;
    let detected = {
        let mut tracker = state.tracker.lock().expect("cs2 tracker lock poisoned");
        tracker.process(&payload, now_ms)
    };

    for ev in detected {
        debug!(?ev, "CS2 event detected");
        if state.tx.send(ev).await.is_err() {
            break;
        }
    }

    StatusCode::OK
}

/// Starts the local CS2 GSI HTTP POST receiver on `127.0.0.1:{port}/cs2/gsi`.
pub async fn run_cs2_gsi_server(
    port: u16,
    expected_token: String,
    tx: mpsc::Sender<GameEvent>,
    clock_start: std::time::Instant,
) -> anyhow::Result<()> {
    let state = ServerState {
        expected_token,
        tracker: Arc::new(Mutex::new(Cs2StateTracker::new())),
        tx,
        clock_start,
    };

    let app = Router::new()
        .route("/cs2/gsi", post(handle_gsi))
        .with_state(state);

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    info!(%addr, "CS2 GSI server listening");
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_payload(
        steamid: &str,
        round: u32,
        round_kills: u32,
        round_killhs: u32,
        total_kills: u32,
        weapon: &str,
        weapon_type: &str,
        flashed: u32,
    ) -> Cs2GsiPayload {
        let mut weapons = HashMap::new();
        weapons.insert(
            "weapon_0".into(),
            WeaponInfo {
                name: Some(weapon.into()),
                weapon_type: Some(weapon_type.into()),
                state: Some("active".into()),
            },
        );
        Cs2GsiPayload {
            provider: Some(Provider {
                steamid: Some("76561198000000001".into()),
            }),
            map: Some(MapInfo {
                name: Some("de_mirage".into()),
                round: Some(round),
            }),
            round: Some(RoundInfo {
                phase: Some("live".into()),
                bomb: None,
            }),
            player: Some(PlayerInfo {
                steamid: Some(steamid.into()),
                activity: Some("playing".into()),
                state: Some(PlayerState {
                    health: Some(100),
                    flashed: Some(flashed),
                    round_kills: Some(round_kills),
                    round_killhs: Some(round_killhs),
                }),
                weapons: Some(weapons),
                match_stats: Some(MatchStats {
                    kills: Some(total_kills),
                    assists: Some(0),
                    deaths: Some(0),
                    mvps: Some(0),
                }),
            }),
            auth: None,
        }
    }

    #[test]
    fn detects_headshot_multikill_flashed_and_ignores_spectated_teammates() {
        let mut tracker = Cs2StateTracker::new();

        // Initial seed payload -> produces 0 events
        let seed = make_payload("76561198000000001", 3, 0, 0, 5, "weapon_ak47", "Rifle", 0);
        assert!(tracker.process(&seed, 1_000).is_empty());

        // Kill 1: Flashed headshot with AK-47
        let k1 = make_payload("76561198000000001", 3, 1, 1, 6, "weapon_ak47", "Rifle", 160);
        let evs1 = tracker.process(&k1, 5_000);
        let kinds1: Vec<EventKind> = evs1.iter().map(|e| e.kind).collect();
        assert!(kinds1.contains(&EventKind::Cs2Kill));
        assert!(kinds1.contains(&EventKind::Cs2Headshot));
        assert!(kinds1.contains(&EventKind::Cs2FlashedKill));

        // Kill 2: Double kill with Deagle
        let k2 = make_payload("76561198000000001", 3, 2, 1, 7, "weapon_deagle", "Pistol", 0);
        let evs2 = tracker.process(&k2, 8_000);
        let kinds2: Vec<EventKind> = evs2.iter().map(|e| e.kind).collect();
        assert!(kinds2.contains(&EventKind::Cs2DoubleKill));
        assert!(kinds2.contains(&EventKind::Cs2DeaglePistolKill));

        // Spectating teammate (different steamid) -> MUST ignore!
        let spectate = make_payload("76561198999999999", 3, 4, 4, 20, "weapon_awp", "SniperRifle", 0);
        assert!(tracker.process(&spectate, 10_000).is_empty());
    }
}
