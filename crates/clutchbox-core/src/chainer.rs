use crate::clip_meta::ClipMarker;
use crate::config::{AppConfig, ClippingConfig};
use crate::events::{EventKind, GameEvent, GameKind};
use chrono::{DateTime, Utc};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedClipRequest {
    pub game: GameKind,
    pub start_ms: u64,
    pub end_ms: u64,
    pub created_at: DateTime<Utc>,
    pub primary_tag: String,
    pub markers: Vec<ClipMarker>,
    pub map_name: Option<String>,
    pub champion: Option<String>,
    pub weapons: Vec<String>,
    pub match_info: Option<String>,
}

impl CompletedClipRequest {
    pub fn duration_ms(&self) -> u64 {
        self.end_ms.saturating_sub(self.start_ms)
    }

    pub fn suggested_filename(&self) -> String {
        let ts = self.created_at.format("%Y-%m-%d_%H-%M-%S");
        format!("{}_{}_{}.mp4", self.game.folder_name(), ts, self.primary_tag)
    }
}

#[derive(Debug, Clone)]
struct ActiveWindow {
    game: GameKind,
    start_ms: u64,
    end_ms: u64,
    close_at_ms: u64,
    max_end_ms: u64,
    created_at: DateTime<Utc>,
    events: Vec<GameEvent>,
}

impl ActiveWindow {
    fn finalize(self) -> CompletedClipRequest {
        let primary_event = self
            .events
            .iter()
            .max_by_key(|e| e.kind.priority())
            .map(|e| e.kind.slug())
            .unwrap_or("clip");

        let mut map_name: Option<String> = None;
        let mut champion: Option<String> = None;
        let mut weapons: Vec<String> = Vec::new();
        let mut match_info: Option<String> = None;

        for ev in &self.events {
            if let Some(ctx) = &ev.context {
                if map_name.is_none() {
                    map_name = ctx.map_name.clone();
                }
                if champion.is_none() {
                    champion = ctx.champion.clone();
                }
                if let Some(w) = &ctx.weapon {
                    if !w.is_empty() && !weapons.iter().any(|existing| existing.eq_ignore_ascii_case(w)) {
                        weapons.push(w.clone());
                    }
                }
                if ctx.match_info.is_some() {
                    match_info = ctx.match_info.clone();
                }
            }
        }

        let markers = self
            .events
            .into_iter()
            .map(|ev| ClipMarker {
                offset_ms: ev.occurred_at_ms.saturating_sub(self.start_ms),
                kind: ev.kind,
                label: ev.kind.label().to_string(),
                detail: ev.detail,
            })
            .collect();

        CompletedClipRequest {
            game: self.game,
            start_ms: self.start_ms,
            end_ms: self.end_ms,
            created_at: self.created_at,
            primary_tag: primary_event.to_string(),
            markers,
            map_name,
            champion,
            weapons,
            match_info,
        }
    }
}

/// Smart clip window state machine.
/// Merges nearby events (e.g. 2K -> 3K -> 4K or a LoL teamfight) into one continuous clip
/// with timeline markers instead of creating overlapping duplicates.
#[derive(Debug, Default)]
pub struct EventChainer {
    active: Option<ActiveWindow>,
}

impl EventChainer {
    pub fn new() -> Self {
        Self { active: None }
    }

    /// Feeds a game event through config filtering and chaining rules.
    /// May return a finalized previous clip if a new unrelated event arrives past the merge boundary.
    pub fn on_event(
        &mut self,
        event: GameEvent,
        config: &AppConfig,
    ) -> Option<CompletedClipRequest> {
        if !event.kind.is_enabled(config) {
            return None;
        }
        self.push_enabled_event(event, &config.clipping)
    }

