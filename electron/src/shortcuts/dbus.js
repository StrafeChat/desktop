// A small D-Bus client: enough to call the desktop portal on the session bus and hear its
// signals. The portal ties a session to the connection that made it, so the busctl processes
// that serve listening activity (src/music/mpris.js) cannot hold one open, and this app has
// no runtime dependencies to bring a library in by.
//
// https://dbus.freedesktop.org/doc/dbus-specification.html - little-endian, no file
// descriptors, and values as plain JS: a{..} is a Map-free object, a variant is
// { sig, value } on the way out and just its value on the way in.

const net = require('node:net');

const CALL = 1;
const RETURN = 2;
const ERROR = 3;
const SIGNAL = 4;

const ALIGN = { y: 1, g: 1, v: 1, n: 2, q: 2, b: 4, i: 4, u: 4, s: 4, o: 4, a: 4, h: 4, x: 8, t: 8, d: 8, '(': 8, '{': 8 };
/** The specification's own limits; past them the stream is not one worth reading. */
const MAX_MESSAGE = 1 << 27;
const MAX_ARRAY = 1 << 26;
const MAX_DEPTH = 32;

/** The first complete type in a signature. */
function firstType(sig) {
  const c = sig[0];
  if (c === 'a') return `a${firstType(sig.slice(1))}`;
  if (c === '(' || c === '{') {
    let depth = 0;
    for (let i = 0; i < sig.length; i++) {
      if (sig[i] === '(' || sig[i] === '{') depth++;
      else if (sig[i] === ')' || sig[i] === '}') depth--;
      if (depth === 0) return sig.slice(0, i + 1);
    }
  }
  if (!c || !(c in ALIGN) || c === '(' || c === '{') throw new Error(`bad signature ${sig}`);
  return c;
}

function splitTypes(sig) {
  const out = [];
  for (let rest = sig; rest; ) {
    const t = firstType(rest);
    out.push(t);
    rest = rest.slice(t.length);
  }
  return out;
}

class Writer {
  constructor() {
    this.chunks = [];
    this.length = 0;
  }
  push(buf) {
    this.chunks.push(buf);
    this.length += buf.length;
  }
  pad(n) {
    const over = this.length % n;
    if (over) this.push(Buffer.alloc(n - over));
  }
  u32(n) {
    this.pad(4);
    const b = Buffer.alloc(4);
    b.writeUInt32LE(n);
    this.push(b);
  }
  write(type, value) {
    switch (type[0]) {
      case 'y':
        this.push(Buffer.from([value]));
        return;
      case 'b':
        this.u32(value ? 1 : 0);
        return;
      case 'u':
        this.u32(value);
        return;
      case 't': {
        this.pad(8);
        const b = Buffer.alloc(8);
        b.writeBigUInt64LE(BigInt(value));
        this.push(b);
        return;
      }
      case 's':
      case 'o': {
        const b = Buffer.from(String(value), 'utf8');
        this.u32(b.length);
        this.push(Buffer.concat([b, Buffer.alloc(1)]));
        return;
      }
      case 'g': {
        const b = Buffer.from(value, 'latin1');
        this.push(Buffer.concat([Buffer.from([b.length]), b, Buffer.alloc(1)]));
        return;
      }
      case 'v':
        this.write('g', value.sig);
        this.write(value.sig, value.value);
        return;
      case '(': {
        this.pad(8);
        splitTypes(type.slice(1, -1)).forEach((t, i) => this.write(t, value[i]));
        return;
      }
      case 'a': {
        const item = type.slice(1);
        // The length comes first and leaves out the padding before the first element.
        this.u32(0);
        const size = this.chunks[this.chunks.length - 1];
        this.pad(ALIGN[item[0]]);
        const start = this.length;
        if (item[0] === '{') {
          const [k, v] = splitTypes(item.slice(1, -1));
          for (const [key, val] of Object.entries(value)) {
            this.pad(8);
            this.write(k, key);
            this.write(v, val);
          }
        } else {
          for (const v of value) this.write(item, v);
        }
        size.writeUInt32LE(this.length - start);
        return;
      }
      default:
        throw new Error(`cannot write ${type}`);
    }
  }
  bytes() {
    return Buffer.concat(this.chunks);
  }
}

