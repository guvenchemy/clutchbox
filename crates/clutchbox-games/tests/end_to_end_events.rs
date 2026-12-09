use clutchbox_core::chainer::EventChainer;
use clutchbox_core::config::AppConfig;
use clutchbox_core::events::EventKind;
use clutchbox_core::ring_buffer::{AudioPacket, RamRingBuffer, VideoPacket};
use clutchbox_games::cs2_gsi::run_cs2_gsi_server;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

#[tokio::test]
async fn cs2_gsi_http_to_chainer_to_ring_buffer_snapshot() {
    let mut cfg = AppConfig::default();
    cfg.clipping.pre_roll_secs = 2;
    cfg.clipping.post_roll_secs = 1;
    cfg.clipping.chain_window_secs = 5;
    cfg.clipping.max_clip_secs = 30;
    cfg.cs2.gsi_token = "test_token_123".into();

    // Pick a free ephemeral port on 127.0.0.1
    let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = probe.local_addr().expect("local addr").port();
    drop(probe);

    let (tx, mut rx) = mpsc::channel(64);
    let clock_start = Instant::now();
    let token = cfg.cs2.gsi_token.clone();

    let server_handle = tokio::spawn(async move {
        let _ = run_cs2_gsi_server(port, token, tx, clock_start).await;
    });

    // Give server a brief moment to start listening
    tokio::time::sleep(Duration::from_millis(80)).await;

    let client = reqwest::Client::new();
    let url = format!("http://127.0.0.1:{port}/cs2/gsi");

    // 1. Seed payload
    let seed = serde_json::json!({
        "auth": { "token": "test_token_123" },
        "provider": { "steamid": "76561198000000001" },
        "map": { "name": "de_inferno", "round": 4, "team_ct": { "score": 11 }, "team_t": { "score": 9 } },
        "round": { "phase": "live" },
        "player": {
            "steamid": "76561198000000001",
            "state": { "health": 100, "flashed": 0, "round_kills": 0, "round_killhs": 0 },
            "weapons": { "w0": { "name": "weapon_ak47", "type": "Rifle", "state": "active" } },
            "match_stats": { "kills": 3, "assists": 1, "deaths": 2, "mvps": 0 }
        }
    });
    assert_eq!(client.post(&url).json(&seed).send().await.unwrap().status(), 200);

    // 2. Kill 1 (Headshot)
    let k1 = serde_json::json!({
        "auth": { "token": "test_token_123" },
        "provider": { "steamid": "76561198000000001" },
        "map": { "name": "de_inferno", "round": 4, "team_ct": { "score": 11 }, "team_t": { "score": 9 } },
        "round": { "phase": "live" },
        "player": {
            "steamid": "76561198000000001",
            "state": { "health": 100, "flashed": 0, "round_kills": 1, "round_killhs": 1 },
            "weapons": { "w0": { "name": "weapon_ak47", "type": "Rifle", "state": "active" } },
            "match_stats": { "kills": 4, "assists": 1, "deaths": 2, "mvps": 0 }
        }
    });
    assert_eq!(client.post(&url).json(&k1).send().await.unwrap().status(), 200);

    // 3. Kill 2 (Double Kill)
    let k2 = serde_json::json!({
        "auth": { "token": "test_token_123" },
        "provider": { "steamid": "76561198000000001" },
        "map": { "name": "de_inferno", "round": 4, "team_ct": { "score": 11 }, "team_t": { "score": 9 } },
        "round": { "phase": "live" },
        "player": {
            "steamid": "76561198000000001",
            "state": { "health": 85, "flashed": 0, "round_kills": 2, "round_killhs": 2 },
            "weapons": { "w0": { "name": "weapon_ak47", "type": "Rifle", "state": "active" } },
            "match_stats": { "kills": 5, "assists": 1, "deaths": 2, "mvps": 0 }
        }
    });
    assert_eq!(client.post(&url).json(&k2).send().await.unwrap().status(), 200);

    // 4. Unauthorized request must be rejected with 401
    let bad = serde_json::json!({ "auth": { "token": "wrong" } });
    assert_eq!(client.post(&url).json(&bad).send().await.unwrap().status(), 401);

    // Collect emitted events and feed through chainer
    let mut chainer = EventChainer::new();
    let mut got_kinds = Vec::new();
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(150), rx.recv()).await {
        got_kinds.push(ev.kind);
        let _ = chainer.on_event(ev, &cfg);
    }

    assert!(got_kinds.contains(&EventKind::Cs2Headshot));
    assert!(got_kinds.contains(&EventKind::Cs2DoubleKill));

    // Still within post_roll (1s) + chain_window (5s): must stay open for follow-ups.
    let still_open_ms = clock_start.elapsed().as_millis() as u64 + 2_000;
    assert!(chainer.tick(still_open_ms).is_none());

    // Advance past post-roll + chain_window and verify single chained clip.
    let now_ms = clock_start.elapsed().as_millis() as u64 + 7_000;
    let clip = chainer.tick(now_ms).expect("chained clip should finalize");
    assert_eq!(clip.primary_tag, "2k");
    assert_eq!(clip.map_name.as_deref(), Some("Inferno"));
    assert_eq!(clip.weapons, vec!["AK-47".to_string()]);
    assert_eq!(clip.match_info.as_deref(), Some("11-9"));

    // Verify ring buffer can slice around that clip cleanly
    let mut ring = RamRingBuffer::new(30, 8 * 1024 * 1024);
    for sec in 0..5u64 {
        ring.push_video(VideoPacket {
            pts_us: sec * 1_000_000,
            dts_us: sec * 1_000_000,
            is_keyframe: true,
            payload: vec![7; 512],
        });
        ring.push_audio(AudioPacket {
            track_id: 0,
            pts_us: sec * 1_000_000,
            payload: vec![8; 64],
        });
    }
    let snap = ring
        .snapshot(clip.start_ms * 1000, clip.end_ms * 1000)
        .expect("ring buffer snapshot");
    assert!(snap.video_packets[0].is_keyframe);
    assert!(snap.audio_tracks.contains_key(&0));

    server_handle.abort();
}
