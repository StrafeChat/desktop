// The name the desktop portal knows Strafe by. It answers a global-shortcuts request only from
// an app with a .desktop file: the deb and rpm install one, an AppImage run as it is has none.
// For that case this writes a hidden entry of its own (no menu shows it) when the person first
// uses the shortcuts, and never otherwise. No Electron here.

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { execLine, launchArgv } = require('../autostart');

/** The packages' own entry (electron-builder.yml, desktopName). */
const INSTALLED_ID = 'Strafe';
const HIDDEN_ID = 'chat.strafe.desktop';

function hiddenEntryPath(env = process.env) {
  const v = env.XDG_DATA_HOME;
  const data = v && path.isAbsolute(v) ? v : path.join(os.homedir(), '.local', 'share');
  return path.join(data, 'applications', `${HIDDEN_ID}.desktop`);
}

/** Write the hidden entry, for the binary running now (an AppImage may have moved).
 * @param {Parameters<typeof launchArgv>[0]} [opts] */
function writeHiddenEntry(opts = {}) {
  // The same command as start at login, without its --minimized.
  const argv = launchArgv(opts).slice(0, -1);
  const text = ['[Desktop Entry]', 'Type=Application', 'Name=Strafe', `Exec=${execLine(argv)}`, 'Icon=strafe-desktop', 'NoDisplay=true', 'Terminal=false', ''].join('\n');
  const file = hiddenEntryPath(opts.env);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(`${file}.tmp`, text, { mode: 0o644 });
  fs.renameSync(`${file}.tmp`, file);
}

module.exports = { INSTALLED_ID, HIDDEN_ID, hiddenEntryPath, writeHiddenEntry };