class Reader {
  constructor(buf, at = 0) {
    this.buf = buf;
    this.at = at;
  }
  pad(n) {
    this.at = Math.ceil(this.at / n) * n;
  }
  take(n) {
    if (n < 0 || this.at + n > this.buf.length) throw new Error('message ends early');
    const b = this.buf.subarray(this.at, this.at + n);
    this.at += n;
    return b;
  }
  read(type, depth = 0) {
    if (depth > MAX_DEPTH) throw new Error('message nests too deeply');
    this.pad(ALIGN[type[0]]);
    switch (type[0]) {
      case 'y':
        return this.take(1)[0];
      case 'b':
        return this.take(4).readUInt32LE() !== 0;
      case 'n':
        return this.take(2).readInt16LE();
      case 'q':
        return this.take(2).readUInt16LE();
      case 'i':
        return this.take(4).readInt32LE();
      case 'u':
      case 'h':
        return this.take(4).readUInt32LE();
      case 'x':
        return this.take(8).readBigInt64LE();
      case 't':
        return this.take(8).readBigUInt64LE();
      case 'd':
        return this.take(8).readDoubleLE();
      case 's':
      case 'o': {
        const s = this.take(this.read('u')).toString('utf8');
        this.take(1);
        return s;
      }
      case 'g': {
        const s = this.take(this.read('y')).toString('latin1');
        this.take(1);
        return s;
      }
      case 'v': {
        const sig = this.read('g');
        if (firstType(sig) !== sig) throw new Error('a variant holds one value');
        return this.read(sig, depth + 1);
      }
      case '(':
        return splitTypes(type.slice(1, -1)).map((t) => this.read(t, depth + 1));
      case 'a': {
        const item = type.slice(1);
        const size = this.read('u');
        if (size > MAX_ARRAY) throw new Error('array too long');
        this.pad(ALIGN[item[0]]);
        const end = this.at + size;
        if (end > this.buf.length) throw new Error('message ends early');
        if (item[0] === '{') {
          const [k, v] = splitTypes(item.slice(1, -1));
          const out = Object.create(null);
          while (this.at < end) {
            this.pad(8);
            const key = this.read(k, depth + 1);
            out[key] = this.read(v, depth + 1);
          }
          return out;
        }
        const out = [];
        while (this.at < end) out.push(this.read(item, depth + 1));
        return out;
      }
      default:
        throw new Error(`cannot read ${type}`);
    }
  }
}

const FIELDS = { path: [1, 'o'], iface: [2, 's'], member: [3, 's'], error: [4, 's'], replyTo: [5, 'u'], destination: [6, 's'], sender: [7, 's'], sig: [8, 'g'] };
const FIELD_NAMES = Object.fromEntries(Object.entries(FIELDS).map(([name, [code]]) => [code, name]));

/** A whole message. `m`: { type, serial, path, iface, member, destination, sig, body, ... } */
function encode(m) {
  const body = new Writer();
  splitTypes(m.sig || '').forEach((t, i) => body.write(t, m.body[i]));
  const head = new Writer();
  head.push(Buffer.from(['l'.charCodeAt(0), m.type, 0, 1]));
  head.u32(body.length);
  head.u32(m.serial);
  const fields = [];
  for (const [name, [code, sig]] of Object.entries(FIELDS)) {
    if (m[name] !== undefined && m[name] !== '') fields.push([code, { sig, value: m[name] }]);
  }
  head.write('a(yv)', fields);
  head.pad(8);
  return Buffer.concat([head.bytes(), body.bytes()]);
}

/** { message, size } from the start of `buf`, or null until all of it is there. */
function decode(buf) {
  if (buf.length < 16) return null;
  // The bus passes a sender's own byte order through; everything on this machine is little.
  if (buf[0] !== 'l'.charCodeAt(0)) throw new Error('not a little-endian message');
  const bodySize = buf.readUInt32LE(4);
  const headSize = Math.ceil((16 + buf.readUInt32LE(12)) / 8) * 8;
  const size = headSize + bodySize;
  if (size > MAX_MESSAGE) throw new Error('message too long');
  if (buf.length < size) return null;
  const message = { type: buf[1], serial: buf.readUInt32LE(8), sig: '', body: [] };
  for (const [code, value] of new Reader(buf.subarray(0, headSize), 12).read('a(yv)')) {
    if (FIELD_NAMES[code]) message[FIELD_NAMES[code]] = value;
  }
  const body = new Reader(buf.subarray(headSize, size));
  message.body = splitTypes(message.sig).map((t) => body.read(t));
  return { message, size };
}

