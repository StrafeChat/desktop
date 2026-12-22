// Voice shortcuts while another window has focus (web.strafe.chat src/stores/globalShortcuts.ts
// decides which and when; it sets them only during a call, with the setting on).
//
// - Wherever the desktop has the GlobalShortcuts portal: portal.js. The only way on Wayland.
// - X11 without it: Electron's globalShortcut, which takes the keys for itself and reports
//   presses only, so no push-to-talk.
// - Wayland without it (a compositor that has none): nothing, and the page shows no setting.

const { toAccelerator } = require('./keys');
const { PortalShortcuts } = require('./portal');

const MAX_SHORTCUTS = 16;

/** Only what a shortcut is made of, whatever the page sent. */
function clean(list) {
  if (!Array.isArray(list)) return [];
  const out = [];
  const seen = new Set();
  for (const s of list.slice(0, MAX_SHORTCUTS)) {
    if (!s || typeof s.id !== 'string' || typeof s.combo !== 'string') continue;
    if (!/^[A-Za-z]{1,32}$/.test(s.id) || seen.has(s.id)) continue;
    seen.add(s.id);
    out.push({ id: s.id, combo: s.combo.slice(0, 64), description: String(s.description ?? '').slice(0, 128) });
  }
  return out;
}

class Shortcuts {
  /**
   * @param {{ onTrigger: (id: string, down: boolean) => void, globalShortcut: Electron.GlobalShortcut,
   *   wayland?: boolean, writeEntry?: () => void, debug?: (msg: string) => void, portal?: PortalShortcuts }} opts
   */
  constructor({ onTrigger, globalShortcut, wayland = process.env.XDG_SESSION_TYPE === 'wayland' || !!process.env.WAYLAND_DISPLAY, writeEntry, debug, portal }) {
    this.onTrigger = onTrigger;
    this.globalShortcut = globalShortcut;
    this.wayland = wayland;
    this.portal = portal ?? new PortalShortcuts({ writeEntry, onTrigger, debug });
    this.known = null;
    this.accelerators = [];
  }

  /** { mode, release }, or null when nothing works here. */
  info() {
    this.known ??= this.portal.available().then((yes) => {
      if (yes) return { mode: 'portal', release: true };
      return this.wayland ? null : { mode: 'grab', release: false };
    });
    return this.known;
  }

  async set(list) {
    const shortcuts = clean(list);
    const info = await this.info();
    if (!info) return { failed: shortcuts.map((s) => s.id), denied: false };
    if (info.mode === 'portal') return this.portal.set(shortcuts);
    this.release();
    const failed = [];
    for (const { id, combo } of shortcuts) {
      const accelerator = toAccelerator(combo);
      let ok = false;
      try {
        ok = !!accelerator && this.globalShortcut.register(accelerator, () => this.onTrigger(id, true));
      } catch {
        // Not an accelerator Electron knows.
      }
      if (ok) this.accelerators.push(accelerator);
      else failed.push(id);
    }
    return { failed, denied: false };
  }

  release() {
    for (const a of this.accelerators) this.globalShortcut.unregister(a);
    this.accelerators = [];
  }

  stop() {
    this.release();
    this.portal.stop();
  }
}

module.exports = { Shortcuts, clean };
