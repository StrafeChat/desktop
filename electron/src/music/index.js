// Listening activity for the Linux shell: what the session's media players are playing (MPRIS,
// ./mpris.js), told to the main window as the track to share - or null when nothing plays.
//
// Sharing is off until the person turns it on, for one desktop account at a time, kept in
// music.json beside activity.json (its own file, so neither feature's save can drop the
// other's switch). While it is off for the account signed in now, no player is looked at.
// The contract with the page is web.strafe.chat/src/desktop/native.ts (music section), over
// the bridge's `music` member (preload.js) and strafe:music:* (ipc.js). The Tauri shell does
// the same in src-tauri/src/music.
//
// No Electron here, so the tests load it directly.

const path = require('node:path');
const store = require('../store');
const mpris = require('./mpris');

/** How often to look while sharing is on. */
const POLL_INTERVAL_MS = 5_000;
const MUSIC_FILE = 'music.json';
const MAX_ACCOUNTS = 50;
const TEXT_MAX = 128;
const PLAYER_MAX = 32;
/** A start that moved less than this is the same play (polling jitter), not a seek. */
const DRIFT_MS = 3_000;

const ACCOUNT_RE = /^[^\p{Cc}\s]{1,300}$/u;
const validAccount = (a) => typeof a === 'string' && ACCOUNT_RE.test(a);

function loadMusicPrefs(dir) {
  const v = store.readJson(path.join(dir, MUSIC_FILE));
  const list = v && typeof v === 'object' && Array.isArray(v.shareAccounts) ? v.shareAccounts : [];
  return { version: 1, shareAccounts: [...new Set(list.filter(validAccount))].slice(0, MAX_ACCOUNTS) };
}

function saveMusicPrefs(dir, prefs) {
  const out = { version: 1, shareAccounts: [...new Set(prefs.shareAccounts.filter(validAccount))].slice(0, MAX_ACCOUNTS) };
  store.writeJsonAtomic(path.join(dir, MUSIC_FILE), out);
  return out;
}

/** Text cut to `max` code points, control characters dropped (the page and server clean it again). */
function clip(s, max) {
  const t = String(s || '').replace(/[\p{Cc}]/gu, '').replace(/\s+/gu, ' ').trim();
  const pts = [...t];
  return pts.length > max ? pts.slice(0, max).join('').trim() : t;
}