/** What net.connect takes for the first address in the list this can use. */
function busAddress(list = process.env.DBUS_SESSION_BUS_ADDRESS || `unix:path=/run/user/${process.getuid?.()}/bus`) {
  for (const address of list.split(';')) {
    if (!address.startsWith('unix:')) continue;
    const params = Object.fromEntries(address.slice(5).split(',').map((p) => p.split('=')));
    if (params.path) return { path: decodeURIComponent(params.path) };
    if (params.abstract) return { path: `\0${decodeURIComponent(params.abstract)}` };
  }
  return null;
}

class Bus {
  constructor(socket) {
    this.socket = socket;
    this.serial = 0;
    this.pending = new Map();
    this.listeners = new Set();
    this.buf = Buffer.alloc(0);
    this.closed = false;
    /** Called once when the connection is gone, whoever ended it. */
    this.onClose = null;
  }

  /** Connected, authenticated and named. */
  static connect(address = busAddress(), timeoutMs = 5000) {
    return new Promise((resolve, reject) => {
      if (!address) {
        reject(new Error('no session bus'));
        return;
      }
      const socket = net.connect(address);
      const fail = (e) => {
        clearTimeout(timer);
        socket.destroy();
        reject(e);
      };
      const timer = setTimeout(() => fail(new Error('the session bus did not answer')), timeoutMs);
      let line = '';
      const onAuth = (chunk) => {
        line += chunk.toString('latin1');
        if (!line.includes('\r\n')) return;
        if (!line.startsWith('OK ')) {
          fail(new Error('the session bus refused the connection'));
          return;
        }
        socket.off('data', onAuth);
        socket.off('error', fail);
        socket.write('BEGIN\r\n');
        const bus = new Bus(socket);
        bus.listen();
        bus
          .call('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'Hello')
          .then(([name]) => {
            clearTimeout(timer);
            bus.name = name;
            resolve(bus);
          })
          .catch(fail);
      };
      socket.on('error', fail);
      socket.on('data', onAuth);
      socket.on('connect', () => {
        const uid = Buffer.from(String(process.getuid?.() ?? 0)).toString('hex');
        socket.write(`\0AUTH EXTERNAL ${uid}\r\n`);
      });
    });
  }

  listen() {
    this.socket.on('data', (chunk) => {
      this.buf = this.buf.length ? Buffer.concat([this.buf, chunk]) : chunk;
      try {
        for (let next = decode(this.buf); next; next = decode(this.buf)) {
          this.buf = this.buf.subarray(next.size);
          this.receive(next.message);
          if (this.closed) return;
        }
      } catch (e) {
        // Out of step with the stream: nothing after this can be trusted.
        this.close(e);
      }
    });
    this.socket.on('error', (e) => this.close(e));
    this.socket.on('close', () => this.close(new Error('the session bus closed the connection')));
  }

  receive(m) {
    if (m.type === RETURN || m.type === ERROR) {
      const waiting = this.pending.get(m.replyTo);
      if (!waiting) return;
      this.pending.delete(m.replyTo);
      if (m.type === RETURN) waiting.resolve(m.body);
      else waiting.reject(Object.assign(new Error(typeof m.body[0] === 'string' ? m.body[0] : m.error), { name: m.error }));
    } else if (m.type === SIGNAL) {
      for (const fn of [...this.listeners]) fn(m);
    } else if (m.type === CALL && !this.closed) {
      // Nothing is offered here, and a caller should hear that rather than time out.
      this.send({ type: ERROR, destination: m.sender, replyTo: m.serial, error: 'org.freedesktop.DBus.Error.UnknownMethod' });
    }
  }

  send(m) {
    const serial = ++this.serial;
    this.socket.write(encode({ ...m, serial }));
    return serial;
  }

  /** A method call; resolves with the values it answers. */
  call(destination, path, iface, member, sig = '', body = []) {
    if (this.closed) return Promise.reject(new Error('the session bus connection is closed'));
    return new Promise((resolve, reject) => {
      const serial = this.send({ type: CALL, destination, path, iface, member, sig, body });
      this.pending.set(serial, { resolve, reject });
    });
  }

  /** Every signal that arrives; returns the unsubscribe. */
  onSignal(fn) {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  close(reason = new Error('closed')) {
    if (this.closed) return;
    this.closed = true;
    this.socket.destroy();
    for (const { reject } of this.pending.values()) reject(reason);
    this.pending.clear();
    this.listeners.clear();
    this.onClose?.(reason);
  }
}

module.exports = { Bus, busAddress, encode, decode, CALL, RETURN, ERROR, SIGNAL };
