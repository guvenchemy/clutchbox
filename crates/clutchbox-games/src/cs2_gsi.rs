use axum::{
    extract::State,
    http::StatusCode,
    routing::post,
    Json, Router,
};
use clutchbox_core::events::{EventKind, GameContext, GameEvent, GameKind};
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
    pub team_ct: Option<TeamScore>,
    pub team_t: Option<TeamScore>,
}

#[derive(Debug, Deserialize, Default)]
pub struct TeamScore {
    pub score: Option<u32>,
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

        let provider_id = payload.provider.as_ref().and_then(|p| p.steamid.as_deref());
        let player_id = payload.player.as_ref().and_then(|p| p.steamid.as_deref());
        let is_local_player = match (provider_id, player_id) {
            (Some(prov), Some(pl)) => prov == pl,
            (None, Some(_)) => true,
            _ => false,
        };

        let current_map = payload.map.as_ref().and_then(|m| m.name.clone());
        let current_round = payload.map.as_ref().and_then(|m| m.round);
        let current_bomb = payload.round.as_ref().and_then(|r| r.bomb.clone());

        // Re-seed on map change BEFORE bomb transition emission so map change never emits stale bomb events.
        if self.initialized && current_map.is_some() && current_map != self.last_map {
            self.last_map = current_map;
            self.last_round = current_round;
            self.last_bomb_state = current_bomb;
            if let Some(player) = payload.player.as_ref().filter(|_| is_local_player) {
                let state = player.state.as_ref();
                let stats = player.match_stats.as_ref();
                self.last_round_kills = state.and_then(|s| s.round_kills).unwrap_or(0);
                self.last_round_killhs = state.and_then(|s| s.round_killhs).unwrap_or(0);
                self.last_total_kills = stats.and_then(|s| s.kills).unwrap_or(0);
                self.last_deaths = stats.and_then(|s| s.deaths).unwrap_or(0);
                self.last_mvps = stats.and_then(|s| s.mvps).unwrap_or(0);
            } else {
                self.initialized = false;
                self.last_round_kills = 0;
                self.last_round_killhs = 0;
                self.last_total_kills = 0;
                self.last_deaths = 0;
                self.last_mvps = 0;
            }
            return Vec::new();
        }

        let ctx = build_cs2_context(payload, self.last_map.as_deref(), is_local_player);

        // Track round bomb transitions regardless of whether local player is alive.
        if self.initialized && current_bomb != self.last_bomb_state {
            match current_bomb.as_deref() {
                Some("planted") => {
                    events.push(
                        GameEvent::new(
                            GameKind::Cs2,
                            EventKind::Cs2BombPlanted,
                            now_ms,
                            Some("Bomb planted".into()),
                        )
                        .with_context(ctx.clone()),
                    );
                }
                Some("defused") => {
                    events.push(
                        GameEvent::new(
                            GameKind::Cs2,
                            EventKind::Cs2BombDefused,
                            now_ms,
                            Some("Bomb defused".into()),
                        )
                        .with_context(ctx.clone()),
                    );
                }
                _ => {}
            }
        }
        self.last_bomb_state = current_bomb;

        // Verify local player matches provider SteamID so we never clip spectated teammates.
        let player = match payload.player.as_ref() {
            Some(p) => p,
            None => return events,
        };
        if !is_local_player {
            return events;
        }

        let state = player.state.as_ref();
        let stats = player.match_stats.as_ref();

        let round_kills = state.and_then(|s| s.round_kills).unwrap_or(self.last_round_kills);
        let round_killhs = state.and_then(|s| s.round_killhs).unwrap_or(self.last_round_killhs);
        let flashed = state.and_then(|s| s.flashed).unwrap_or(0);

        let total_kills = stats.and_then(|s| s.kills).unwrap_or(self.last_total_kills);
        let deaths = stats.and_then(|s| s.deaths).unwrap_or(self.last_deaths);
        let mvps = stats.and_then(|s| s.mvps).unwrap_or(self.last_mvps);