    fn push_enabled_event(
        &mut self,
        event: GameEvent,
        clipping: &ClippingConfig,
    ) -> Option<CompletedClipRequest> {
        let pre_ms = u64::from(clipping.pre_roll_secs) * 1000;
        let post_ms = u64::from(clipping.post_roll_secs) * 1000;
        let chain_ms = u64::from(clipping.chain_window_secs) * 1000;
        let max_ms = u64::from(clipping.max_clip_secs.max(clipping.pre_roll_secs + clipping.post_roll_secs)) * 1000;

        let mut completed = None;

        if let Some(active) = self.active.as_mut() {
            let same_game = active.game == event.game;
            let within_chain = event.occurred_at_ms <= active.end_ms.saturating_add(chain_ms);
            let within_max = event.occurred_at_ms < active.max_end_ms;

            if same_game && within_chain && within_max {
                let desired_end = event.occurred_at_ms.saturating_add(post_ms);
                active.end_ms = active.end_ms.max(desired_end).min(active.max_end_ms);
                active.close_at_ms = active
                    .end_ms
                    .saturating_add(chain_ms)
                    .min(active.max_end_ms);
                active.events.push(event);
                return None;
            } else {
                completed = self.active.take().map(ActiveWindow::finalize);
            }
        }

        let start_ms = event.occurred_at_ms.saturating_sub(pre_ms);
        let max_end_ms = start_ms.saturating_add(max_ms);
        let end_ms = event
            .occurred_at_ms
            .saturating_add(post_ms)
            .min(max_end_ms);
        let close_at_ms = end_ms.saturating_add(chain_ms).min(max_end_ms);

        self.active = Some(ActiveWindow {
            game: event.game,
            start_ms,
            end_ms,
            close_at_ms,
            max_end_ms,
            created_at: event.wall_time,
            events: vec![event],
        });

        completed
    }

    /// Triggers an immediate manual Instant Replay clip looking backwards `manual_replay_secs`.
    pub fn trigger_manual_replay(
        &self,
        game: GameKind,
        now_ms: u64,
        clipping: &ClippingConfig,
    ) -> CompletedClipRequest {
        let replay_ms = u64::from(clipping.manual_replay_secs) * 1000;
        let start_ms = now_ms.saturating_sub(replay_ms);
        CompletedClipRequest {
            game,
            start_ms,
            end_ms: now_ms,
            created_at: Utc::now(),
            primary_tag: EventKind::ManualReplay.slug().to_string(),
            markers: vec![ClipMarker {
                offset_ms: now_ms.saturating_sub(start_ms),
                kind: EventKind::ManualReplay,
                label: EventKind::ManualReplay.label().to_string(),
                detail: Some(format!("Manual {}s replay", clipping.manual_replay_secs)),
            }],
            map_name: None,
            champion: None,
            weapons: Vec::new(),
            match_info: None,
        }
    }

    /// Advances the clock and emits the active clip once its post-roll + chain window completes.
    pub fn tick(&mut self, now_ms: u64) -> Option<CompletedClipRequest> {
        if let Some(active) = &self.active {
            if now_ms >= active.close_at_ms {
                return self.active.take().map(ActiveWindow::finalize);
            }
        }
        None
    }

    /// Forces any active clip to emit (e.g. when the game exits).
    pub fn flush(&mut self, now_ms: u64) -> Option<CompletedClipRequest> {
        if let Some(mut active) = self.active.take() {
            active.end_ms = active.end_ms.min(now_ms.max(active.start_ms));
            return Some(active.finalize());
        }
        None
    }