/** An https cover the instance may proxy; Spotify's old open.spotify.com/image addresses are the same image on i.scdn.co. */
function artOf(url) {
  const u = String(url || '');
  if (u.length > 512) return '';
  const spotify = /^https:\/\/open\.spotify\.com\/image\/([A-Za-z0-9]+)$/.exec(u);
  if (spotify) return `https://i.scdn.co/image/${spotify[1]}`;
  return /^https:\/\/[^\s#]+$/i.test(u) ? u : '';
}

const sameTrack = (a, b) =>
  !a || !b
    ? !a && !b
    : a.title === b.title &&
      a.artist === b.artist &&
      a.album === b.album &&
      a.player === b.player &&
      a.art_url === b.art_url &&
      a.started_at === b.started_at &&
      a.ends_at === b.ends_at;

/** Same song from the same player, whatever its times say. */
const sameSong = (a, b) => !!a && !!b && a.title === b.title && a.artist === b.artist && a.album === b.album && a.player === b.player;

/**
 * The track to share from the players' states: a player that is Playing (the one shared
 * before, if it still is, else the first), or null. The start stays put across polls unless
 * the position really moved (a seek or a replay); a player that reports no position, or 0
 * the whole way (some Spotify builds), keeps the start it was first seen at. Exported for the
 * tests.
 */
function pickTrack(players, prev, prevId, now) {
  const playing = (players || []).filter((p) => p.status === 'Playing' && clip(p.title, TEXT_MAX));
  if (playing.length === 0) return { track: null, id: null };
  const p = playing.find((x) => x.id === prevId) || playing[0];
  const base = {
    title: clip(p.title, TEXT_MAX),
    artist: clip(p.artist, TEXT_MAX),
    album: clip(p.album, TEXT_MAX),
    player: clip(p.identity, PLAYER_MAX),
    art_url: artOf(p.artUrl),
  };
  let start = now - (p.hasPosition ? p.positionMs : 0);
  if (prev && sameSong(prev, base)) {
    const moved = Math.abs(start - prev.started_at) >= DRIFT_MS;
    if (!p.hasPosition || p.positionMs === 0 || !moved) start = prev.started_at;
  }
  const ends = p.lengthMs > 0 ? start + p.lengthMs : 0;
  return { track: { ...base, started_at: start, ends_at: ends }, id: p.id };
}

class Music {
  /**
   * @param {object} o
   * @param {string} o.configDir music.json and accounts.json are here
   * @param {(track: object | null) => void} [o.onListening] the push to the main window, on change only
   * @param {(msg: string) => void} [o.debug] never what is playing
   * @param {() => Promise<object[] | null>} [o.query] the players (tests stand in for MPRIS)
   * @param {number} [o.intervalMs] @param {() => number} [o.now]
   */
  constructor({ configDir, onListening = () => {}, debug = () => {}, query = mpris.query, intervalMs = POLL_INTERVAL_MS, now = Date.now }) {
    this.configDir = configDir;
    this.onListening = onListening;
    this.debug = debug;
    this.query = query;
    this.intervalMs = intervalMs;
    this.now = now;
    this.prefs = { version: 1, shareAccounts: [] };
    this.active = null;
    this.polling = false;
    this.gen = 0;
    this.timer = null;
    this.inFlight = null;
    this.stopped = false;
    this.current = null;
    this.currentId = null;
    this.lastSent = null;
  }

  start() {
    this.prefs = loadMusicPrefs(this.configDir);
    this.active = this.readActive();
    this.apply();
  }

  stop() {
    this.stopped = true;
    this.halt();
  }

  resume() {
    if (this.polling) void this.pollNow();
  }

  readActive() {
    const file = store.loadAccounts(this.configDir);
    const a = file && typeof file === 'object' ? file.active : null;
    return validAccount(a) ? a : null;
  }

  setActiveAccount(id) {
    this.active = validAccount(id) ? id : null;
    this.apply();
  }

  /** accounts.json was saved: follow its active account, and forget accounts no longer in it. */
  accountsSaved(value) {
    const file = value && typeof value === 'object' && !Array.isArray(value) ? value : {};
    const ids = new Set();
    for (const a of Array.isArray(file.accounts) ? file.accounts : []) {
      if (a && typeof a === 'object' && typeof a.id === 'string') ids.add(a.id);
    }
    const keep = this.prefs.shareAccounts.filter((id) => ids.has(id));
    if (keep.length !== this.prefs.shareAccounts.length) {
      try {
        this.prefs = saveMusicPrefs(this.configDir, { ...this.prefs, shareAccounts: keep });
      } catch (e) {
        this.prefs = { ...this.prefs, shareAccounts: keep };
        this.debug(`music: could not update music.json (${e && e.message})`);
      }
    }
    this.setActiveAccount(file.active ?? null);
  }

  sharing() {
    return !this.stopped && !!this.active && this.prefs.shareAccounts.includes(this.active);
  }

  apply() {
    const want = this.sharing();
    if (want && !this.polling) {
      this.polling = true;
      this.debug('music: sharing on, looking');
      void this.pollNow();
    } else if (!want && this.polling) {
      this.debug('music: sharing off, not looking');
      this.halt();
      this.publish();
    }
  }

  halt() {
    this.polling = false;
    this.gen++;
    clearTimeout(this.timer);
    this.timer = null;
    this.current = null;
    this.currentId = null;
  }

  schedule() {
    clearTimeout(this.timer);
    this.timer = setTimeout(() => void this.pollNow(), this.intervalMs);
    this.timer.unref?.();
  }

  pollNow() {
    if (!this.polling) return Promise.resolve();
    if (this.inFlight) return this.inFlight;
    clearTimeout(this.timer);
    this.timer = null;
    const gen = this.gen;
    this.inFlight = (async () => {
      try {
        const players = await this.query();
        if (gen !== this.gen) return;
        const { track, id } = pickTrack(players || [], this.current, this.currentId, this.now());
        this.current = track;
        this.currentId = id;
        this.publish();
      } catch (e) {
        this.debug(`music: could not read the players (${e && e.message})`);
      } finally {
        this.inFlight = null;
        if (this.polling) this.schedule();
      }
    })();
    return this.inFlight;
  }

  publish() {
    const payload = this.polling && this.current ? { ...this.current } : null;
    if (sameTrack(payload, this.lastSent)) return;
    this.lastSent = payload;
    try {
      this.onListening(payload);
    } catch (e) {
      this.debug(`music: could not tell the page (${e && e.message})`);
    }
  }

  getState() {
    return { share: this.sharing(), account: this.active, current: this.polling && this.current ? { ...this.current } : null };
  }

  async setShare(on, account) {
    if (typeof on !== 'boolean') throw new Error('Sharing is either on or off.');
    if (!validAccount(account)) throw new Error('Sign in to an account first.');
    const list = new Set(this.prefs.shareAccounts);
    if (on) list.add(account);
    else list.delete(account);
    if (list.size > MAX_ACCOUNTS) throw new Error('Sharing is on for as many accounts as Strafe can keep.');
    this.prefs = saveMusicPrefs(this.configDir, { ...this.prefs, shareAccounts: [...list] });
    this.active = this.readActive() || this.active;
    this.apply();
    if (this.polling) await this.pollNow();
  }
}

module.exports = { Music, pickTrack, artOf, loadMusicPrefs, MUSIC_FILE, POLL_INTERVAL_MS };
