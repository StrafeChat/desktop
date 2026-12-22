const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const { Bus, busAddress, encode, decode, CALL, RETURN, ERROR, SIGNAL } = require('../src/shortcuts/dbus');
const { toAccelerator, toPortalTrigger } = require('../src/shortcuts/keys');
const { PortalShortcuts } = require('../src/shortcuts/portal');
const { Shortcuts, clean } = require('../src/shortcuts');
const appEntry = require('../src/shortcuts/appEntry');

test('combos become accelerators and portal triggers', () => {
  const cases = [
    ['Ctrl+Shift+M', 'Control+Shift+M', 'CTRL+SHIFT+m'],
    ['F8', 'F8', 'F8'],
    ['Alt+ArrowUp', 'Alt+Up', 'ALT+Up'],
    ['Ctrl+`', 'Control+`', 'CTRL+grave'],
    ['Ctrl+Shift+!', 'Control+Shift+1', 'CTRL+SHIFT+1'],
    ['Ctrl+Shift++', 'Control+Shift+=', 'CTRL+SHIFT+equal'],
    ['Meta+Space', 'Super+Space', 'LOGO+space'],
    ['Pause', null, 'Pause'],
    ['Ctrl+ш', null, null],
    ['Ctrl+constructor', null, null],
    ['', null, null],
  ];
  for (const [combo, accelerator, trigger] of cases) {
    assert.equal(toAccelerator(combo), accelerator, combo);
    assert.equal(toPortalTrigger(combo), trigger, combo);
  }
});

test('messages survive the round trip, and half a message is waited for', () => {
  const sent = { type: CALL, serial: 7, path: '/a/b', iface: 'a.b', member: 'C', destination: 'x.y', sig: 'oa(sa{sv})sa{sv}bt', body: [
    '/s', [['one', { description: { sig: 's', value: 'Größe' }, n: { sig: 'u', value: 5 } }], ['two', {}]], '', { list: { sig: 'as', value: ['a', 'b'] } }, true, 2n ** 60n,
  ] };
  const bytes = encode(sent);
  for (let i = 0; i < bytes.length; i++) assert.equal(decode(bytes.subarray(0, i)), null);
  const { message, size } = decode(Buffer.concat([bytes, Buffer.from('l')]));
  assert.equal(size, bytes.length);
  assert.equal(message.member, 'C');
  assert.equal(message.path, '/a/b');
  assert.deepEqual(JSON.parse(JSON.stringify(message.body.slice(0, 5))), ['/s', [['one', { description: 'Größe', n: 5 }], ['two', {}]], '', { list: ['a', 'b'] }, true]);
  assert.equal(message.body[5], 2n ** 60n);
  assert.throws(() => decode(Buffer.from('B'.padEnd(20, '\0'))));
});

test('the bus address', () => {
  assert.deepEqual(busAddress('tcp:host=x;unix:path=/run/user/1/bus,guid=ab'), { path: '/run/user/1/bus' });
  assert.deepEqual(busAddress('unix:abstract=/tmp/x%2dy'), { path: '\0/tmp/x-y' });
  assert.equal(busAddress('tcp:host=x'), null);
});

/** A session bus with a portal on it, as far as this client can tell. */
async function fakeBus(t, portal) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'strafe-bus-'));
  const file = path.join(dir, 'bus');
  const sockets = new Set();
  const seen = [];
  const server = net.createServer((socket) => {
    sockets.add(socket);
    socket.on('close', () => sockets.delete(socket));
    socket.on('error', () => {});
    let auth = '';
    let buf = Buffer.alloc(0);
    let serial = 100;
    const emit = (m) => socket.write(encode({ serial: ++serial, sender: ':1.1', ...m }));
    const respond = (request, code, results) => emit({ type: SIGNAL, path: request, iface: 'org.freedesktop.portal.Request', member: 'Response', sig: 'ua{sv}', body: [code, results] });
    socket.on('data', (chunk) => {
      if (!auth.endsWith('BEGIN\r\n')) {
        const text = chunk.toString('latin1');
        const cut = text.indexOf('BEGIN\r\n');
        auth += cut < 0 ? text : text.slice(0, cut + 7);
        if (cut < 0) {
          socket.write('OK 0123\r\n');
          return;
        }
        chunk = chunk.subarray(cut + 7);
      }
      buf = Buffer.concat([buf, chunk]);
      for (let next = decode(buf); next; next = decode(buf)) {
        buf = buf.subarray(next.size);
        const m = next.message;
        seen.push(m);
        const reply = (sig, body) => emit({ type: RETURN, replyTo: m.serial, sig, body });
        const fail = (error, text) => emit({ type: ERROR, replyTo: m.serial, error, sig: 's', body: [text] });
        if (m.member === 'Hello') reply('s', [':1.42']);
        else {
          const options = m.body.find((b) => b && typeof b === 'object' && 'handle_token' in b);
          const request = options && `/org/freedesktop/portal/desktop/request/1_42/${options.handle_token}`;
          portal(m, { reply, fail, emit, respond: (code, results) => respond(request, code, results), request, socket });
        }
      }
    });
  });
  await new Promise((resolve) => server.listen(file, resolve));
  t.after(() => {
    for (const s of sockets) s.destroy();
    server.close();
    fs.rmSync(dir, { recursive: true, force: true });
  });
  return { connect: () => Bus.connect({ path: file }), sockets, seen };
}

