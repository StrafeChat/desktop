//! Windows: the system media controls (GlobalSystemMediaTransportControlsSessionManager), the
//! sessions the volume flyout shows. Only known music apps count: a browser's session is
//! usually a video, and Firefox's app id is an opaque hash that cannot be told apart from
//! anything else, so an allowlist is the only rule that never shares what someone watches.

use windows::Foundation::DateTime;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session, GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};

use super::Player;

/// App id fragment (lowercase) -> the name the page shows.
const MUSIC_APPS: &[(&str, &str)] = &[
    ("spotify", "Spotify"),
    ("applemusic", "Apple Music"),
    ("itunes", "iTunes"),
    ("zunemusic", "Media Player"),
    ("tidal", "TIDAL"),
    ("deezer", "Deezer"),
    ("amazonmusic", "Amazon Music"),
    ("youtube-music", "YouTube Music"),
    ("youtubemusic", "YouTube Music"),
    ("foobar2000", "foobar2000"),
    ("musicbee", "MusicBee"),
    ("aimp", "AIMP"),
    ("winamp", "Winamp"),
    ("dopamine", "Dopamine"),
    ("cider", "Cider"),
    ("qobuz", "Qobuz"),
];

/// The name to show for a music app's id, or None for anything else.
pub fn music_app(aumid: &str) -> Option<&'static str> {
    let id = aumid.to_ascii_lowercase();
    MUSIC_APPS.iter().find(|(frag, _)| id.contains(frag)).map(|(_, name)| *name)
}

/// 100-nanosecond ticks since 1601 to unix milliseconds.
fn unix_ms(t: DateTime) -> i64 {
    (t.UniversalTime - 116_444_736_000_000_000) / 10_000
}

fn read(session: &Session, now_ms: i64) -> Option<Player> {
    let aumid = session.SourceAppUserModelId().ok()?.to_string_lossy();
    let identity = music_app(&aumid)?;
    let playing = session.GetPlaybackInfo().ok()?.PlaybackStatus().ok()? == Status::Playing;
    let props = session.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
    let title = props.Title().map(|s| s.to_string_lossy()).unwrap_or_default();
    let artist = props.Artist().map(|s| s.to_string_lossy()).unwrap_or_default();
    let album = props.AlbumTitle().map(|s| s.to_string_lossy()).unwrap_or_default();
    let (mut length_ms, mut position_ms) = (0u64, None);
    if let Ok(tl) = session.GetTimelineProperties() {
        let start = tl.StartTime().map(|t| t.Duration).unwrap_or(0);
        let end = tl.EndTime().map(|t| t.Duration).unwrap_or(0);
        if end > start {
            length_ms = ((end - start) / 10_000) as u64;
        }
        if let Ok(pos) = tl.Position() {
            // The position is as of the last update; it has moved on since, while playing.
            let mut ms = (pos.Duration - start) / 10_000;
            if playing {
                if let Ok(at) = tl.LastUpdatedTime() {
                    let since = now_ms - unix_ms(at);
                    if (0..86_400_000).contains(&since) {
                        ms += since;
                    }
                }
            }
            if ms > 0 {
                position_ms = Some(if length_ms > 0 { (ms as u64).min(length_ms) } else { ms as u64 });
            } else {
                position_ms = Some(0);
            }
        }
    }
    Some(Player { id: aumid, identity: identity.to_string(), playing, title, artist, album, art_url: String::new(), length_ms, position_ms })
}

/// Every music app's session, or None when the media controls cannot be reached.
pub fn query() -> Option<Vec<Player>> {
    let manager = Manager::RequestAsync().ok()?.join().ok()?;
    let sessions = manager.GetSessions().ok()?;
    let now = super::wall_ms() as i64;
    let mut out = Vec::new();
    for i in 0..sessions.Size().ok()?.min(16) {
        if let Ok(s) = sessions.GetAt(i) {
            if let Some(p) = read(&s, now) {
                out.push(p);
            }
        }
    }
    Some(out)
}
