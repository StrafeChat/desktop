use std::sync::{Arc, Mutex};

use super::*;
use crate::games::tests_support::TempDir;

fn player(over: impl FnOnce(&mut Player)) -> Player {
    let mut p = Player {
        id: "spotify".into(),
        identity: "Spotify".into(),
        playing: true,
        title: "Song".into(),
        artist: "A, B".into(),
        album: "Album".into(),
        art_url: "https://i.scdn.co/image/abc".into(),
        length_ms: 200_000,
        position_ms: Some(30_000),
    };
    over(&mut p);
    p
}

#[test]
fn picks_the_playing_track_with_times() {
    let (t, id) = pick_track(&[player(|_| {})], None, None, 1_000_000);
    let t = t.unwrap();
    assert_eq!(id.as_deref(), Some("spotify"));
    assert_eq!((t.title.as_str(), t.player.as_str(), t.started_at, t.ends_at), ("Song", "Spotify", 970_000, 1_170_000));
    assert!(pick_track(&[player(|p| p.playing = false)], None, None, 1).0.is_none());
    assert!(pick_track(&[player(|p| p.title = "  ".into())], None, None, 1).0.is_none());
    assert!(pick_track(&[], None, None, 1).0.is_none());
}

#[test]
fn start_holds_through_jitter_and_moves_on_a_seek() {
    let first = pick_track(&[player(|_| {})], None, None, 1_000_000).0.unwrap();
    let jitter = pick_track(&[player(|p| p.position_ms = Some(35_400))], Some(&first), Some("spotify"), 1_005_000).0.unwrap();
    assert_eq!(jitter.started_at, first.started_at);
    let stuck0 = pick_track(&[player(|p| p.position_ms = Some(0))], None, None, 1_000_000).0.unwrap();
    let stuck1 = pick_track(&[player(|p| p.position_ms = Some(0))], Some(&stuck0), Some("spotify"), 1_010_000).0.unwrap();
    assert_eq!(stuck1.started_at, stuck0.started_at);
    let none = pick_track(&[player(|p| p.position_ms = None)], Some(&stuck0), Some("spotify"), 1_010_000).0.unwrap();
    assert_eq!(none.started_at, stuck0.started_at);
    let seek = pick_track(&[player(|p| p.position_ms = Some(90_000))], Some(&first), Some("spotify"), 1_005_000).0.unwrap();
    assert_eq!(seek.started_at, 915_000);
    let next = pick_track(&[player(|p| { p.title = "Other".into(); p.position_ms = Some(1000) })], Some(&first), Some("spotify"), 1_005_000).0.unwrap();
    assert_eq!(next.started_at, 1_004_000);
}

#[test]
fn prefers_the_shared_player_and_clips_text() {
    let a = player(|p| p.id = "a".into());
    let b = player(|p| { p.id = "b".into(); p.title = "x".repeat(300); p.identity = "y".repeat(50) });
    let (t, id) = pick_track(&[a.clone(), b.clone()], None, Some("b"), 1);
    assert_eq!(id.as_deref(), Some("b"));
    let t = t.unwrap();
    assert_eq!(t.title.chars().count(), 128);
    assert_eq!(t.player.chars().count(), 32);
    assert_eq!(pick_track(&[a, b], None, None, 1).1.as_deref(), Some("a"));
}

#[test]
fn art_is_https_only() {
    assert_eq!(art_of("https://i.scdn.co/image/x"), "https://i.scdn.co/image/x");
    assert_eq!(art_of("https://open.spotify.com/image/ab67"), "https://i.scdn.co/image/ab67");
    assert_eq!(art_of("file:///Users/me/a.png"), "");
    assert_eq!(art_of("http://a.example/x.png"), "");
    assert_eq!(art_of("https://a.example/x y"), "");
    assert_eq!(art_of(&format!("https://a.example/{}", "a".repeat(600))), "");
}

