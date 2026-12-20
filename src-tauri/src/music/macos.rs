//! macOS: Spotify and Music, asked over Apple events with a JavaScript for Automation script.
//! JXA looks the apps up when it runs, so a Mac without Spotify gets no "Where is Spotify?"
//! prompt, and `running()` never launches an app. The first read of each asks the person
//! whether Strafe may control it (NSAppleEventsUsageDescription in Info.plist, the
//! automation entitlement); a refusal just leaves that app out.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::Player;

const SCRIPT: &str = r#"
function run() {
  const out = [];
  const read = (id, name, spotify) => {
    let app;
    try { app = Application(id); if (!app.running()) return; } catch (e) { return; }
    try {
      const state = String(app.playerState());
      const t = app.currentTrack;
      const d = Number(t.duration());
      const o = {
        id: id, identity: name, playing: state === 'playing',
        title: String(t.name() || ''), artist: String(t.artist() || ''), album: String(t.album() || ''),
        length_ms: isFinite(d) && d > 0 ? Math.round(spotify ? d : d * 1000) : 0,
        position_ms: null, art_url: ''
      };
      try { const p = Number(app.playerPosition()); if (isFinite(p) && p >= 0) o.position_ms = Math.round(p * 1000); } catch (e) {}
      if (spotify) { try { o.art_url = String(t.artworkUrl() || ''); } catch (e) {} }
      out.push(o);
    } catch (e) {}
  };
  read('com.spotify.client', 'Spotify', true);
  read('com.apple.Music', 'Music', false);
  return JSON.stringify(out);
}
"#;

const TIMEOUT: Duration = Duration::from_secs(4);

fn run_script() -> Option<String> {
    let mut child = Command::new("/usr/bin/osascript").args(["-l", "JavaScript", "-e", SCRIPT]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if started.elapsed() > TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => return None,
        }
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    Some(out)
}

/// Parse the script's JSON. Exposed for the tests through super::parse_players.
pub fn query() -> Option<Vec<Player>> {
    super::parse_players(&run_script()?)
}
