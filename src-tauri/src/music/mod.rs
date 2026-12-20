//! Listening activity: "Listening to X" on Strafe, for the Windows and macOS shell. The
//! Electron shell (Linux) does the same in electron/src/music, over MPRIS.
//!
//! - Windows: the system media controls (SMTC, windows.rs), from music apps only - a browser's
//!   session is usually a video, and Firefox's cannot even be told apart, so only known music
//!   apps count. SMTC gives no cover address, so there is no art.
//! - macOS: Spotify and Music, asked directly over Apple events (macos.rs). macOS asks the
//!   person once whether Strafe may talk to each.
//!
//! The page is told only the track playing now - title, artist, album, player, an https cover
//! when there is one, and the start and end times - or null, through the `listening-changed`
//! event on the main window, and asks through the music_* commands (web.strafe.chat
//! src/desktop/native.ts, music section). Sharing is off until turned on, per desktop account,
//! kept in music.json; while it is off no player is looked at.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::Duration,
};

use serde::Serialize;
use tauri::{AppHandle, Emitter, State, WebviewWindow};

/// The event the main window hears the track by: a Track or null.
pub const LISTENING_EVENT: &str = "listening-changed";
pub const POLL_INTERVAL: Duration = Duration::from_secs(5);
const MUSIC_FILE: &str = "music.json";
const ACCOUNTS_FILE: &str = "accounts.json";
const MAX_ACCOUNTS: usize = 50;
const TEXT_MAX: usize = 128;
const PLAYER_MAX: usize = 32;
/// A start that moved less than this is the same play (polling jitter), not a seek.
const DRIFT_MS: u64 = 3_000;

/// One player's state, as a platform source reads it.
#[derive(Debug, Clone, Default)]
pub struct Player {
    /// Stable for as long as the player runs (an app id).
    pub id: String,
    /// What the page shows ("Spotify").
    pub identity: String,
    pub playing: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub art_url: String,
    pub length_ms: u64,
    /// None when the player does not say.
    pub position_ms: Option<u64>,
}

/// What the page is told: exactly the `listening-changed` payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub player: String,
    pub art_url: String,
    pub started_at: u64,
    pub ends_at: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MusicState {
    pub share: bool,
    pub account: Option<String>,
    pub current: Option<Track>,
}

/// The players now, or None when they cannot be read.
pub type Source = Box<dyn Fn() -> Option<Vec<Player>> + Send + Sync>;
pub type Emit = Box<dyn Fn(Option<Track>) + Send + Sync>;

fn valid_account(a: &str) -> bool {
    let n = a.chars().count();
    (1..=300).contains(&n) && !a.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// Text cut to `max` code points, control characters dropped and whitespace collapsed (the page
/// and the server clean it again).
fn clip(s: &str, max: usize) -> String {
    let cleaned: String = s.chars().filter(|c| !c.is_control()).collect();
    let joined = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() > max {
        joined.chars().take(max).collect::<String>().trim().to_string()
    } else {
        joined
    }
}

/// An https cover the instance may proxy; Spotify's old open.spotify.com/image addresses are
/// the same image on i.scdn.co.
pub fn art_of(url: &str) -> String {
    if url.len() > 512 {
        return String::new();
    }
    if let Some(id) = url.strip_prefix("https://open.spotify.com/image/") {
        if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric()) {
            return format!("https://i.scdn.co/image/{id}");
        }
    }
    let ok = url.len() > "https://".len()
        && url.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        && !url.chars().any(|c| c.is_whitespace() || c == '#');
    if ok {
        url.to_string()
    } else {
        String::new()
    }
}

fn same_song(a: &Track, b: &Track) -> bool {
    a.title == b.title && a.artist == b.artist && a.album == b.album && a.player == b.player
}