        // Seed state on first payload so mid-match attach never spams fake events.
        if !self.initialized {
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

        // Preserve carried-over round_kills when round increments without total_kills increasing.
        let mut round_transition = false;
        if current_round.is_some() && current_round != self.last_round {
            round_transition = true;
            self.last_round = current_round;
            if total_kills == self.last_total_kills {
                self.last_round_kills = round_kills;
                self.last_round_killhs = round_killhs;
            } else {
                self.last_round_kills = 0;
                self.last_round_killhs = 0;
            }
        }

        let active_weapon = active_weapon_info(player.weapons.as_ref());
        let weapon_name = active_weapon
            .and_then(|w| w.name.as_deref())
            .unwrap_or("unknown");
        let weapon_type = active_weapon
            .and_then(|w| w.weapon_type.as_deref())
            .unwrap_or("");

        let mut push_event = |kind: EventKind, detail: Option<String>| {
            events.push(
                GameEvent::new(GameKind::Cs2, kind, now_ms, detail).with_context(ctx.clone()),
            );
        };

        // Detect kills via total_kills increase or non-stale round_kills increase.
        let stale_carryover = round_transition && total_kills <= self.last_total_kills;
        let kill_detected = total_kills > self.last_total_kills
            || (round_kills > self.last_round_kills
                && total_kills >= self.last_total_kills
                && !stale_carryover);
        let kill_delta = if kill_detected {
            round_kills
                .saturating_sub(self.last_round_kills)
                .max(total_kills.saturating_sub(self.last_total_kills))
        } else {
            0
        };

        if kill_delta > 0 {
            let clean_weapon = pretty_cs2_weapon_name(weapon_name);
            let is_hs = round_killhs > self.last_round_killhs;
            let detail = if is_hs {
                format!("{clean_weapon} (Headshot)")
            } else {
                clean_weapon.clone()
            };

            push_event(EventKind::Cs2Kill, Some(detail.clone()));

            if is_hs {
                push_event(EventKind::Cs2Headshot, Some(detail.clone()));
            }

            // Multi-kill milestones in the current round.
            match round_kills {
                2 => push_event(EventKind::Cs2DoubleKill, Some(format!("2K ({clean_weapon})"))),
                3 => push_event(EventKind::Cs2TripleKill, Some(format!("3K ({clean_weapon})"))),
                4 => push_event(EventKind::Cs2QuadKill, Some(format!("4K ({clean_weapon})"))),
                k if k >= 5 => push_event(EventKind::Cs2Ace, Some(format!("ACE ({clean_weapon})"))),
                _ => {}
            }

            // Weapon-specific highlights.
            if weapon_type.eq_ignore_ascii_case("Knife") || weapon_name.contains("knife") || weapon_name.contains("bayonet") {
                push_event(EventKind::Cs2KnifeKill, Some(clean_weapon.clone()));
            } else if weapon_name.eq_ignore_ascii_case("weapon_taser") {
                push_event(EventKind::Cs2ZeusKill, Some("Zeus x27".into()));
            } else if weapon_type.eq_ignore_ascii_case("SniperRifle")
                || matches!(
                    weapon_name,
                    "weapon_awp" | "weapon_ssg08" | "weapon_scar20" | "weapon_g3sg1"
                )
            {
                push_event(EventKind::Cs2SniperKill, Some(detail.clone()));
            } else if weapon_type.eq_ignore_ascii_case("Pistol")
                || matches!(weapon_name, "weapon_deagle" | "weapon_revolver")
            {
                push_event(EventKind::Cs2DeaglePistolKill, Some(detail.clone()));
            } else if weapon_type.eq_ignore_ascii_case("Grenade") {
                push_event(EventKind::Cs2GrenadeKill, Some(clean_weapon.clone()));
            }

            // Flashed kill (significant blind level).
            if flashed >= 80 {
                push_event(
                    EventKind::Cs2FlashedKill,
                    Some(format!("Flashed ({flashed}/255) {clean_weapon}")),
                );
            }
        }

        if deaths > self.last_deaths {
            push_event(EventKind::Cs2Death, None);
        }

        if mvps > self.last_mvps {
            push_event(EventKind::Cs2RoundMvp, Some(format!("MVP #{mvps}")));
        }

        self.last_round_kills = round_kills;
        self.last_round_killhs = round_killhs;
        self.last_total_kills = total_kills;
        self.last_deaths = deaths;
        self.last_mvps = mvps;

        events
    }
}

