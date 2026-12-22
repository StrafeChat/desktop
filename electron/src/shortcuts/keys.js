// The page's combos ("Ctrl+Shift+M": modifiers, then KeyboardEvent.key) as the two forms the
// system takes: an Electron accelerator, and an XDG shortcut string for the portal
// (https://specifications.freedesktop.org/shortcuts-spec/).

const MODIFIERS = ['Ctrl', 'Alt', 'Shift', 'Meta'];

/** KeyboardEvent.key -> [Electron accelerator key, xkb keysym name]. Letters, digits and
 * F-keys are worked out below. */
const NAMED = {
  Space: ['Space', 'space'],
  Enter: ['Return', 'Return'],
  Tab: ['Tab', 'Tab'],
  Backspace: ['Backspace', 'BackSpace'],
  Delete: ['Delete', 'Delete'],
  Insert: ['Insert', 'Insert'],
  Home: ['Home', 'Home'],
  End: ['End', 'End'],
  PageUp: ['PageUp', 'Page_Up'],
  PageDown: ['PageDown', 'Page_Down'],
  ArrowUp: ['Up', 'Up'],
  ArrowDown: ['Down', 'Down'],
  ArrowLeft: ['Left', 'Left'],
  ArrowRight: ['Right', 'Right'],
  Escape: ['Escape', 'Escape'],
  PrintScreen: ['PrintScreen', 'Print'],
  ScrollLock: ['Scrolllock', 'Scroll_Lock'],
  NumLock: ['Numlock', 'Num_Lock'],
  CapsLock: ['Capslock', 'Caps_Lock'],
  Pause: [null, 'Pause'],
  AudioVolumeUp: ['VolumeUp', 'XF86AudioRaiseVolume'],
  AudioVolumeDown: ['VolumeDown', 'XF86AudioLowerVolume'],
  AudioVolumeMute: ['VolumeMute', 'XF86AudioMute'],
  MediaTrackNext: ['MediaNextTrack', 'XF86AudioNext'],
  MediaTrackPrevious: ['MediaPreviousTrack', 'XF86AudioPrev'],
  MediaStop: ['MediaStop', 'XF86AudioStop'],
  MediaPlayPause: ['MediaPlayPause', 'XF86AudioPlay'],
  '`': ['`', 'grave'],
  '-': ['-', 'minus'],
  '=': ['=', 'equal'],
  '[': ['[', 'bracketleft'],
  ']': [']', 'bracketright'],
  '\\': ['\\', 'backslash'],
  ';': [';', 'semicolon'],
  "'": ["'", 'apostrophe'],
  ',': [',', 'comma'],
  '.': ['.', 'period'],
  '/': ['/', 'slash'],
};

/** With Shift held the page records the shifted character ("Ctrl+Shift+!"); the system wants
 * the key it is on. US layout, the only one that can be assumed without reading the keymap. */
const UNSHIFTED = {
  '~': '`', '!': '1', '@': '2', '#': '3', $: '4', '%': '5', '^': '6', '&': '7', '*': '8', '(': '9', ')': '0',
  _: '-', '+': '=', '{': '[', '}': ']', '|': '\\', ':': ';', '"': "'", '<': ',', '>': '.', '?': '/',
};

/** { mods, key } or null when the combo is not one the page would send. */
function parseCombo(combo) {
  if (typeof combo !== 'string' || !combo || combo.length > 64) return null;
  let rest = combo;
  const mods = [];
  for (const m of MODIFIERS) {
    if (rest.startsWith(`${m}+`) && rest.length > m.length + 1) {
      mods.push(m);
      rest = rest.slice(m.length + 1);
    }
  }
  const key = mods.includes('Shift') && Object.hasOwn(UNSHIFTED, rest) ? UNSHIFTED[rest] : rest;
  return key ? { mods, key } : null;
}

/** [accelerator key, keysym] for a key, either null when that form has no name for it. */
function names(key) {
  if (/^[A-Z0-9]$/.test(key)) return [key, key.toLowerCase()];
  if (/^F([1-9]|1[0-9]|2[0-4])$/.test(key)) return [key, key];
  return Object.hasOwn(NAMED, key) ? NAMED[key] : [null, null];
}

/** "Control+Shift+M", or null. */
function toAccelerator(combo) {
  const c = parseCombo(combo);
  const key = c && names(c.key)[0];
  if (!key) return null;
  const mods = { Ctrl: 'Control', Alt: 'Alt', Shift: 'Shift', Meta: 'Super' };
  return [...c.mods.map((m) => mods[m]), key].join('+');
}

/** "CTRL+SHIFT+m", or null. */
function toPortalTrigger(combo) {
  const c = parseCombo(combo);
  const key = c && names(c.key)[1];
  if (!key) return null;
  const mods = { Ctrl: 'CTRL', Alt: 'ALT', Shift: 'SHIFT', Meta: 'LOGO' };
  return [...c.mods.map((m) => mods[m]), key].join('+');
}

module.exports = { parseCombo, toAccelerator, toPortalTrigger };