const SESSION = '/org/freedesktop/portal/desktop/session/1_42/s';
const MUTE = { id: 'toggleMute', combo: 'Ctrl+Shift+M', description: 'Mute' };
const PTT = { id: 'pushToTalk', combo: 'F8', description: 'Push to talk' };

/** A portal that says yes. `over` replaces what it does for a method. */
const agreeable = (over = {}) => (m, io) => {
  if (over[m.member]) return over[m.member](m, io);
  switch (m.member) {
    case 'Get':
      return io.reply('v', [{ sig: 'u', value: 2 }]);
    case 'Register':
      return io.reply('', []);
    case 'CreateSession':
      // The answer before the method's own return, as a quick portal may.
      io.respond(0, { session_handle: { sig: 's', value: SESSION } });
      return io.reply('o', [io.request]);
    case 'ListShortcuts':
      io.reply('o', [io.request]);
      return io.respond(0, { shortcuts: { sig: 'a(sa{sv})', value: [] } });
    case 'BindShortcuts':
      io.reply('o', [io.request]);
      return io.respond(0, { shortcuts: { sig: 'a(sa{sv})', value: m.body[1].map(([id]) => [id, {}]) } });
    default:
      return io.fail('org.freedesktop.DBus.Error.UnknownMethod', 'no');
  }
};

function client(bus, extra = {}) {
  const heard = [];
  const entries = [];
  const p = new PortalShortcuts({ connect: bus.connect, onTrigger: (id, down) => heard.push([id, down]), writeEntry: () => entries.push(1), entryWaitMs: 1, ...extra });
  return { p, heard, entries };
}

const until = async (ok) => {
  for (let i = 0; i < 200 && !ok(); i++) await new Promise((r) => setTimeout(r, 5));
  assert.ok(ok(), 'timed out');
};

test('the portal: binds, then reports each press and release of this session once', async (t) => {
  let io;
  const bus = await fakeBus(t, (m, i) => {
    io = i;
    agreeable()(m, i);
  });
  const { p, heard, entries } = client(bus);
  t.after(() => p.stop());
  assert.equal(await p.available(), true);
  assert.deepEqual(await p.set([MUTE, PTT]), { failed: [], denied: false });
  assert.equal(entries.length, 0);
  const bind = bus.seen.find((m) => m.member === 'BindShortcuts');
  assert.deepEqual(JSON.parse(JSON.stringify(bind.body[1])), [
    ['toggleMute', { description: 'Mute', preferred_trigger: 'CTRL+SHIFT+m' }],
    ['pushToTalk', { description: 'Push to talk', preferred_trigger: 'F8' }],
  ]);
  const signal = (member, session, id) =>
    io.emit({ type: SIGNAL, path: '/org/freedesktop/portal/desktop', iface: 'org.freedesktop.portal.GlobalShortcuts', member, sig: 'osta{sv}', body: [session, id, 1n, {}] });
  signal('Activated', '/someone/else', 'pushToTalk');
  signal('Activated', SESSION, 'unknown');
  signal('Activated', SESSION, 'pushToTalk');
  signal('Activated', SESSION, 'pushToTalk');
  signal('Deactivated', SESSION, 'pushToTalk');
  signal('Deactivated', SESSION, 'pushToTalk');
  signal('Activated', SESSION, 'toggleMute');
  await until(() => heard.length >= 3);
  assert.deepEqual(heard, [['pushToTalk', true], ['pushToTalk', false], ['toggleMute', true]]);
  // The key is still down when the portal goes: say it was let go, or the mic stays open.
  io.socket.destroy();
  await until(() => heard.length === 4);
  assert.deepEqual(heard[3], ['toggleMute', false]);
});

test('the portal: shortcuts it already knows are not asked about again', async (t) => {
  const bus = await fakeBus(t, agreeable({
    ListShortcuts: (_m, io) => {
      io.reply('o', [io.request]);
      io.respond(0, { shortcuts: { sig: 'a(sa{sv})', value: [['toggleMute', {}], ['pushToTalk', {}]] } });
    },
  }));
  const { p } = client(bus);
  t.after(() => p.stop());
  assert.deepEqual(await p.set([MUTE]), { failed: [], denied: false });
  assert.ok(!bus.seen.some((m) => m.member === 'BindShortcuts'));
});

