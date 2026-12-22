// Global shortcuts through org.freedesktop.portal.GlobalShortcuts, the only way there is on
// Wayland. The desktop shows the shortcuts to the person, who approves them and may choose
// other keys; from then on it says when each goes down and is let go.
//
// Electron's own globalShortcut can use this portal too, but reports only the press, and
// push-to-talk is all about the release.

const { randomBytes } = require('node:crypto');
const { INSTALLED_ID, HIDDEN_ID, writeHiddenEntry } = require('./appEntry');
const { Bus } = require('./dbus');
const { toPortalTrigger } = require('./keys');

const DESKTOP = 'org.freedesktop.portal.Desktop';
const PATH = '/org/freedesktop/portal/desktop';
const SHORTCUTS = 'org.freedesktop.portal.GlobalShortcuts';
const REQUEST = 'org.freedesktop.portal.Request';

/** A request's answers (org.freedesktop.portal.Request::Response). */
const RESPONSE_OK = 0;
const RESPONSE_CANCELLED = 1;

/** How long the portal gets to notice a .desktop file that was just written. */
const ENTRY_TRIES = 15;
const ENTRY_WAIT_MS = 200;

const str = (value) => ({ sig: 's', value });
const token = () => `strafe_${randomBytes(8).toString('hex')}`;

/** The ids in a List or Bind answer. */
const shortcutIds = ({ results }) => new Set((Array.isArray(results.shortcuts) ? results.shortcuts : []).map(([id]) => id));

class PortalShortcuts {
  /** @param {{ onTrigger: (id: string, down: boolean) => void, writeEntry?: () => void, debug?: (msg: string) => void, connect?: () => Promise<Bus>, entryWaitMs?: number }} opts */
  constructor({ onTrigger, writeEntry = writeHiddenEntry, debug = () => {}, connect = () => Bus.connect(), entryWaitMs = ENTRY_WAIT_MS }) {
    this.writeEntry = writeEntry;
    this.entryWaitMs = entryWaitMs;
    this.onTrigger = onTrigger;
    this.debug = debug;
    this.connect = connect;
    this.bus = null;
    /** Goes up with every set(), so an answer to an earlier one is dropped. */
    this.generation = 0;
  }

  /** Whether this desktop has the portal. */
  async available() {
    let bus;
    try {
      bus = await this.connect();
      const [version] = await bus.call(DESKTOP, PATH, 'org.freedesktop.DBus.Properties', 'Get', 'ss', [SHORTCUTS, 'version']);
      return version >= 1;
    } catch {
      return false;
    } finally {
      bus?.close();
    }
  }

