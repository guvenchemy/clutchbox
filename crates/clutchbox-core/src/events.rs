use crate::config::AppConfig;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum GameKind {
    Cs2,
    Lol,
}

impl GameKind {
    pub fn folder_name(self) -> &'static str {
        match self {
            Self::Cs2 => "CS2",
            Self::Lol => "LoL",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Cs2 => "Counter-Strike 2",
            Self::Lol => "League of Legends",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    // Manual replay & audio hype
    ManualReplay,
    VoiceHype,

    // CS2 events
    Cs2Kill,
    Cs2Headshot,
    Cs2DoubleKill,
    Cs2TripleKill,
    Cs2QuadKill,
    Cs2Ace,
    Cs2KnifeKill,
    Cs2ZeusKill,
    Cs2SniperKill,
    Cs2DeaglePistolKill,
    Cs2GrenadeKill,
    Cs2FlashedKill,
    Cs2BombPlanted,
    Cs2BombDefused,
    Cs2RoundMvp,
    Cs2Death,

    // LoL events
    LolKill,
    LolDoubleKill,
    LolTripleKill,
    LolQuadraKill,
    LolPentaKill,
    LolFirstBlood,
    LolShutdown,
    LolAssist,
    LolDeath,
    LolAce,
    LolDragonKill,
    LolDragonSteal,
    LolBaronKill,
    LolBaronSteal,
    LolHeraldKill,
    LolVoidgrubsKill,
    LolTurretKill,
    LolInhibitorKill,
}

impl EventKind {
    pub fn slug(self) -> &'static str {
        match self {
            Self::ManualReplay => "manual",
            Self::VoiceHype => "hype",
            Self::Cs2Kill => "1k",
            Self::Cs2Headshot => "hs",
            Self::Cs2DoubleKill => "2k",
            Self::Cs2TripleKill => "3k",
            Self::Cs2QuadKill => "4k",
            Self::Cs2Ace => "ace",
            Self::Cs2KnifeKill => "knife",
            Self::Cs2ZeusKill => "zeus",
            Self::Cs2SniperKill => "sniper",
            Self::Cs2DeaglePistolKill => "pistol",
            Self::Cs2GrenadeKill => "nade",
            Self::Cs2FlashedKill => "flashed_kill",
            Self::Cs2BombPlanted => "bomb_plant",
            Self::Cs2BombDefused => "bomb_defuse",
            Self::Cs2RoundMvp => "mvp",
            Self::Cs2Death => "death",
            Self::LolKill => "kill",
            Self::LolDoubleKill => "double_kill",
            Self::LolTripleKill => "triple_kill",
            Self::LolQuadraKill => "quadra_kill",
            Self::LolPentaKill => "penta_kill",
            Self::LolFirstBlood => "first_blood",
            Self::LolShutdown => "shutdown",
            Self::LolAssist => "assist",
            Self::LolDeath => "death",
            Self::LolAce => "ace",
            Self::LolDragonKill => "dragon",
            Self::LolDragonSteal => "dragon_steal",
            Self::LolBaronKill => "baron",
            Self::LolBaronSteal => "baron_steal",
            Self::LolHeraldKill => "herald",
            Self::LolVoidgrubsKill => "voidgrubs",
            Self::LolTurretKill => "turret",
            Self::LolInhibitorKill => "inhibitor",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ManualReplay => "Manual Replay",
            Self::VoiceHype => "Kahkaha / Coşku",
            Self::Cs2Kill => "Kill",
            Self::Cs2Headshot => "Headshot",
            Self::Cs2DoubleKill => "2K",
            Self::Cs2TripleKill => "3K",
            Self::Cs2QuadKill => "4K",
            Self::Cs2Ace => "ACE",
            Self::Cs2KnifeKill => "Knife Kill",
            Self::Cs2ZeusKill => "Zeus Kill",
            Self::Cs2SniperKill => "Sniper Kill",
            Self::Cs2DeaglePistolKill => "Deagle / Pistol Kill",
            Self::Cs2GrenadeKill => "Grenade Kill",
            Self::Cs2FlashedKill => "Flashed Kill",
            Self::Cs2BombPlanted => "Bomb Planted",
            Self::Cs2BombDefused => "Bomb Defused",
            Self::Cs2RoundMvp => "Round MVP",
            Self::Cs2Death => "Death",
            Self::LolKill => "Kill",
            Self::LolDoubleKill => "Double Kill",
            Self::LolTripleKill => "Triple Kill",
            Self::LolQuadraKill => "Quadra Kill",
            Self::LolPentaKill => "Penta Kill",
            Self::LolFirstBlood => "First Blood",
            Self::LolShutdown => "Shutdown",
            Self::LolAssist => "Assist",
            Self::LolDeath => "Death",
            Self::LolAce => "ACE",
            Self::LolDragonKill => "Dragon Kill",
            Self::LolDragonSteal => "Dragon Steal",
            Self::LolBaronKill => "Baron Kill",
            Self::LolBaronSteal => "Baron Steal",
            Self::LolHeraldKill => "Herald Kill",
            Self::LolVoidgrubsKill => "Voidgrubs Kill",
            Self::LolTurretKill => "Turret Destroyed",
            Self::LolInhibitorKill => "Inhibitor Destroyed",
        }
    }