    pub fn has_active_window(&self) -> bool {
        self.active.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chains_triple_kill_into_single_clip_with_markers() {
        let mut cfg = AppConfig::default();
        cfg.clipping.pre_roll_secs = 10;
        cfg.clipping.post_roll_secs = 5;
        cfg.clipping.chain_window_secs = 8;
        cfg.clipping.max_clip_secs = 60;

        let mut chainer = EventChainer::new();

        // Kill 1 (HS) at 20s -> window [10s .. 25s]
        assert!(chainer
            .on_event(
                GameEvent::new(GameKind::Cs2, EventKind::Cs2Headshot, 20_000, Some("AK-47".into())),
                &cfg
            )
            .is_none());

        // Kill 2 (2K) at 24s -> extends to [10s .. 29s]
        assert!(chainer
            .on_event(
                GameEvent::new(GameKind::Cs2, EventKind::Cs2DoubleKill, 24_000, None),
                &cfg
            )
            .is_none());

        // Kill 3 (3K) at 31s (within 29s + 8s chain window!) -> extends to [10s .. 36s]
        assert!(chainer
            .on_event(
                GameEvent::new(GameKind::Cs2, EventKind::Cs2TripleKill, 31_000, None),
                &cfg
            )
            .is_none());

        // Before 44s (36s post-roll + 8s chain window) -> still open for chaining
        assert!(chainer.tick(36_000).is_none());
        assert!(chainer.tick(43_999).is_none());

        // At 44s -> emits one merged clip whose end_ms stays 36s (no trailing chain dead air)!
        let clip = chainer.tick(44_000).expect("clip emitted");
        assert_eq!(clip.start_ms, 10_000);
        assert_eq!(clip.end_ms, 36_000);
        assert_eq!(clip.primary_tag, "3k");
        assert_eq!(clip.markers.len(), 3);
        assert_eq!(clip.markers[0].offset_ms, 10_000);
        assert_eq!(clip.markers[1].offset_ms, 14_000);
        assert_eq!(clip.markers[2].offset_ms, 21_000);
    }

    #[test]
    fn disabled_events_are_ignored() {
        let mut cfg = AppConfig::default();
        cfg.cs2.events.death = false;
        let mut chainer = EventChainer::new();
        assert!(chainer
            .on_event(GameEvent::new(GameKind::Cs2, EventKind::Cs2Death, 15_000, None), &cfg)
            .is_none());
        assert!(!chainer.has_active_window());
    }

    #[test]
    fn respects_max_clip_duration_cap() {
        let mut cfg = AppConfig::default();
        cfg.clipping.pre_roll_secs = 10;
        cfg.clipping.post_roll_secs = 5;
        cfg.clipping.chain_window_secs = 10;
        cfg.clipping.max_clip_secs = 30;

        let mut chainer = EventChainer::new();
        // Window starts at 10s, end 25s, max_end 40s
        assert!(chainer
            .on_event(
                GameEvent::new(GameKind::Lol, EventKind::LolDoubleKill, 20_000, None),
                &cfg
            )
            .is_none());
        // Within chain window (<= 35s) -> extends end to 34s
        assert!(chainer
            .on_event(
                GameEvent::new(GameKind::Lol, EventKind::LolTripleKill, 29_000, None),
                &cfg
            )
            .is_none());
        // Within chain window (<= 44s) and < max_end (40s) -> desired end 43s is capped at 40s
        assert!(chainer
            .on_event(
                GameEvent::new(GameKind::Lol, EventKind::LolQuadraKill, 38_000, None),
                &cfg
            )
            .is_none());
        let clip = chainer.tick(40_000).expect("capped clip");
        assert_eq!(clip.start_ms, 10_000);
        assert_eq!(clip.end_ms, 40_000);
        assert_eq!(clip.primary_tag, "quadra_kill");
    }

    #[test]
    fn chains_followup_in_chain_window_while_ticking_every_250ms() {
        let mut cfg = AppConfig::default();
        cfg.clipping.pre_roll_secs = 10;
        cfg.clipping.post_roll_secs = 5;
        cfg.clipping.chain_window_secs = 8;
        cfg.clipping.max_clip_secs = 60;

        let mut chainer = EventChainer::new();

        // Event 1 at 20s -> end_ms = 25s, close_at_ms = 33s
        assert!(chainer
            .on_event(
                GameEvent::new(GameKind::Cs2, EventKind::Cs2Headshot, 20_000, None),
                &cfg
            )
            .is_none());

        // Simulate daemon ticking every 250ms from 20s through 30s (past end_ms = 25s, within chain_window)
        for now_ms in (20_250..=30_000).step_by(250) {
            assert!(
                chainer.tick(now_ms).is_none(),
                "clip prematurely finalized at {now_ms}ms inside chain window"
            );
        }

        // Follow-up event arrives at 30.5s in (end_ms, end_ms + chain_ms] -> must chain!
        assert!(chainer
            .on_event(
                GameEvent::new(GameKind::Cs2, EventKind::Cs2DoubleKill, 30_500, None),
                &cfg
            )
            .is_none());

        // New end_ms = 35.5s, close_at_ms = 43.5s
        for now_ms in (30_750..43_500).step_by(250) {
            assert!(chainer.tick(now_ms).is_none());
        }
        let clip = chainer.tick(43_500).expect("merged clip emitted after chain window");
        assert_eq!(clip.start_ms, 10_000);
        assert_eq!(clip.end_ms, 35_500);
        assert_eq!(clip.markers.len(), 2);
        assert_eq!(clip.primary_tag, "2k");
    }
}