  /** Replace the shortcuts. A session takes its shortcuts once, so each set is a new session on
   * a new connection, and closing the connection ends the one before. */
  async set(shortcuts) {
    this.stop();
    const generation = this.generation;
    const result = { failed: [], denied: false };
    if (shortcuts.length === 0) return result;
    const bus = await this.connect();
    if (generation !== this.generation) {
      bus.close();
      return result;
    }
    this.bus = bus;
    const held = new Set();
    bus.onClose = () => {
      // The portal went away with a key down: nobody is left to say it was let go.
      for (const id of held) this.onTrigger(id, false);
      held.clear();
      if (this.bus === bus) this.bus = null;
    };
    try {
      await this.identify(bus);
      const created = await this.request(bus, 'CreateSession', 'a{sv}', (options) => [{ ...options, session_handle_token: str(token()) }]);
      const session = created.results.session_handle;
      if (created.code !== RESPONSE_OK || typeof session !== 'string') throw new Error('the desktop did not open a shortcuts session');

      const ids = new Set(shortcuts.map((s) => s.id));
      bus.onSignal((m) => {
        if (m.iface !== SHORTCUTS || m.path !== PATH || m.body[0] !== session || !ids.has(m.body[1])) return;
        const id = m.body[1];
        if (m.member === 'Activated') {
          // A held key repeats on some desktops.
          if (held.has(id)) return;
          held.add(id);
          this.onTrigger(id, true);
        } else if (m.member === 'Deactivated' && held.delete(id)) {
          this.onTrigger(id, false);
        }
      });

      // KDE keeps what was approved before and lists it in the new session, already working;
      // binding again would show its dialog at every call. Others list nothing until bound.
      const listed = await this.request(bus, 'ListShortcuts', 'oa{sv}', (options) => [session, options]).catch((e) => {
        if (bus.closed) throw e;
        return { code: RESPONSE_OK, results: {} };
      });
      const known = shortcutIds(listed);
      if ([...ids].every((id) => known.has(id))) return result;

      const wanted = shortcuts.map((s) => {
        const about = { description: str(s.description) };
        const trigger = toPortalTrigger(s.combo);
        if (trigger) about.preferred_trigger = str(trigger);
        return [s.id, about];
      });
      const bound = await this.request(bus, 'BindShortcuts', 'oa(sa{sv})sa{sv}', (options) => [session, wanted, '', options]);
      if (bound.code !== RESPONSE_OK) {
        result.denied = bound.code === RESPONSE_CANCELLED;
        if (!result.denied) result.failed = [...ids];
        bus.close();
        return result;
      }
      const got = shortcutIds(bound);
      result.failed = [...ids].filter((id) => !got.has(id));
      return result;
    } catch (e) {
      bus.close();
      // Replaced or stopped while the dialog was open: not a failure of this set.
      if (generation !== this.generation) return { failed: [], denied: false };
      throw e;
    }
  }

  /** Tell the portal who is asking: it refuses an app it cannot name, and remembers an approval
   * by that name. */
  async identify(bus) {
    const register = async (id) => {
      try {
        await bus.call(DESKTOP, PATH, 'org.freedesktop.host.portal.Registry', 'Register', 'sa{sv}', [id, {}]);
        return true;
      } catch (e) {
        // A portal from before the registry works the name out for itself.
        if (/\.Unknown(Method|Interface|Object)$/.test(e.name)) return true;
        if (bus.closed) throw e;
        this.debug(`portal registry: ${e.message}`);
        return false;
      }
    };
    if ((await register(INSTALLED_ID)) || (await register(HIDDEN_ID))) return;
    this.writeEntry();
    for (let i = 0; i < ENTRY_TRIES; i++) {
      await new Promise((resolve) => setTimeout(resolve, this.entryWaitMs));
      if (await register(HIDDEN_ID)) return;
    }
    // Not named: opening the session says why, if that matters here.
  }

  /** A portal method that answers through a Request object. `args` gets the options to send. */
  async request(bus, member, sig, args) {
    const handle = token();
    // Known before the call, so an answer that beats the method's own return is not missed.
    const path = `${PATH}/request/${bus.name.slice(1).replace(/\./g, '_')}/${handle}`;
    let settle;
    const answer = new Promise((resolve) => {
      settle = resolve;
    });
    const paths = new Set([path]);
    const off = bus.onSignal((m) => {
      if (m.iface === REQUEST && m.member === 'Response' && paths.has(m.path)) settle({ code: m.body[0], results: m.body[1] ?? {} });
    });
    const closed = bus.onClose;
    const gone = new Promise((_, reject) => {
      bus.onClose = (reason) => {
        closed?.(reason);
        reject(reason);
      };
    });
    gone.catch(() => {});
    try {
      const [actual] = await bus.call(DESKTOP, PATH, SHORTCUTS, member, sig, args({ handle_token: str(handle) }));
      paths.add(actual);
      return await Promise.race([answer, gone]);
    } finally {
      off();
      bus.onClose = closed;
    }
  }

  stop() {
    this.generation++;
    const bus = this.bus;
    this.bus = null;
    bus?.close();
  }
}

module.exports = { PortalShortcuts };