    /// Higher priority events become the primary filename tag of a chained clip (e.g., `ace` beats `hs`).
    pub fn priority(self) -> u8 {
        match self {
            Self::Cs2Ace | Self::LolPentaKill => 100,
            Self::Cs2QuadKill | Self::LolQuadraKill => 95,
            Self::LolBaronSteal | Self::LolDragonSteal => 92,
            Self::Cs2TripleKill | Self::LolTripleKill => 90,
            Self::Cs2KnifeKill | Self::Cs2ZeusKill => 88,
            Self::LolAce => 85,
            Self::Cs2DoubleKill | Self::LolDoubleKill => 80,
            Self::Cs2FlashedKill => 75,
            Self::LolFirstBlood | Self::LolBaronKill | Self::Cs2BombDefused => 72,
            Self::Cs2RoundMvp | Self::LolShutdown => 70,
            Self::VoiceHype => 65,
            Self::Cs2Headshot | Self::Cs2SniperKill | Self::Cs2GrenadeKill => 60,
            Self::Cs2DeaglePistolKill | Self::LolDragonKill | Self::LolHeraldKill => 50,
            Self::Cs2Kill | Self::LolKill | Self::LolVoidgrubsKill => 40,
            Self::Cs2BombPlanted | Self::LolTurretKill | Self::LolInhibitorKill => 30,
            Self::LolAssist => 20,
            Self::Cs2Death | Self::LolDeath => 10,
            Self::ManualReplay => 5,
        }
    }