#[test]
fn parses_the_macos_answer() {
    let ps = parse_players(
        r#"[{"id":"com.spotify.client","identity":"Spotify","playing":true,"title":"S","artist":"A","album":"B","length_ms":1000,"position_ms":null,"art_url":"https://i.scdn.co/image/x"},{"bad":1},3]"#,
    )
    .unwrap();
    assert_eq!(ps.len(), 1);
    assert_eq!(ps[0].position_ms, None);
    assert_eq!(ps[0].length_ms, 1000);
    assert!(parse_players("not json").is_none());
}

struct Rig {
    svc: Arc<Service>,
    sent: Arc<Mutex<Vec<Option<Track>>>>,
    reads: Arc<Mutex<u32>>,
    playing: Arc<Mutex<bool>>,
    _dir: TempDir,
}

fn rig(share: &[&str]) -> Rig {
    let dir = TempDir::new("music");
    std::fs::write(dir.path().join("accounts.json"), r#"{"version":1,"active":"a.example:1","accounts":[{"id":"a.example:1"},{"id":"b.example:2"}]}"#).unwrap();
    if !share.is_empty() {
        std::fs::write(dir.path().join(MUSIC_FILE), serde_json::json!({"version":1,"shareAccounts":share}).to_string()).unwrap();
    }
    let sent = Arc::new(Mutex::new(Vec::new()));
    let reads = Arc::new(Mutex::new(0));
    let playing = Arc::new(Mutex::new(true));
    let (s2, r2, p2) = (sent.clone(), reads.clone(), playing.clone());
    let svc = Service::new(
        dir.path().to_path_buf(),
        Box::new(move || {
            *r2.lock().unwrap() += 1;
            let on = *p2.lock().unwrap();
            Some(vec![player(|p| p.playing = on)])
        }),
        Box::new(move |t| s2.lock().unwrap().push(t)),
        Box::new(|| 1_000_000),
        Duration::from_secs(3600),
    );
    Rig { svc, sent, reads, playing, _dir: dir }
}

#[test]
fn off_until_turned_on_and_nothing_read_while_off() {
    let r = rig(&[]);
    r.svc.poll_once();
    assert_eq!(*r.reads.lock().unwrap(), 0);
    let st = r.svc.get_state();
    assert!(!st.share && st.current.is_none());
    assert_eq!(st.account.as_deref(), Some("a.example:1"));
    r.svc.set_share(true, "a.example:1").unwrap();
    assert_eq!(*r.reads.lock().unwrap(), 1);
    assert_eq!(r.sent.lock().unwrap().last().unwrap().as_ref().unwrap().title, "Song");
    assert_eq!(load_prefs(r._dir.path()), vec!["a.example:1".to_string()]);
    // The same song again is no push.
    r.svc.poll_once();
    assert_eq!(r.sent.lock().unwrap().len(), 1);
    // A pause clears.
    *r.playing.lock().unwrap() = false;
    r.svc.poll_once();
    assert_eq!(r.sent.lock().unwrap().last().unwrap(), &None);
    *r.playing.lock().unwrap() = true;
    r.svc.poll_once();
    r.svc.set_share(false, "a.example:1").unwrap();
    assert_eq!(r.sent.lock().unwrap().last().unwrap(), &None);
    assert!(r.svc.get_state().current.is_none());
}

#[test]
fn follows_the_account_and_forgets_removed_ones() {
    let r = rig(&["a.example:1"]);
    r.svc.poll_once();
    assert!(r.sent.lock().unwrap().last().unwrap().is_some());
    r.svc.accounts_saved(&serde_json::json!({"version":1,"active":"b.example:2","accounts":[{"id":"b.example:2"}]}));
    assert_eq!(r.sent.lock().unwrap().last().unwrap(), &None);
    assert!(!r.svc.get_state().share);
    assert!(load_prefs(r._dir.path()).is_empty());
}

#[test]
fn refuses_a_bad_account() {
    let r = rig(&[]);
    assert!(r.svc.set_share(true, "").is_err());
    assert!(r.svc.set_share(true, "has space").is_err());
}

#[test]
fn the_poller_thread_stops() {
    let r = rig(&["a.example:1"]);
    r.svc.spawn();
    std::thread::sleep(Duration::from_millis(100));
    assert!(*r.reads.lock().unwrap() >= 1);
    r.svc.stop();
}