/// The track to share from the players' states: a player that is playing (the one shared
/// before, if it still is, else the first), or None. The start stays put across polls unless
/// the position really moved (a seek or a replay); a player that reports no position, or 0 the
/// whole way, keeps the start it was first seen at. Returns the player's id with it.
pub fn pick_track(players: &[Player], prev: Option<&Track>, prev_id: Option<&str>, now: u64) -> (Option<Track>, Option<String>) {
    let playing: Vec<&Player> = players.iter().filter(|p| p.playing && !clip(&p.title, TEXT_MAX).is_empty()).collect();
    let Some(p) = playing.iter().find(|p| Some(p.id.as_str()) == prev_id).or(playing.first()).copied() else {
        return (None, None);
    };
    let mut track = Track {
        title: clip(&p.title, TEXT_MAX),
        artist: clip(&p.artist, TEXT_MAX),
        album: clip(&p.album, TEXT_MAX),
        player: clip(&p.identity, PLAYER_MAX),
        art_url: art_of(&p.art_url),
        started_at: 0,
        ends_at: 0,
    };
    let pos = p.position_ms.unwrap_or(0);
    let mut start = now.saturating_sub(pos);
    if let Some(prev) = prev.filter(|prev| same_song(prev, &track)) {
        let moved = start.abs_diff(prev.started_at) >= DRIFT_MS;
        if p.position_ms.is_none() || pos == 0 || !moved {
            start = prev.started_at;
        }
    }
    track.started_at = start;
    track.ends_at = if p.length_ms > 0 { start + p.length_ms } else { 0 };
    (Some(track), Some(p.id.clone()))
}

/// The macOS script's answer: `[{id, identity, playing, title, artist, album, length_ms,
/// position_ms, art_url}]`. Anything malformed is dropped.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn parse_players(json: &str) -> Option<Vec<Player>> {
    let v: serde_json::Value = serde_json::from_str(json.trim()).ok()?;
    let s = |o: &serde_json::Value, k: &str| o.get(k).and_then(serde_json::Value::as_str).unwrap_or("").to_string();
    Some(
        v.as_array()?
            .iter()
            .filter(|o| o.is_object())
            .map(|o| Player {
                id: s(o, "id"),
                identity: s(o, "identity"),
                playing: o.get("playing").and_then(serde_json::Value::as_bool).unwrap_or(false),
                title: s(o, "title"),
                artist: s(o, "artist"),
                album: s(o, "album"),
                art_url: s(o, "art_url"),
                length_ms: o.get("length_ms").and_then(serde_json::Value::as_u64).unwrap_or(0),
                position_ms: o.get("position_ms").and_then(serde_json::Value::as_u64),
            })
            .filter(|p| !p.id.is_empty())
            .collect(),
    )
}

// ---- music.json -----------------------------------------------------------------------------