    pub fn is_enabled(self, cfg: &AppConfig) -> bool {
        match self {
            Self::ManualReplay => true,
            Self::VoiceHype => cfg.audio.hype_detector.enabled,
            Self::Cs2Kill => cfg.cs2.enabled && cfg.cs2.events.kill,
            Self::Cs2Headshot => cfg.cs2.enabled && cfg.cs2.events.headshot,
            Self::Cs2DoubleKill => cfg.cs2.enabled && cfg.cs2.events.double_kill,
            Self::Cs2TripleKill => cfg.cs2.enabled && cfg.cs2.events.triple_kill,
            Self::Cs2QuadKill => cfg.cs2.enabled && cfg.cs2.events.quad_kill,
            Self::Cs2Ace => cfg.cs2.enabled && cfg.cs2.events.ace,
            Self::Cs2KnifeKill => cfg.cs2.enabled && cfg.cs2.events.knife_kill,
            Self::Cs2ZeusKill => cfg.cs2.enabled && cfg.cs2.events.zeus_kill,
            Self::Cs2SniperKill => cfg.cs2.enabled && cfg.cs2.events.sniper_kill,
            Self::Cs2DeaglePistolKill => cfg.cs2.enabled && cfg.cs2.events.deagle_pistol_kill,
            Self::Cs2GrenadeKill => cfg.cs2.enabled && cfg.cs2.events.grenade_kill,
            Self::Cs2FlashedKill => cfg.cs2.enabled && cfg.cs2.events.flashed_kill,
            Self::Cs2BombPlanted => cfg.cs2.enabled && cfg.cs2.events.bomb_planted,
            Self::Cs2BombDefused => cfg.cs2.enabled && cfg.cs2.events.bomb_defused,
            Self::Cs2RoundMvp => cfg.cs2.enabled && cfg.cs2.events.round_mvp,
            Self::Cs2Death => cfg.cs2.enabled && cfg.cs2.events.death,

            Self::LolKill => cfg.lol.enabled && cfg.lol.events.kill,
            Self::LolDoubleKill => cfg.lol.enabled && cfg.lol.events.double_kill,
            Self::LolTripleKill => cfg.lol.enabled && cfg.lol.events.triple_kill,
            Self::LolQuadraKill => cfg.lol.enabled && cfg.lol.events.quadra_kill,
            Self::LolPentaKill => cfg.lol.enabled && cfg.lol.events.penta_kill,
            Self::LolFirstBlood => cfg.lol.enabled && cfg.lol.events.first_blood,
            Self::LolShutdown => cfg.lol.enabled && cfg.lol.events.shutdown,
            Self::LolAssist => cfg.lol.enabled && cfg.lol.events.assist,
            Self::LolDeath => cfg.lol.enabled && cfg.lol.events.death,
            Self::LolAce => cfg.lol.enabled && cfg.lol.events.ace,
            Self::LolDragonKill => cfg.lol.enabled && cfg.lol.events.dragon_kill,
            Self::LolDragonSteal => cfg.lol.enabled && cfg.lol.events.dragon_steal,
            Self::LolBaronKill => cfg.lol.enabled && cfg.lol.events.baron_kill,
            Self::LolBaronSteal => cfg.lol.enabled && cfg.lol.events.baron_steal,
            Self::LolHeraldKill => cfg.lol.enabled && cfg.lol.events.herald_kill,
            Self::LolVoidgrubsKill => cfg.lol.enabled && cfg.lol.events.voidgrubs_kill,
            Self::LolTurretKill => cfg.lol.enabled && cfg.lol.events.turret_kill,
            Self::LolInhibitorKill => cfg.lol.enabled && cfg.lol.events.inhibitor_kill,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct GameContext {
    /// CS2 map (e.g. "de_mirage") or LoL map ("Summoner's Rift").
    pub map_name: Option<String>,
    /// LoL active champion (e.g. "Yasuo").
    pub champion: Option<String>,
    /// CS2 active weapon (e.g. "AWP", "AK-47").
    pub weapon: Option<String>,
    /// Extra match snapshot (e.g. CS2 round score "11-9" or LoL game time "24:15").
    pub match_info: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GameEvent {
    pub game: GameKind,
    pub kind: EventKind,
    /// Monotonic session timestamp in milliseconds (matches capture ring buffer timeline).
    pub occurred_at_ms: u64,
    pub wall_time: DateTime<Utc>,
    /// Human-readable extra detail (e.g. "AK-47 Headshot", "Baron Steal").
    pub detail: Option<String>,
    /// Optional structured game context (map, champion, weapon, match score/time).
    #[serde(default)]
    pub context: Option<GameContext>,
}

impl GameEvent {
    pub fn new(game: GameKind, kind: EventKind, occurred_at_ms: u64, detail: Option<String>) -> Self {
        Self {
            game,
            kind,
            occurred_at_ms,
            wall_time: Utc::now(),
            detail,
            context: None,
        }
    }

    pub fn with_context(mut self, context: GameContext) -> Self {
        let empty = context.map_name.is_none()
            && context.champion.is_none()
            && context.weapon.is_none()
            && context.match_info.is_none();
        if !empty {
            self.context = Some(context);
        }
        self
    }
}
