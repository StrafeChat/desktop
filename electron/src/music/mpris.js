// What the session's media players are playing, over MPRIS (the D-Bus interface every Linux
// player and desktop's media controls use), read with `busctl --user --json=short`. No native
// module and no D-Bus library: busctl ships with systemd, and a system without it has no
// listening activity rather than a broken one.
//
// One `busctl call` lists the bus names, then one per player reads all of its Player
// properties (GetAll) and one its Identity. Only the fields the page shows are kept; nothing
// is logged.

const { execFile } = require('node:child_process');

const PREFIX = 'org.mpris.MediaPlayer2.';
const TIMEOUT_MS = 2000;
const MAX_PLAYERS = 16;

/** Web browsers (and Electron apps, Strafe included, which register as chromium): what plays
 * in them is usually a video or a page, not music, so it is never shared. Matched against
 * the bus name's first segment after the prefix and the player's Identity. */
const BROWSER_WORDS = 'brave|chrome|chromium|firefox|librewolf|waterfox|floorp|zen|vivaldi|opera|edge|msedge|epiphany|falkon|qutebrowser|midori|yandex|thorium|mercury|strafe|electron';
const BROWSER_BUS = new RegExp(`^(google-chrome|microsoft-edge|${BROWSER_WORDS})`, 'i');
const BROWSER_IDENTITY = new RegExp(`\\b(${BROWSER_WORDS})\\b`, 'i');

function run(args, { exec = execFile, timeout = TIMEOUT_MS } = {}) {
  return new Promise((resolve) => {
    exec('busctl', ['--user', '--json=short', ...args], { timeout, maxBuffer: 1 << 20, windowsHide: true }, (err, stdout) => {
      resolve(err ? null : String(stdout));
    });
  });
}

/** The first JSON document of busctl's output, or null. */
function firstJson(out) {
  if (!out) return null;
  const line = out.split('\n').find((l) => l.trim());
  if (!line) return null;
  try {
    return JSON.parse(line);
  } catch {
    return null;
  }
}

/** A D-Bus variant's value as busctl prints it ({type, data}), or undefined. */
function value(v) {
  return v && typeof v === 'object' && 'data' in v ? v.data : undefined;
}

function str(v) {
  return typeof v === 'string' ? v : '';
}

function num(v) {
  const n = typeof v === 'string' ? Number(v) : v;
  return typeof n === 'number' && Number.isFinite(n) ? n : 0;
}

function isBrowser(busName, identity) {
  const seg = busName.slice(PREFIX.length).split('.')[0];
  return BROWSER_BUS.test(seg) || BROWSER_IDENTITY.test(identity);
}

/**
 * One player's state from its GetAll answer: { status, title, artist, album, artUrl,
 * lengthMs, positionMs, hasPosition }. Exported for the tests.
 */
function parsePlayer(props) {
  const p = props && typeof props === 'object' ? props : {};
  const meta = value(p.Metadata) || {};
  const artists = value(meta['xesam:artist']);
  const pos = value(p.Position);
  return {
    status: str(value(p.PlaybackStatus)),
    title: str(value(meta['xesam:title'])),
    artist: Array.isArray(artists) ? artists.filter((a) => typeof a === 'string' && a).join(', ') : str(artists),
    album: str(value(meta['xesam:album'])),
    artUrl: str(value(meta['mpris:artUrl'])),
    // MPRIS times are microseconds.
    lengthMs: Math.max(0, Math.floor(num(value(meta['mpris:length'])) / 1000)),
    positionMs: Math.max(0, Math.floor(num(pos) / 1000)),
    hasPosition: pos !== undefined,
  };
}

/**
 * Every player on the session bus that is not a browser: [{ id, identity, ...parsePlayer }].
 * Null when busctl is missing or the bus cannot be reached.
 */
async function query(opts = {}) {
  const listed = firstJson(await run(['call', 'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'ListNames'], opts));
  const names = value(listed);
  const list = Array.isArray(names) && Array.isArray(names[0]) ? names[0] : null;
  if (!list) return null;
  const players = list.filter((n) => typeof n === 'string' && n.startsWith(PREFIX)).sort().slice(0, MAX_PLAYERS);
  const out = [];
  for (const id of players) {
    const ident = firstJson(await run(['get-property', id, '/org/mpris/MediaPlayer2', 'org.mpris.MediaPlayer2', 'Identity'], opts));
    const identity = str(value(ident)) || id.slice(PREFIX.length).split('.')[0];
    if (isBrowser(id, identity)) continue;
    const all = firstJson(await run(['call', id, '/org/mpris/MediaPlayer2', 'org.freedesktop.DBus.Properties', 'GetAll', 's', 'org.mpris.MediaPlayer2.Player'], opts));
    const data = value(all);
    if (!Array.isArray(data) || !data[0]) continue;
    out.push({ id, identity, ...parsePlayer(data[0]) });
  }
  return out;
}

/** Whether busctl is on the PATH (synchronous: the bridge's fields are fixed before the window loads). */
function hasBusctl(env = process.env) {
  const fs = require('node:fs');
  const path = require('node:path');
  for (const dir of String(env.PATH || '').split(path.delimiter)) {
    if (!dir) continue;
    try {
      fs.accessSync(path.join(dir, 'busctl'), fs.constants.X_OK);
      return true;
    } catch {
      // next
    }
  }
  return false;
}

module.exports = { query, hasBusctl, parsePlayer, isBrowser, PREFIX };