fn build_cs2_context(
    payload: &Cs2GsiPayload,
    last_map: Option<&str>,
    is_local_player: bool,
) -> GameContext {
    let map_name = payload
        .map
        .as_ref()
        .and_then(|m| m.name.as_deref())
        .or(last_map)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(pretty_cs2_map_name);

    let weapon = if is_local_player {
        payload
            .player
            .as_ref()
            .and_then(|p| active_weapon_info(p.weapons.as_ref()))
            .and_then(|w| w.name.as_deref())
            .map(str::trim)
            .filter(|name| !name.is_empty() && !name.eq_ignore_ascii_case("unknown"))
            .map(pretty_cs2_weapon_name)
    } else {
        None
    };

    let match_info = payload.map.as_ref().and_then(|m| {
        let ct = m.team_ct.as_ref()?.score?;
        let t = m.team_t.as_ref()?.score?;
        Some(format!("{ct}-{t}"))
    });

    GameContext {
        map_name,
        champion: None,
        weapon,
        match_info,
    }
}

fn active_weapon_info(weapons: Option<&HashMap<String, WeaponInfo>>) -> Option<&WeaponInfo> {
    weapons?.values().find(|w| {
        w.state
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("active"))
    })
}

fn title_case_words(raw: &str) -> String {
    raw.split('_')
        .filter(|w| !w.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => {
                    let mut out = first.to_uppercase().to_string();
                    out.push_str(&chars.as_str().to_lowercase());
                    out
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn pretty_cs2_map_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("de_")
        .or_else(|| trimmed.strip_prefix("cs_"))
        .or_else(|| trimmed.strip_prefix("ar_"))
        .or_else(|| trimmed.strip_prefix("dz_"))
        .unwrap_or(trimmed);
    title_case_words(stripped)
}

pub fn pretty_cs2_weapon_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix("weapon_").unwrap_or(trimmed);
    let lower = stripped.to_ascii_lowercase();
    if lower == "knife" || lower.starts_with("knife_") {
        return "Knife".into();
    }
    match lower.as_str() {
        "awp" => "AWP".into(),
        "ak47" => "AK-47".into(),
        "m4a1" => "M4A4".into(),
        "m4a1_silencer" => "M4A1-S".into(),
        "deagle" => "Desert Eagle".into(),
        "usp_silencer" => "USP-S".into(),
        "glock" => "Glock-18".into(),
        "ssg08" => "SSG 08".into(),
        "taser" => "Zeus x27".into(),
        "hegrenade" => "HE Grenade".into(),
        "molotov" => "Molotov".into(),
        "incgrenade" => "Incendiary".into(),
        other => title_case_words(other),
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
                ..Default::default()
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

    #[test]
    fn attaches_game_context_with_pretty_map_weapon_and_score() {
        assert_eq!(pretty_cs2_map_name("de_mirage"), "Mirage");
        assert_eq!(pretty_cs2_map_name("de_dust2"), "Dust2");
        assert_eq!(pretty_cs2_map_name("de_ancient"), "Ancient");
        assert_eq!(pretty_cs2_map_name("cs_office"), "Office");
        assert_eq!(pretty_cs2_weapon_name("weapon_awp"), "AWP");
        assert_eq!(pretty_cs2_weapon_name("weapon_m4a1_silencer"), "M4A1-S");
        assert_eq!(pretty_cs2_weapon_name("weapon_knife_karambit"), "Knife");

        let mut tracker = Cs2StateTracker::new();

        let mut seed = make_payload("76561198000000001", 21, 0, 0, 10, "weapon_awp", "SniperRifle", 0);
        seed.map.as_mut().unwrap().team_ct = Some(TeamScore { score: Some(11) });
        seed.map.as_mut().unwrap().team_t = Some(TeamScore { score: Some(9) });
        assert!(tracker.process(&seed, 1_000).is_empty());

        let mut kill = make_payload("76561198000000001", 21, 1, 0, 11, "weapon_awp", "SniperRifle", 0);
        kill.map.as_mut().unwrap().team_ct = Some(TeamScore { score: Some(11) });
        kill.map.as_mut().unwrap().team_t = Some(TeamScore { score: Some(9) });

        let events = tracker.process(&kill, 5_000);
        let kill_event = events
            .iter()
            .find(|e| e.kind == EventKind::Cs2Kill)
            .expect("expected Cs2Kill event");

        assert_eq!(
            kill_event.context,
            Some(GameContext {
                map_name: Some("Mirage".into()),
                champion: None,
                weapon: Some("AWP".into()),
                match_info: Some("11-9".into()),
            })
        );
    }

    #[test]
    fn round_transition_with_stale_round_kills_does_not_emit_false_kill() {
        let mut tracker = Cs2StateTracker::new();

        let seed = make_payload("76561198000000001", 3, 0, 0, 5, "weapon_ak47", "Rifle", 0);
        assert!(tracker.process(&seed, 1_000).is_empty());

        let k1 = make_payload("76561198000000001", 3, 1, 0, 6, "weapon_ak47", "Rifle", 0);
        assert!(!tracker.process(&k1, 2_000).is_empty());

        let k2 = make_payload("76561198000000001", 3, 2, 1, 7, "weapon_ak47", "Rifle", 0);
        assert!(!tracker.process(&k2, 3_000).is_empty());

        // Round 4 starts, but CS2 GSI still reports stale round_kills=2 with total_kills=7.
        let r4_stale = make_payload("76561198000000001", 4, 2, 1, 7, "weapon_ak47", "Rifle", 0);
        assert!(
            tracker.process(&r4_stale, 4_000).is_empty(),
            "stale round_kills on round transition must not emit a false kill"
        );

        // Next tick resets round_kills to 0.
        let r4_reset = make_payload("76561198000000001", 4, 0, 0, 7, "weapon_ak47", "Rifle", 0);
        assert!(tracker.process(&r4_reset, 5_000).is_empty());

        // Subsequent real kill in round 4 fires normally (as 1K, not 2K).
        let r4_kill = make_payload("76561198000000001", 4, 1, 1, 8, "weapon_ak47", "Rifle", 0);
        let evs = tracker.process(&r4_kill, 6_000);
        let kinds: Vec<EventKind> = evs.iter().map(|e| e.kind).collect();
        assert!(kinds.contains(&EventKind::Cs2Kill));
        assert!(kinds.contains(&EventKind::Cs2Headshot));
        assert!(!kinds.contains(&EventKind::Cs2DoubleKill));
    }

    #[test]
    fn missing_player_steamid_is_rejected_when_provider_present() {
        let mut tracker = Cs2StateTracker::new();

        let seed = make_payload("76561198000000001", 1, 0, 0, 0, "weapon_ak47", "Rifle", 0);
        assert!(tracker.process(&seed, 1_000).is_empty());

        let mut missing_player_id =
            make_payload("76561198000000001", 1, 1, 1, 1, "weapon_ak47", "Rifle", 0);
        missing_player_id.player.as_mut().unwrap().steamid = None;
        assert!(
            tracker.process(&missing_player_id, 2_000).is_empty(),
            "payload with provider.steamid but missing player.steamid must not emit player kills"
        );
    }
}
