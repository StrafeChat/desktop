// The Strafe Linux shell: the web client on Chromium.
//
// The Tauri shell renders the client with WebKitGTK on Linux, and WebKitGTK has no WebRTC
// engine fit for calls (docs/linux-voice.md). This shell runs the same client on Chromium -
// the engine Windows already gets through WebView2 - so calls run on libwebrtc with insertable
// streams for the end-to-end encryption. Windows and macOS stay on Tauri; everything here
// copies what src-tauri does, file for file where a file is involved, so moving from the old
// Linux app to this one keeps accounts, settings and start-at-login.
//
// The order below matters: paths and switches must be set before the single-instance lock
// (which lives in the profile directory) and before ready.

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { app, globalShortcut, Menu, powerMonitor, protocol, session } = require('electron');
const env = require('./env');
const { SCHEME } = require('./origin');
const store = require('./store');
const autostart = require('./autostart');
const windows = require('./window');
const { registerAppProtocol, setUpEmbedReferer } = require('./protocol');
const { setUpMedia } = require('./media');
const { createTray } = require('./tray');
const { registerIpc } = require('./ipc');
const { Discord, DISCORD_APP_ID } = require('./discord');
const { Games } = require('./games');
const { Music } = require('./music');
const { Shortcuts } = require('./shortcuts');
const { writeHiddenEntry } = require('./shortcuts/appEntry');
const { hasBusctl } = require('./music/mpris');
const { gamesFile, loadGames } = require('./games/data');

/** The Tauri app's identifier, and so the name of the directories it keeps its files in. */
const IDENTIFIER = 'chat.strafe.desktop';

/**
 * Game activity (src/games): off until the person turns it on in Settings -> Activity, and then
 * it tells only the main window what to share. Null when the game list cannot be read, which
 * leaves the feature out of the bridge altogether.
 */
function startGames(configDir, debug) {
  let data;
  try {
    data = loadGames(env.dev.gamesFile ? path.resolve(env.dev.gamesFile) : gamesFile({ packaged: app.isPackaged, resourcesPath: process.resourcesPath }));
  } catch (e) {
    console.error(`game activity is unavailable: could not read games.json (${e.message})`);
    return null;
  }
  const poll = Number(env.dev.gamesPollMs);
  const games = new Games({
    configDir,
    data,
    debug,
    ...(Number.isInteger(poll) && poll >= 1000 ? { intervalMs: poll } : {}),
    // Popups run the whole client too; only the main window reports a game.
    onActivity: (activity) => {
      const win = windows.mainWindow();
      if (win && !win.isDestroyed() && !win.webContents.isDestroyed()) win.webContents.send('strafe:games:activity', activity);
    },
  });
  games.start();
  return games;
}

/**
 * Listening activity (src/music): off until turned on in Settings -> Activity, then the track
 * playing now goes to the main window only. Null without busctl (no MPRIS to read), which
 * leaves the feature out of the bridge.
 */
function startMusic(configDir, debug) {
  if (!hasBusctl()) {
    debug('listening activity is unavailable: busctl is not installed');
    return null;
  }
  const music = new Music({
    configDir,
    debug,
    onListening: (track) => {
      const win = windows.mainWindow();
      if (win && !win.isDestroyed() && !win.webContents.isDestroyed()) win.webContents.send('strafe:music:listening', track);
    },
  });
  music.start();
  return music;
}

/** Voice shortcuts outside the window (src/shortcuts): listens for nothing until the page asks. */
function startShortcuts(debug) {
  return new Shortcuts({
    globalShortcut,
    writeEntry: () => writeHiddenEntry({ appPath: app.isPackaged ? undefined : app.getAppPath() }),
    debug,
    onTrigger: (id, down) => {
      const win = windows.mainWindow();
      if (win && !win.isDestroyed() && !win.webContents.isDestroyed()) win.webContents.send('strafe:shortcuts:trigger', id, down);
    },
  });
}

/** An XDG base directory, or its default when unset or (which the spec says to ignore)
 * relative. */
function xdgDir(name, fallback) {
  const v = process.env[name];
  return v && path.isAbsolute(v) ? v : path.join(os.homedir(), fallback);
}

// ---- development only -------------------------------------------------------------------

if (!app.isPackaged) {
  // `electron .` reports this directory's package.json version; what Settings should show is
  // the desktop app's, which both shells share. (app.setVersion is missing from Electron's
  // typings but is what its own default app calls, hence the guard rather than a crash.)
  try {
    const { version } = JSON.parse(fs.readFileSync(path.resolve(__dirname, '..', '..', 'package.json'), 'utf8'));
    // @ts-ignore - see above
    if (typeof version === 'string' && version && typeof app.setVersion === 'function') app.setVersion(version);
  } catch {
    // Run from somewhere else: keep Electron's answer.
  }
  if (/^\d+$/.test(env.dev.debugPort)) {
    app.commandLine.appendSwitch('remote-debugging-port', env.dev.debugPort);
    app.commandLine.appendSwitch('remote-debugging-address', '127.0.0.1');
  }
}