test('the portal: a refusal, a missing shortcut and a portal that goes away', async (t) => {
  let code = 1;
  const bus = await fakeBus(t, agreeable({
    BindShortcuts: (m, io) => {
      if (code === 'gone') {
        io.socket.destroy();
        return;
      }
      io.reply('o', [io.request]);
      io.respond(code, { shortcuts: { sig: 'a(sa{sv})', value: [['toggleMute', {}]] } });
    },
  }));
  const { p } = client(bus);
  t.after(() => p.stop());
  assert.deepEqual(await p.set([MUTE, PTT]), { failed: [], denied: true });
  code = 2;
  assert.deepEqual(await p.set([MUTE, PTT]), { failed: ['toggleMute', 'pushToTalk'], denied: false });
  code = 0;
  assert.deepEqual(await p.set([MUTE, PTT]), { failed: ['pushToTalk'], denied: false });
  code = 'gone';
  await assert.rejects(p.set([MUTE]));
  // Nothing left open after an empty set.
  await p.set([]);
  await until(() => bus.sockets.size === 0);
});

test('the portal: leaving the call while the dialog is open is not a failure', async (t) => {
  const bus = await fakeBus(t, agreeable({ BindShortcuts: (_m, io) => io.reply('o', [io.request]) }));
  const { p } = client(bus);
  const pending = p.set([MUTE]);
  await until(() => bus.seen.some((m) => m.member === 'BindShortcuts'));
  await p.set([]);
  assert.deepEqual(await pending, { failed: [], denied: false });
  await until(() => bus.sockets.size === 0);
});

test('the portal: an app it cannot name gets a .desktop entry of its own', async (t) => {
  const asked = [];
  let written = false;
  const bus = await fakeBus(t, agreeable({
    Register: (m, io) => {
      asked.push(m.body[0]);
      if (written && asked.length > 4) io.reply('', []);
      else io.fail('org.freedesktop.portal.Error.Failed', 'App info not found');
    },
  }));
  const { p } = client(bus, { writeEntry: () => (written = true) });
  t.after(() => p.stop());
  assert.deepEqual(await p.set([MUTE]), { failed: [], denied: false });
  assert.ok(written);
  assert.deepEqual(asked, ['Strafe', 'chat.strafe.desktop', 'chat.strafe.desktop', 'chat.strafe.desktop', 'chat.strafe.desktop']);
});

test('the hidden entry names the running binary and stays out of the menus', (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'strafe-entry-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const env = { XDG_DATA_HOME: dir };
  appEntry.writeHiddenEntry({ env, execPath: '/opt/Strafe App/strafe' });
  const text = fs.readFileSync(path.join(dir, 'applications', 'chat.strafe.desktop.desktop'), 'utf8');
  assert.match(text, /^Exec="\/opt\/Strafe App\/strafe"$/m);
  assert.match(text, /^NoDisplay=true$/m);
});

test('without a portal: X11 takes accelerators, Wayland offers nothing', async () => {
  const portal = { available: async () => false, stop() {} };
  const registered = new Map();
  const globalShortcut = { register: (a, fn) => a !== 'F8' && !!registered.set(a, fn), unregister: (a) => registered.delete(a) };
  const heard = [];
  const x11 = new Shortcuts({ portal, globalShortcut, wayland: false, onTrigger: (id, down) => heard.push([id, down]) });
  assert.deepEqual(await x11.info(), { mode: 'grab', release: false });
  assert.deepEqual(await x11.set([MUTE, PTT, { ...MUTE, id: 'toggleDeafen', combo: 'Pause' }]), { failed: ['pushToTalk', 'toggleDeafen'], denied: false });
  registered.get('Control+Shift+M')();
  assert.deepEqual(heard, [['toggleMute', true]]);
  await x11.set([]);
  assert.equal(registered.size, 0);
  const wayland = new Shortcuts({ portal, globalShortcut, wayland: true, onTrigger() {} });
  assert.equal(await wayland.info(), null);
  assert.deepEqual(await wayland.set([MUTE]), { failed: ['toggleMute'], denied: false });
});

test('only well-formed shortcuts get past the page', () => {
  assert.deepEqual(clean('x'), []);
  assert.deepEqual(clean([null, { id: 'a b', combo: 'F8' }, { id: 'ok', combo: 5 }, { id: 'ok', combo: 'F8' }, { id: 'ok', combo: 'F9' }]), [{ id: 'ok', combo: 'F8', description: '' }]);
});
