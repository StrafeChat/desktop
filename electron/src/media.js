// Microphone, camera and screen sharing for calls.
//
// The app's own pages get the media a call needs without being asked twice: the person
// already chose to join, and the operating system still has the final say (PipeWire or
// PulseAudio for devices, the desktop portal for the screen on Wayland). Nothing else on
// any page gets anything - an embed asking for the camera or a location is refused.

const { BrowserWindow, desktopCapturer } = require('electron');
const env = require('./env');

const ALLOWED = new Set([
  'media',
  'display-capture',
  'notifications',
  'clipboard-sanitized-write',
  'fullscreen',
  // Choosing the output device in Settings -> Voice (setSinkId).
  'speaker-selection',
]);

/** A source picked in the app's own picker (X11) is good for one getDisplayMedia call, and
 * only for a minute: a stale choice must never share a screen the person has since forgotten
 * they picked. */
const CHOICE_TTL_MS = 60_000;
let choice = null;

const isWayland = () => process.env.XDG_SESSION_TYPE === 'wayland';

/**
 * Wayland: the desktop portal is the only thing that may show what is on screen, so the app
 * cannot draw its own previews there. What it can do is ask first whether a screen or a
 * window is wanted - the portal then lists only that kind - and share the last pick again.
 * Chromium keeps the portal's grant for a source it captured while the app runs (the same
 * mechanism that lets one portal prompt cover both listing and capturing), so handing it the
 * remembered source again normally starts without a prompt; if the portal no longer accepts
 * the grant, it simply asks again.
 */
let portalChoice = null;
/** The last source the portal handed over this run: { source, kind }. */
let lastPortalSource = null;

function takePortalChoice() {
  const c = portalChoice;
  portalChoice = null;
  return c && Date.now() < c.expires ? c.mode : null;
}

/** For the app's dialog on Wayland: null elsewhere, else what can be offered. */
function portal() {
  if (!isWayland()) return null;
  return {
    last: lastPortalSource ? { kind: lastPortalSource.kind } : null,
  };
}

/** What the next getDisplayMedia call asks the portal for: 'screen', 'window' or 'last'. */
function preparePortal(mode) {
  if (mode !== 'screen' && mode !== 'window' && mode !== 'last') throw new Error('Unknown kind of source.');
  if (!isWayland()) throw new Error('Only the Wayland portal takes this.');
  portalChoice = { mode, expires: Date.now() + CHOICE_TTL_MS };
}

function takeChoice() {
  const c = choice;
  choice = null;
  return c && Date.now() < c.expires ? c.id : null;
}

/** On X11, a picker's worth of sources for the app's own picker; on Wayland, null - the
 * portal shows the system's picker when the client calls getDisplayMedia. */
async function sources() {
  if (isWayland()) return null;
  const list = await desktopCapturer.getSources({
    types: ['screen', 'window'],
    thumbnailSize: { width: 320, height: 180 },
    fetchWindowIcons: true,
  });
  return list.map((s) => {
    const out = {
      id: s.id,
      name: s.name,
      kind: s.id.startsWith('screen:') ? 'screen' : 'window',
      thumbnail: s.thumbnail && !s.thumbnail.isEmpty() ? s.thumbnail.toDataURL() : '',
    };
    if (s.appIcon && !s.appIcon.isEmpty()) out.appIcon = s.appIcon.toDataURL();
    return out;
  });
}

/** The source the next getDisplayMedia call shares (from sources() above). */
function choose(id) {
  if (typeof id !== 'string' || !/^(screen|window):/.test(id)) throw new Error('That is not a source from the list.');
  choice = { id, expires: Date.now() + CHOICE_TTL_MS };
}

/** Development only: share without a picker, for automated call tests. "self" is the app's
 * own window, so a test never captures someone's real screen. */
function devSource(request, list) {
  const want = env.dev.shareSource;
  if (!want) return null;
  if (want === 'self') {
    const own = BrowserWindow.getAllWindows().find((w) => w.webContents.mainFrame === request.frame);
    const id = own && own.getMediaSourceId();
    return list.find((s) => s.id === id) || null;
  }
  return list.find((s) => s.name.includes(want)) || null;
}

async function pickDisplaySource(request) {
  const chosen = takeChoice();
  if (chosen) {
    // Thumbnails are not needed to look the source up again.
    const list = await desktopCapturer.getSources({ types: ['screen', 'window'], thumbnailSize: { width: 0, height: 0 } });
    return list.find((s) => s.id === chosen) || null;
  }
  if (isWayland()) {
    const mode = takePortalChoice();
    if (mode === 'last' && lastPortalSource) return lastPortalSource.source;
    // Listing sources on Wayland is what opens the portal's picker; it hands back the one
    // the person picked, or nothing if they cancelled. Asking for one kind makes the portal
    // list only that kind.
    const kind = mode === 'screen' || mode === 'window' ? mode : null;
    const list = await desktopCapturer.getSources({ types: kind ? [kind] : ['screen', 'window'] });
    const source = list[0] || null;
    if (source) {
      lastPortalSource = { source, kind: kind || (source.id.startsWith('window:') ? 'window' : 'screen') };
    }
    return source;
  }
  // X11 without a choice from the app's picker: nothing is shared unasked.
  if (!env.dev.shareSource) return null;
  const list = await desktopCapturer.getSources({ types: ['screen', 'window'], thumbnailSize: { width: 0, height: 0 } });
  return devSource(request, list);
}

function setUpMedia(ses) {
  ses.setPermissionRequestHandler((wc, permission, callback, details) => {
    callback(ALLOWED.has(permission) && env.isAppUrl(details.requestingUrl || wc.getURL()));
  });
  ses.setPermissionCheckHandler((_wc, permission, requestingOrigin) => ALLOWED.has(permission) && env.isAppUrl(requestingOrigin));
  ses.setDisplayMediaRequestHandler(async (request, callback) => {
    let source = null;
    try {
      const fromApp = env.isAppUrl(request.securityOrigin) || (request.frame && env.isAppUrl(request.frame.url));
      if (fromApp) source = await pickDisplaySource(request);
    } catch (e) {
      console.error(`screen share: ${e.message}`);
    }
    // null is the refusal (getDisplayMedia rejects with NotAllowedError). An empty object
    // would make Electron throw "Video was requested, but no video stream was provided".
    try {
      callback(source ? { video: source } : null);
    } catch (e) {
      // The requesting frame went away while the picker was open.
      console.error(`screen share: ${e.message}`);
    }
  });
}

module.exports = { setUpMedia, sources, choose, portal, preparePortal, ALLOWED };