// ---- paths --------------------------------------------------------------------------------

// accounts.json and prefs.json in the same directory the Tauri shell keeps them in, so they
// carry over. Chromium's own data (IndexedDB, caches, local storage) goes in a subdirectory
// of the data directory, beside the old shell's WebKit data, which it could not read anyway.
{
  const profile = env.dev.profile ? path.resolve(env.dev.profile) : '';
  const userData = profile || path.join(xdgDir('XDG_CONFIG_HOME', '.config'), IDENTIFIER);
  const sessionData = profile ? path.join(profile, 'chromium') : path.join(xdgDir('XDG_DATA_HOME', '.local/share'), IDENTIFIER, 'chromium');
  app.setPath('userData', userData);
  app.setPath('sessionData', sessionData);
  // Crash dumps stay on this machine (nothing uploads them); keep them out of the config dir.
  app.setPath('crashDumps', path.join(sessionData, 'Crashpad'));
}

// ---- switches -----------------------------------------------------------------------------

// Screen capture through xdg-desktop-portal + PipeWire: the only way on Wayland.
app.commandLine.appendSwitch('enable-features', 'WebRTCPipeWireCapturer');
// Every renderer sandboxed, whatever a window's own options say.
app.enableSandbox();

// ---- one instance ---------------------------------------------------------------------------

// A second launch (the menu entry clicked while Strafe sits in the tray, or a login launch
// racing a manual one) raises the running window instead of starting a second app with its
// own gateway session.
if (!app.requestSingleInstanceLock()) {
  app.quit();
} else {
  app.on('second-instance', () => windows.showMain());

  // tauri://localhost behaves like an https origin to the page: fetch, CORS, secure context
  // (getUserMedia needs one), streamed media.
  protocol.registerSchemesAsPrivileged([
    {
      scheme: SCHEME,
      privileges: { standard: true, secure: true, supportFetchAPI: true, corsEnabled: true, stream: true, codeCache: true },
    },
  ]);

  let ctx = null;

  app.whenReady().then(() => {
    // No menu bar, and none of the default menu's shortcuts (reload, devtools, zoom): the
    // client draws its own title bar.
    Menu.setApplicationMenu(null);
    const ses = session.defaultSession;
    // Chromium's spell checker would fetch dictionaries from Google; off for the whole session.
    ses.setSpellCheckerEnabled(false);
    registerAppProtocol();
    setUpEmbedReferer(ses);
    setUpMedia(ses);

    const configDir = app.getPath('userData');
    const debug = app.isPackaged ? () => {} : (msg) => console.error(msg);
    ctx = { configDir, prefs: store.loadPrefs(configDir), discord: null, games: null, music: null, shortcuts: startShortcuts(debug) };
    // STRAFE_DISCORD_APP_ID (development only) swaps the application; empty turns it off.
    const appId = env.dev.discordAppId !== undefined ? env.dev.discordAppId.trim() : DISCORD_APP_ID;
    ctx.discord = new Discord({
      appId,
      enabled: ctx.prefs.discordPresence,
      debug,
    });
    ctx.games = startGames(configDir, debug);
    ctx.music = startMusic(configDir, debug);
    // Back from sleep: the game (or song) being shared may have ended hours ago.
    powerMonitor.on('resume', () => {
      ctx?.games?.resume();
      ctx?.music?.resume();
    });

    // Before the window loads: its preload asks for strafe:info synchronously.
    registerIpc(ctx);
    windows.createMainWindow(ctx);
    createTray({ showMain: windows.showMain });

    // A login entry written for another copy (the AppImage moved, the old shell's binary) is
    // pointed at this one. Not from a development run: that would aim the installed app's
    // login entry at node_modules.
    if (app.isPackaged) {
      try {
        autostart.refresh();
      } catch (e) {
        console.error(`could not update the start-at-login entry: ${e.message}`);
      }
    }
  });

  // From here on, closing a window means it.
  app.on('before-quit', () => windows.setQuitting());
  // Leave Discord showing nothing rather than a Strafe that has gone, and stop looking for games.
  app.on('will-quit', () => {
    ctx?.discord?.stop();
    ctx?.games?.stop();
    ctx?.music?.stop();
    ctx?.shortcuts.stop();
  });
  app.on('window-all-closed', () => app.quit());
}
