const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const store = require('../src/store');
const { parsePlayer, isBrowser } = require('../src/music/mpris');
const { Music, pickTrack, artOf, loadMusicPrefs, MUSIC_FILE } = require('../src/music');

function tempDir(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'strafe-music-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

// GetAll as busctl --json=short prints it (data[0]).
const ALL = {
  PlaybackStatus: { type: 's', data: 'Playing' },
  Position: { type: 'x', data: 30_000_000 },
  Metadata: {
    type: 'a{sv}',
    data: {
      'xesam:title': { type: 's', data: 'Song' },
      'xesam:artist': { type: 'as', data: ['A', 'B'] },
      'xesam:album': { type: 's', data: 'Album' },
      'mpris:length': { type: 'x', data: 200_000_000 },
      'mpris:artUrl': { type: 's', data: 'https://i.scdn.co/image/abc' },
    },
  },
};

const player = (over = {}) => ({ id: 'org.mpris.MediaPlayer2.spotify', identity: 'Spotify', ...parsePlayer(ALL), ...over });

test('parsePlayer reads MPRIS fields, microseconds to ms', () => {
  const p = parsePlayer(ALL);
  assert.deepEqual(p, { status: 'Playing', title: 'Song', artist: 'A, B', album: 'Album', artUrl: 'https://i.scdn.co/image/abc', lengthMs: 200_000, positionMs: 30_000, hasPosition: true });
  assert.equal(parsePlayer({}).title, '');
  assert.equal(parsePlayer({ Metadata: { data: {} } }).hasPosition, false);
});

test('browsers and Strafe itself are never read', () => {
  assert.ok(isBrowser('org.mpris.MediaPlayer2.brave.instance123', 'Brave'));
  assert.ok(isBrowser('org.mpris.MediaPlayer2.firefox.instance_1_2', 'Mozilla Firefox'));
  assert.ok(isBrowser('org.mpris.MediaPlayer2.chromium.instance9', 'Chromium'));
  assert.ok(isBrowser('org.mpris.MediaPlayer2.something', 'Google Chrome'));
  assert.ok(!isBrowser('org.mpris.MediaPlayer2.spotify', 'Spotify'));
  assert.ok(!isBrowser('org.mpris.MediaPlayer2.mpd', 'Music Player Daemon'));
});

test('artOf keeps https covers only and maps old Spotify addresses', () => {
  assert.equal(artOf('https://i.scdn.co/image/x'), 'https://i.scdn.co/image/x');
  assert.equal(artOf('https://open.spotify.com/image/ab67'), 'https://i.scdn.co/image/ab67');
  assert.equal(artOf('file:///home/me/cover.png'), '');
  assert.equal(artOf('http://example.com/a.png'), '');
  assert.equal(artOf(`https://x.example/${'a'.repeat(600)}`), '');
});

test('pickTrack: playing only, start from position, ends from length', () => {
  const now = 1_000_000;
  const { track, id } = pickTrack([player()], null, null, now);
  assert.equal(id, 'org.mpris.MediaPlayer2.spotify');
  assert.deepEqual(track, { title: 'Song', artist: 'A, B', album: 'Album', player: 'Spotify', art_url: 'https://i.scdn.co/image/abc', started_at: now - 30_000, ends_at: now - 30_000 + 200_000 });
  assert.equal(pickTrack([player({ status: 'Paused' })], null, null, now).track, null);
  assert.equal(pickTrack([player({ title: '  ' })], null, null, now).track, null);
  assert.equal(pickTrack([], null, null, now).track, null);
});

test('pickTrack: the start holds through jitter and a stuck position, moves on a seek', () => {
  const first = pickTrack([player()], null, null, 1_000_000).track;
  // Five seconds on, the position moved five seconds: same start.
  const jitter = pickTrack([player({ positionMs: 35_400 })], first, 'org.mpris.MediaPlayer2.spotify', 1_005_000).track;
  assert.equal(jitter.started_at, first.started_at);
  // A player that always says 0 keeps the first start.
  const stuck0 = pickTrack([player({ positionMs: 0 })], null, null, 1_000_000).track;
  const stuck1 = pickTrack([player({ positionMs: 0 })], stuck0, 'org.mpris.MediaPlayer2.spotify', 1_010_000).track;
  assert.equal(stuck1.started_at, stuck0.started_at);
  // A seek to 1:30.
  const seek = pickTrack([player({ positionMs: 90_000 })], first, 'org.mpris.MediaPlayer2.spotify', 1_005_000).track;
  assert.equal(seek.started_at, 1_005_000 - 90_000);
  // Another song starts fresh.
  const next = pickTrack([player({ title: 'Other', positionMs: 1000 })], first, 'org.mpris.MediaPlayer2.spotify', 1_005_000).track;
  assert.equal(next.started_at, 1_004_000);
});

test('pickTrack prefers the player already shared, and cuts long text', () => {
  const a = player({ id: 'a', identity: 'A player' });
  const b = player({ id: 'b', identity: 'B player', title: 'x'.repeat(300) });
  assert.equal(pickTrack([a, b], null, 'b', 1).id, 'b');
  assert.equal([...pickTrack([a, b], null, 'b', 1).track.title].length, 128);
  assert.equal(pickTrack([a, b], null, null, 1).id, 'a');
});

function setup(t, players, { active = 'a.example:1', share = [] } = {}) {
  const dir = tempDir(t);
  store.saveAccounts(dir, { version: 1, active, accounts: [{ id: 'a.example:1' }, { id: 'b.example:2' }] });
  if (share.length) fs.writeFileSync(path.join(dir, MUSIC_FILE), JSON.stringify({ version: 1, shareAccounts: share }));
  const sent = [];
  let queries = 0;
  const m = new Music({
    configDir: dir,
    intervalMs: 60_000,
    now: () => 1_000_000,
    query: async () => {
      queries++;
      return players();
    },
    onListening: (tr) => sent.push(tr),
  });
  t.after(() => m.stop());
  return { m, dir, sent, queries: () => queries };
}

test('Music: off until turned on, and nothing is read while off', async (t) => {
  const { m, sent, queries } = setup(t, () => [player()]);
  m.start();
  await m.pollNow();
  assert.equal(queries(), 0);
  assert.deepEqual(m.getState(), { share: false, account: 'a.example:1', current: null });
  await m.setShare(true, 'a.example:1');
  assert.equal(queries(), 1);
  assert.equal(sent.length, 1);
  assert.equal(sent[0].title, 'Song');
  assert.equal(m.getState().current.title, 'Song');
  assert.deepEqual(loadMusicPrefs(m.configDir).shareAccounts, ['a.example:1']);
  // Same song again: no push.
  await m.pollNow();
  assert.equal(sent.length, 1);
  await m.setShare(false, 'a.example:1');
  assert.deepEqual(sent.at(-1), null);
  assert.equal(m.getState().current, null);
});

test('Music: per account, and an account removed from accounts.json is forgotten', async (t) => {
  const { m, sent } = setup(t, () => [player()], { share: ['a.example:1'] });
  m.start();
  await m.pollNow();
  assert.equal(sent.at(-1).title, 'Song');
  m.accountsSaved({ version: 1, active: 'b.example:2', accounts: [{ id: 'b.example:2' }] });
  assert.equal(sent.at(-1), null);
  assert.equal(m.getState().share, false);
  assert.deepEqual(loadMusicPrefs(m.configDir).shareAccounts, []);
});

test('Music: a pause clears, and a failing query keeps polling', async (t) => {
  let status = 'Playing';
  let fail = false;
  const { m, sent } = setup(
    t,
    () => {
      if (fail) throw new Error('bus gone');
      return [player({ status })];
    },
    { share: ['a.example:1'] },
  );
  m.start();
  await m.pollNow();
  status = 'Paused';
  await m.pollNow();
  assert.equal(sent.at(-1), null);
  fail = true;
  await m.pollNow();
  assert.ok(m.polling);
  assert.ok(m.timer);
});

test('Music: refuses bad arguments', async (t) => {
  const { m } = setup(t, () => []);
  m.start();
  await assert.rejects(m.setShare('yes', 'a.example:1'));
  await assert.rejects(m.setShare(true, ''));
});

test('bridge: the preload and the main process name the same strafe:music:* channels', () => {
  const root = path.resolve(__dirname, '..');
  const read = (f) => fs.readFileSync(path.join(root, f), 'utf8');
  const channels = (s) => [...new Set([...s.matchAll(/'(strafe:music:[A-Za-z]+)'/g)].map((m) => m[1]))].sort();
  assert.deepEqual(channels(read('src/ipc.js')), ['strafe:music:getState', 'strafe:music:setShare']);
  assert.deepEqual(channels(read('preload.js')), ['strafe:music:getState', 'strafe:music:listening', 'strafe:music:setShare']);
  assert.deepEqual(channels(read('src/app.js')), ['strafe:music:listening']);
  assert.match(read('src/ipc.js'), /ctx\.music\?\.accountsSaved\(value\);/);
  assert.match(read('src/ipc.js'), /music: !!ctx\.music/);
});
