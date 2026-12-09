use clutchbox_core::events::{EventKind, GameContext, GameEvent, GameKind};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{debug, info};

pub const LOL_LIVE_API_URL: &str = "https://127.0.0.1:2999/liveclientdata/allgamedata";

#[derive(Debug, Deserialize, Default)]
pub struct LolAllGameData {
    #[serde(rename = "activePlayer")]
    pub active_player: Option<ActivePlayer>,
    #[serde(rename = "allPlayers", default)]
    pub all_players: Vec<LolPlayer>,
    #[serde(rename = "gameData")]
    pub game_data: Option<LolGameData>,
    pub events: Option<LolEventContainer>,
}

#[derive(Debug, Deserialize, Default)]
pub struct LolGameData {
    #[serde(rename = "gameTime")]
    pub game_time: Option<f64>,
    #[serde(rename = "mapName")]
    pub map_name: Option<String>,
    #[serde(rename = "gameMode")]
    pub game_mode: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct ActivePlayer {
    #[serde(rename = "summonerName")]
    pub summoner_name: Option<String>,
    #[serde(rename = "riotId")]
    pub riot_id: Option<String>,
    #[serde(rename = "riotIdGameName")]
    pub riot_id_game_name: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct LolPlayer {
    #[serde(rename = "summonerName")]
    pub summoner_name: Option<String>,
    #[serde(rename = "riotId")]
    pub riot_id: Option<String>,
    #[serde(rename = "riotIdGameName")]
    pub riot_id_game_name: Option<String>,
    pub team: Option<String>,
    #[serde(rename = "championName")]
    pub champion_name: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct LolEventContainer {
    #[serde(rename = "Events", default)]
    pub events: Vec<LolRawEvent>,
}

#[derive(Debug, Deserialize, Default)]
pub struct LolRawEvent {
    #[serde(rename = "EventID")]
    pub event_id: i64,
    #[serde(rename = "EventName")]
    pub event_name: String,
    #[serde(rename = "EventTime", default)]
    pub event_time: f64,
    #[serde(rename = "KillerName")]
    pub killer_name: Option<String>,
    #[serde(rename = "VictimName")]
    pub victim_name: Option<String>,
    #[serde(rename = "Recipient")]
    pub recipient: Option<String>,
    #[serde(rename = "Assisters", default)]
    pub assisters: Vec<String>,
    #[serde(rename = "KillStreak")]
    pub kill_streak: Option<u32>,
    #[serde(rename = "Stolen")]
    pub stolen: Option<String>,
    #[serde(rename = "AcingTeam")]
    pub acing_team: Option<String>,
}

/// Stateful LoL Live Client Data tracker with Riot ID normalization and killstreak-based Shutdown tracking.
#[derive(Debug)]
pub struct LolStateTracker {
    initialized: bool,
    last_event_id: i64,
    champion_streaks: HashMap<String, u32>,
}

impl Default for LolStateTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl LolStateTracker {
    pub fn new() -> Self {
        Self {
            initialized: false,
            last_event_id: -1,
            champion_streaks: HashMap::new(),
        }
    }

    pub fn reset(&mut self) {
        self.initialized = false;
        self.last_event_id = -1;
        self.champion_streaks.clear();
    }

    pub fn process(&mut self, data: &LolAllGameData, now_ms: u64) -> Vec<GameEvent> {
        let Some(raw_events) = data.events.as_ref().map(|c| &c.events) else {
            return Vec::new();
        };

        let player_aliases = collect_player_aliases(data.active_player.as_ref());
        let player_team = find_player_team(&player_aliases, &data.all_players);
        let player_champion = find_player_champion(&player_aliases, &data.all_players);
        let map_name = data
            .game_data
            .as_ref()
            .and_then(|g| g.map_name.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(pretty_lol_map_name);

        // Detect new match reset if event IDs dropped back below our last seen ID.
        if let Some(max_id) = raw_events.iter().map(|e| e.event_id).max() {
            if self.initialized && max_id < self.last_event_id {
                self.reset();
            }
        }

        // On first poll (e.g. mid-match attach), replay streaks silently without emitting old events.
        if !self.initialized {
            for ev in raw_events {
                update_streaks(&mut self.champion_streaks, ev);
                self.last_event_id = self.last_event_id.max(ev.event_id);
            }
            self.initialized = true;
            return Vec::new();
        }

        let mut detected = Vec::new();

        for ev in raw_events {
            if ev.event_id <= self.last_event_id {
                continue;
            }
            self.last_event_id = ev.event_id;

            let killer_is_me = ev
                .killer_name
                .as_deref()
                .is_some_and(|n| matches_alias(n, &player_aliases));
            let victim_is_me = ev
                .victim_name
                .as_deref()
                .is_some_and(|n| matches_alias(n, &player_aliases));
            let assist_is_me = ev
                .assisters
                .iter()
                .any(|n| matches_alias(n, &player_aliases));
            let recipient_is_me = ev
                .recipient
                .as_deref()
                .is_some_and(|n| matches_alias(n, &player_aliases));
            let is_stolen = ev
                .stolen
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("true"));

            let event_secs = if ev.event_time.is_finite() && ev.event_time > 0.0 {
                Some(ev.event_time)
            } else {
                data.game_data.as_ref().and_then(|g| g.game_time)
            };
            let ctx = GameContext {
                map_name: map_name.clone(),
                champion: player_champion.clone(),
                weapon: None,
                match_info: event_secs.and_then(format_lol_game_time),
            };
            let mut push_event = |kind: EventKind, detail: Option<String>| {
                detected.push(
                    GameEvent::new(GameKind::Lol, kind, now_ms, detail).with_context(ctx.clone()),
                );
            };

            match ev.event_name.as_str() {
                "ChampionKill" => {
                    let victim_streak = ev
                        .victim_name
                        .as_deref()
                        .and_then(|v| self.champion_streaks.get(&normalize_full_name(v)))
                        .copied()
                        .unwrap_or(0);

                    if killer_is_me {
                        let victim = ev.victim_name.as_deref().unwrap_or("enemy");
                        push_event(EventKind::LolKill, Some(format!("Killed {victim}")));
                        if victim_streak >= 2 {
                            push_event(
                                EventKind::LolShutdown,
                                Some(format!("Shutdown on {victim} ({victim_streak} streak)")),
                            );
                        }
                    } else if assist_is_me {
                        push_event(
                            EventKind::LolAssist,
                            ev.victim_name.as_ref().map(|v| format!("Assist on {v}")),
                        );
                    } else if victim_is_me {
                        push_event(
                            EventKind::LolDeath,
                            ev.killer_name.as_ref().map(|k| format!("Killed by {k}")),
                        );
                    }
                }
                "Multikill" if killer_is_me => {
                    let kind = match ev.kill_streak.unwrap_or(0) {
                        2 => Some(EventKind::LolDoubleKill),
                        3 => Some(EventKind::LolTripleKill),
                        4 => Some(EventKind::LolQuadraKill),
                        n if n >= 5 => Some(EventKind::LolPentaKill),
                        _ => None,
                    };
                    if let Some(k) = kind {
                        push_event(k, None);
                    }
                }
                "FirstBlood" if recipient_is_me => {
                    push_event(EventKind::LolFirstBlood, Some("First Blood".into()));
                }
                "Ace" => {
                    if let (Some(my_team), Some(acing_team)) =
                        (player_team.as_deref(), ev.acing_team.as_deref())
                    {
                        if my_team.eq_ignore_ascii_case(acing_team) {
                            push_event(EventKind::LolAce, Some("Team ACE".into()));
                        }
                    }
                }
                "DragonKill" if killer_is_me || assist_is_me => {
                    push_event(EventKind::LolDragonKill, None);
                    if is_stolen {
                        push_event(EventKind::LolDragonSteal, Some("Dragon Steal".into()));
                    }
                }
                "BaronKill" if killer_is_me || assist_is_me => {
                    push_event(EventKind::LolBaronKill, None);
                    if is_stolen {
                        push_event(EventKind::LolBaronSteal, Some("Baron Steal".into()));
                    }
                }
                "HeraldKill" if killer_is_me || assist_is_me => {
                    push_event(EventKind::LolHeraldKill, None);
                }
                "HordeKill" if killer_is_me || assist_is_me => {
                    push_event(EventKind::LolVoidgrubsKill, None);
                }
                "TurretKilled" if killer_is_me => {
                    push_event(EventKind::LolTurretKill, None);
                }
                "InhibKilled" if killer_is_me => {
                    push_event(EventKind::LolInhibitorKill, None);
                }
                _ => {}
            }

            update_streaks(&mut self.champion_streaks, ev);
        }

        detected
    }
}

fn update_streaks(streaks: &mut HashMap<String, u32>, ev: &LolRawEvent) {
    if ev.event_name == "ChampionKill" {
        if let Some(killer) = ev.killer_name.as_deref() {
            *streaks.entry(normalize_full_name(killer)).or_insert(0) += 1;
        }
        if let Some(victim) = ev.victim_name.as_deref() {
            streaks.insert(normalize_full_name(victim), 0);
        }
    }
}

fn normalize_full_name(name: &str) -> String {
    name.trim().to_lowercase()
}

fn normalize_base_name(name: &str) -> String {
    name.split('#').next().unwrap_or(name).trim().to_lowercase()
}

fn collect_player_aliases(active: Option<&ActivePlayer>) -> Vec<String> {
    let mut aliases = Vec::new();
    let Some(active) = active else {
        return aliases;
    };
    for candidate in [
        active.riot_id.as_deref(),
        active.summoner_name.as_deref(),
        active.riot_id_game_name.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        let full = normalize_full_name(candidate);
        if !full.is_empty() && !aliases.contains(&full) {
            aliases.push(full);
        }
    }
    aliases
}

fn matches_alias(name: &str, aliases: &[String]) -> bool {
    let full = normalize_full_name(name);
    if full.is_empty() {
        return false;
    }
    if aliases.iter().any(|a| a == &full) {
        return true;
    }
    // Fall back to base name only when the event/player string itself omits `#TAG`.
    if !name.contains('#') {
        return aliases.iter().any(|a| normalize_base_name(a) == full);
    }
    false
}

fn find_local_player<'a>(aliases: &[String], players: &'a [LolPlayer]) -> Option<&'a LolPlayer> {
    // Prefer exact full Riot ID / summonerName match first to avoid base-name collisions across `#TAG`s.
    if let Some(exact) = players.iter().find(|p| {
        [p.riot_id.as_deref(), p.summoner_name.as_deref()]
            .into_iter()
            .flatten()
            .any(|n| {
                let full = normalize_full_name(n);
                !full.is_empty() && aliases.iter().any(|a| a.contains('#') && a == &full)
            })
    }) {
        return Some(exact);
    }

    players.iter().find(|p| {
        [
            p.riot_id.as_deref(),
            p.summoner_name.as_deref(),
            p.riot_id_game_name.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|n| matches_alias(n, aliases))
    })
}

fn find_player_team(aliases: &[String], players: &[LolPlayer]) -> Option<String> {
    find_local_player(aliases, players).and_then(|p| p.team.clone())
}

pub fn find_player_champion(aliases: &[String], players: &[LolPlayer]) -> Option<String> {
    find_local_player(aliases, players)
        .and_then(|p| p.champion_name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn pretty_lol_map_name(raw: &str) -> String {
    match raw.trim() {
        "Map11" => "Summoner's Rift".into(),
        "Map12" => "Howling Abyss (ARAM)".into(),
        "Map30" => "Arena".into(),
        other => other.to_string(),
    }
}

pub fn format_lol_game_time(secs: f64) -> Option<String> {
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    let total = secs.floor() as u64;
    let mins = total / 60;
    let rem = total % 60;
    Some(format!("{mins:02}:{rem:02}"))
}

/// Polls Riot's official local Live Client Data API (`https://127.0.0.1:2999/liveclientdata/allgamedata`).
pub async fn run_lol_live_poller(
    poll_interval_ms: u64,
    tx: mpsc::Sender<GameEvent>,
    clock_start: Instant,
) -> anyhow::Result<()> {
    run_lol_live_poller_gated(
        poll_interval_ms,
        tx,
        clock_start,
        Arc::new(AtomicBool::new(true)),
    )
    .await
}

/// Polls Riot's Live Client Data API only while `active_flag` is true, tolerating brief poll blips.
pub async fn run_lol_live_poller_gated(
    poll_interval_ms: u64,
    tx: mpsc::Sender<GameEvent>,
    clock_start: Instant,
    active_flag: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    const DISCONNECT_FAILURE_THRESHOLD: u32 = 5;

    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true) // Riot local HTTPS uses self-signed cert on 127.0.0.1
        .timeout(Duration::from_millis(800))
        .build()?;

    let mut tracker = LolStateTracker::new();
    let mut connected = false;
    let mut consecutive_failures: u32 = 0;
    let mut ticker = tokio::time::interval(Duration::from_millis(poll_interval_ms.max(200)));

    info!(url = LOL_LIVE_API_URL, poll_interval_ms, "LoL Live Client poller started");

    loop {
        ticker.tick().await;
        if !active_flag.load(Ordering::Relaxed) {
            if connected {
                info!("League of Legends process stopped; resetting live poller state");
                connected = false;
                tracker.reset();
            }
            consecutive_failures = 0;
            continue;
        }

        match client.get(LOL_LIVE_API_URL).send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(data) = resp.json::<LolAllGameData>().await {
                    consecutive_failures = 0;
                    if !connected {
                        info!("Connected to active League of Legends match API");
                        connected = true;
                    }
                    let now_ms = clock_start.elapsed().as_millis() as u64;
                    for ev in tracker.process(&data, now_ms) {
                        debug!(?ev, "LoL event detected");
                        if tx.send(ev).await.is_err() {
                            return Ok(());
                        }
                    }
                } else {
                    consecutive_failures = consecutive_failures.saturating_add(1);
                    if connected && consecutive_failures >= DISCONNECT_FAILURE_THRESHOLD {
                        info!("League of Legends match ended or API disconnected");
                        connected = false;
                        tracker.reset();
                    }
                }
            }
            _ => {
                consecutive_failures = consecutive_failures.saturating_add(1);
                if connected && consecutive_failures >= DISCONNECT_FAILURE_THRESHOLD {
                    info!("League of Legends match ended or API disconnected");
                    connected = false;
                    tracker.reset();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_riot_id_normalized_multikill_shutdown_and_baron_steal() {
        let mut tracker = LolStateTracker::new();

        // Initial snapshot with an existing enemy killstreak of 2
        let seed = LolAllGameData {
            active_player: Some(ActivePlayer {
                summoner_name: Some("Chemy#TR1".into()),
                riot_id: Some("Chemy#TR1".into()),
                riot_id_game_name: Some("Chemy".into()),
            }),
            all_players: vec![LolPlayer {
                summoner_name: Some("Chemy#TR1".into()),
                riot_id: Some("Chemy#TR1".into()),
                riot_id_game_name: Some("Chemy".into()),
                team: Some("ORDER".into()),
                champion_name: None,
            }],
            game_data: None,
            events: Some(LolEventContainer {
                events: vec![
                    LolRawEvent {
                        event_id: 1,
                        event_name: "ChampionKill".into(),
                        killer_name: Some("EnemyYasuo".into()),
                        victim_name: Some("Ally1".into()),
                        ..Default::default()
                    },
                    LolRawEvent {
                        event_id: 2,
                        event_name: "ChampionKill".into(),
                        killer_name: Some("EnemyYasuo".into()),
                        victim_name: Some("Ally2".into()),
                        ..Default::default()
                    },
                ],
            }),
        };
        assert!(tracker.process(&seed, 1_000).is_empty());

        // Next poll: Chemy kills EnemyYasuo (Shutdown!), gets DoubleKill, and steals Baron!
        let next = LolAllGameData {
            active_player: seed.active_player,
            all_players: seed.all_players,
            game_data: None,
            events: Some(LolEventContainer {
                events: vec![
                    LolRawEvent {
                        event_id: 3,
                        event_name: "ChampionKill".into(),
                        killer_name: Some("Chemy".into()), // Note: Riot API omits #TR1 here!
                        victim_name: Some("EnemyYasuo".into()),
                        ..Default::default()
                    },
                    LolRawEvent {
                        event_id: 4,
                        event_name: "Multikill".into(),
                        killer_name: Some("Chemy".into()),
                        kill_streak: Some(2),
                        ..Default::default()
                    },
                    LolRawEvent {
                        event_id: 5,
                        event_name: "BaronKill".into(),
                        killer_name: Some("Chemy".into()),
                        stolen: Some("True".into()),
                        ..Default::default()
                    },
                ],
            }),
        };

        let evs = tracker.process(&next, 12_000);
        let kinds: Vec<EventKind> = evs.iter().map(|e| e.kind).collect();
        assert!(kinds.contains(&EventKind::LolKill));
        assert!(kinds.contains(&EventKind::LolShutdown));
        assert!(kinds.contains(&EventKind::LolDoubleKill));
        assert!(kinds.contains(&EventKind::LolBaronKill));
        assert!(kinds.contains(&EventKind::LolBaronSteal));
    }

    #[test]
    fn attaches_game_context_with_map_champion_and_game_time() {
        assert_eq!(pretty_lol_map_name("Map11"), "Summoner's Rift");
        assert_eq!(pretty_lol_map_name("Map12"), "Howling Abyss (ARAM)");
        assert_eq!(pretty_lol_map_name("Map30"), "Arena");
        assert_eq!(format_lol_game_time(1125.0), Some("18:45".into()));
        assert_eq!(format_lol_game_time(-1.0), None);
        assert_eq!(format_lol_game_time(f64::NAN), None);

        let mut tracker = LolStateTracker::new();

        let seed = LolAllGameData {
            active_player: Some(ActivePlayer {
                summoner_name: Some("Chemy#TR1".into()),
                riot_id: Some("Chemy#TR1".into()),
                riot_id_game_name: Some("Chemy".into()),
            }),
            all_players: vec![LolPlayer {
                summoner_name: Some("Chemy#TR1".into()),
                riot_id: Some("Chemy#TR1".into()),
                riot_id_game_name: Some("Chemy".into()),
                team: Some("ORDER".into()),
                champion_name: Some("Yasuo".into()),
            }],
            game_data: Some(LolGameData {
                game_time: Some(1120.0),
                map_name: Some("Map11".into()),
                game_mode: Some("CLASSIC".into()),
            }),
            events: Some(LolEventContainer { events: vec![] }),
        };
        assert!(tracker.process(&seed, 1_000).is_empty());

        let next = LolAllGameData {
            active_player: seed.active_player,
            all_players: seed.all_players,
            game_data: seed.game_data,
            events: Some(LolEventContainer {
                events: vec![LolRawEvent {
                    event_id: 10,
                    event_name: "ChampionKill".into(),
                    event_time: 1125.0,
                    killer_name: Some("Chemy".into()),
                    victim_name: Some("EnemyZed".into()),
                    ..Default::default()
                }],
            }),
        };

        let evs = tracker.process(&next, 5_000);
        let kill = evs
            .iter()
            .find(|e| e.kind == EventKind::LolKill)
            .expect("expected LolKill event");

        assert_eq!(
            kill.context,
            Some(GameContext {
                map_name: Some("Summoner's Rift".into()),
                champion: Some("Yasuo".into()),
                weapon: None,
                match_info: Some("18:45".into()),
            })
        );
    }

    #[test]
    fn default_matches_new_and_processes_event_id_zero() {
        let mut t_default = LolStateTracker::default();
        let t_new = LolStateTracker::new();
        assert_eq!(t_default.last_event_id, -1);
        assert_eq!(t_new.last_event_id, -1);

        let seed = LolAllGameData {
            active_player: Some(ActivePlayer {
                riot_id: Some("Chemy#TR1".into()),
                ..Default::default()
            }),
            events: Some(LolEventContainer { events: vec![] }),
            ..Default::default()
        };
        assert!(t_default.process(&seed, 100).is_empty());

        let first = LolAllGameData {
            active_player: seed.active_player,
            events: Some(LolEventContainer {
                events: vec![LolRawEvent {
                    event_id: 0,
                    event_name: "ChampionKill".into(),
                    killer_name: Some("Chemy#TR1".into()),
                    victim_name: Some("Enemy#TR1".into()),
                    ..Default::default()
                }],
            }),
            ..Default::default()
        };
        let evs = t_default.process(&first, 200);
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].kind, EventKind::LolKill);
    }

    #[test]
    fn riot_id_tag_disambiguation_prevents_base_name_collision() {
        let mut tracker = LolStateTracker::new();

        let active = ActivePlayer {
            summoner_name: Some("Chemy#TR1".into()),
            riot_id: Some("Chemy#TR1".into()),
            riot_id_game_name: Some("Chemy".into()),
        };
        let all_players = vec![
            LolPlayer {
                summoner_name: Some("Chemy#EUW".into()),
                riot_id: Some("Chemy#EUW".into()),
                riot_id_game_name: Some("Chemy".into()),
                team: Some("CHAOS".into()),
                champion_name: Some("Lux".into()),
            },
            LolPlayer {
                summoner_name: Some("Chemy#TR1".into()),
                riot_id: Some("Chemy#TR1".into()),
                riot_id_game_name: Some("Chemy".into()),
                team: Some("ORDER".into()),
                champion_name: Some("Yasuo".into()),
            },
        ];

        let seed = LolAllGameData {
            active_player: Some(active),
            all_players,
            game_data: None,
            events: Some(LolEventContainer { events: vec![] }),
        };
        assert!(tracker.process(&seed, 1_000).is_empty());

        let next = LolAllGameData {
            active_player: seed.active_player,
            all_players: seed.all_players,
            game_data: None,
            events: Some(LolEventContainer {
                events: vec![
                    // Other player sharing base name `Chemy` but different tag `#EUW`
                    LolRawEvent {
                        event_id: 1,
                        event_name: "ChampionKill".into(),
                        killer_name: Some("Chemy#EUW".into()),
                        victim_name: Some("Ally1#TR1".into()),
                        ..Default::default()
                    },
                    // Local player with full Riot ID
                    LolRawEvent {
                        event_id: 2,
                        event_name: "ChampionKill".into(),
                        killer_name: Some("Chemy#TR1".into()),
                        victim_name: Some("Enemy1#TR1".into()),
                        ..Default::default()
                    },
                    // Local player when API omits `#TAG`
                    LolRawEvent {
                        event_id: 3,
                        event_name: "ChampionKill".into(),
                        killer_name: Some("Chemy".into()),
                        victim_name: Some("Enemy2#TR1".into()),
                        ..Default::default()
                    },
                ],
            }),
        };

        let evs = tracker.process(&next, 5_000);
        assert_eq!(evs.len(), 2);
        assert!(evs.iter().all(|e| e.kind == EventKind::LolKill));
        assert_eq!(
            evs[0].context.as_ref().and_then(|c| c.champion.as_deref()),
            Some("Yasuo")
        );
        assert_eq!(tracker.champion_streaks.get("chemy#euw"), Some(&1));
        assert_eq!(tracker.champion_streaks.get("chemy#tr1"), Some(&1));
        assert_eq!(tracker.champion_streaks.get("chemy"), Some(&1));
    }
}