fn load_prefs(dir: &Path) -> Vec<String> {
    let v: Option<serde_json::Value> = std::fs::read(dir.join(MUSIC_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok());
    normalize_accounts(v.as_ref().and_then(|v| v.get("shareAccounts")).and_then(serde_json::Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default())
}

fn normalize_accounts(list: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    list.into_iter().filter(|a| valid_account(a) && seen.insert(a.clone())).take(MAX_ACCOUNTS).collect()
}

fn save_prefs(dir: &Path, accounts: Vec<String>) -> Result<Vec<String>, String> {
    let accounts = normalize_accounts(accounts);
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let v = serde_json::json!({ "version": 1, "shareAccounts": accounts });
    crate::write_json(&dir.join(MUSIC_FILE), &v)?;
    Ok(accounts)
}

// ---- the service ----------------------------------------------------------------------------

struct Inner {
    share_accounts: Vec<String>,
    active: Option<String>,
    current: Option<Track>,
    current_id: Option<String>,
    last_sent: Option<Option<Track>>,
    stopped: bool,
    /// Bumped whenever sharing stops, so a read in flight then changes nothing.
    gen: u64,
}

pub struct Service {
    config_dir: PathBuf,
    inner: Mutex<Inner>,
    wake: Condvar,
    source: Source,
    emit: Emit,
    now: Box<dyn Fn() -> u64 + Send + Sync>,
    interval: Duration,
}

fn lock(m: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn debug(msg: &str) {
    if cfg!(debug_assertions) {
        eprintln!("{msg}");
    }
}

impl Service {
    pub fn new(config_dir: PathBuf, source: Source, emit: Emit, now: Box<dyn Fn() -> u64 + Send + Sync>, interval: Duration) -> Arc<Self> {
        let share_accounts = load_prefs(&config_dir);
        let svc = Arc::new(Self {
            config_dir,
            inner: Mutex::new(Inner { share_accounts, active: None, current: None, current_id: None, last_sent: None, stopped: false, gen: 0 }),
            wake: Condvar::new(),
            source,
            emit,
            now,
            interval,
        });
        let active = svc.read_active();
        lock(&svc.inner).active = active;
        svc
    }

    /// The poller: asleep while sharing is off, one read every `interval` while it is on.
    pub fn spawn(self: &Arc<Self>) {
        let me = Arc::clone(self);
        std::thread::Builder::new()
            .name("strafe-music".into())
            .spawn(move || {
                let mut st = lock(&me.inner);
                loop {
                    if st.stopped {
                        return;
                    }
                    if !Self::sharing(&st) {
                        st = me.wake.wait(st).unwrap_or_else(|e| e.into_inner());
                        continue;
                    }
                    drop(st);
                    me.poll_once();
                    st = lock(&me.inner);
                    if st.stopped {
                        return;
                    }
                    st = me.wake.wait_timeout(st, me.interval).unwrap_or_else(|e| e.into_inner()).0;
                }
            })
            .ok();
    }

    fn read_active(&self) -> Option<String> {
        let raw = std::fs::read(self.config_dir.join(ACCOUNTS_FILE)).ok()?;
        let v: serde_json::Value = serde_json::from_slice(&raw).ok()?;
        v.get("active").and_then(serde_json::Value::as_str).filter(|a| valid_account(a)).map(str::to_string)
    }

    fn sharing(st: &Inner) -> bool {
        !st.stopped && st.active.as_ref().is_some_and(|a| st.share_accounts.contains(a))
    }

    /// Read the players once and tell the page if the track changed.
    pub fn poll_once(&self) {
        let gen = {
            let st = lock(&self.inner);
            if !Self::sharing(&st) {
                return;
            }
            st.gen
        };
        let players = (self.source)();
        let mut st = lock(&self.inner);
        if st.gen != gen || !Self::sharing(&st) {
            return;
        }
        let Some(players) = players else {
            debug("music: could not read the players");
            return;
        };
        let (track, id) = pick_track(&players, st.current.as_ref(), st.current_id.as_deref(), (self.now)());
        st.current = track;
        st.current_id = id;
        self.publish(&mut st);
    }

    fn publish(&self, st: &mut Inner) {
        let payload = if Self::sharing(st) { st.current.clone() } else { None };
        if st.last_sent.as_ref() == Some(&payload) {
            return;
        }
        st.last_sent = Some(payload.clone());
        (self.emit)(payload);
    }

    /// Sharing may have changed: stop (and tell the page) or wake the poller.
    fn apply(&self, st: &mut Inner) {
        if Self::sharing(st) {
            self.wake.notify_all();
        } else {
            st.gen += 1;
            st.current = None;
            st.current_id = None;
            self.publish(st);
        }
    }

    pub fn get_state(&self) -> MusicState {
        let st = lock(&self.inner);
        let share = Self::sharing(&st);
        MusicState { share, account: st.active.clone(), current: if share { st.current.clone() } else { None } }
    }

    pub fn set_share(&self, on: bool, account: &str) -> Result<(), String> {
        if !valid_account(account) {
            return Err("Sign in to an account first.".into());
        }
        let active = self.read_active();
        {
            let mut st = lock(&self.inner);
            let mut list = st.share_accounts.clone();
            list.retain(|a| a != account);
            if on {
                list.push(account.to_string());
            }
            if list.len() > MAX_ACCOUNTS {
                return Err("Sharing is on for as many accounts as Strafe can keep.".into());
            }
            st.share_accounts = save_prefs(&self.config_dir, list)?;
            if active.is_some() {
                st.active = active;
            }
            self.apply(&mut st);
        }
        self.poll_once();
        Ok(())
    }

    /// accounts.json was saved: follow its active account, and forget accounts no longer in it.
    /// Never fails the accounts save.
    pub fn accounts_saved(&self, value: &serde_json::Value) {
        let ids: HashSet<&str> = value
            .get("accounts")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|a| a.get("id").and_then(serde_json::Value::as_str))
            .collect();
        let mut st = lock(&self.inner);
        let keep: Vec<String> = st.share_accounts.iter().filter(|a| ids.contains(a.as_str())).cloned().collect();
        if keep.len() != st.share_accounts.len() {
            match save_prefs(&self.config_dir, keep.clone()) {
                Ok(saved) => st.share_accounts = saved,
                Err(e) => {
                    st.share_accounts = keep;
                    debug(&format!("music: could not update music.json ({e})"));
                }
            }
        }
        st.active = value.get("active").and_then(serde_json::Value::as_str).filter(|a| valid_account(a)).map(str::to_string);
        self.apply(&mut st);
    }

    pub fn stop(&self) {
        let mut st = lock(&self.inner);
        st.stopped = true;
        st.gen += 1;
        self.wake.notify_all();
    }
}

// ---- Tauri ------------------------------------------------------------------------------------

/// Managed state. None where this build cannot tell what is playing (Linux's Tauri build,
/// which is not shipped, or no config directory).
pub struct Music(Option<Arc<Service>>);

impl Music {
    pub fn accounts_saved(&self, value: &serde_json::Value) {
        if let Some(s) = &self.0 {
            s.accounts_saved(value);
        }
    }

    pub fn stop(&self) {
        if let Some(s) = &self.0 {
            s.stop();
        }
    }
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn platform_source() -> Option<Source> {
    #[cfg(windows)]
    return Some(Box::new(windows::query));
    #[cfg(target_os = "macos")]
    return Some(Box::new(macos::query));
    #[allow(unreachable_code)]
    None
}

pub fn start(app: &AppHandle) -> Music {
    let Some(source) = platform_source() else {
        return Music(None);
    };
    let config_dir = match crate::config_dir(app) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("listening activity is unavailable: no config directory ({e})");
            return Music(None);
        }
    };
    let push = app.clone();
    let svc = Service::new(
        config_dir,
        source,
        // The main window only: popups run the whole client too.
        Box::new(move |track| {
            let _ = push.emit_to(crate::MAIN_WINDOW, LISTENING_EVENT, track);
        }),
        Box::new(wall_ms),
        POLL_INTERVAL,
    );
    svc.spawn();
    Music(Some(svc))
}

fn service(window: &WebviewWindow, music: &Music) -> Result<Arc<Service>, String> {
    if window.label() != crate::MAIN_WINDOW {
        return Err("Only the main window can do that.".into());
    }
    music.0.clone().ok_or_else(|| "This build of Strafe cannot tell what is playing.".into())
}

async fn blocking<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

/// `{share, account, current}`. Never reads the players.
#[tauri::command]
pub async fn music_get_state(window: WebviewWindow, music: State<'_, Music>) -> Result<MusicState, String> {
    let svc = service(&window, &music)?;
    blocking(move || Ok(svc.get_state())).await
}

/// Sharing on or off for one desktop account (`{on, account}`).
#[tauri::command]
pub async fn music_set_share(window: WebviewWindow, music: State<'_, Music>, on: bool, account: String) -> Result<(), String> {
    let svc = service(&window, &music)?;
    blocking(move || svc.set_share(on, &account)).await
}

#[cfg(test)]
mod tests;
