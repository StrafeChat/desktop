import { readFileSync, appendFileSync } from 'node:fs';
const root = new URL('../', import.meta.url);
const pkg = JSON.parse(readFileSync(new URL('package.json', root)));
const lock = JSON.parse(readFileSync(new URL('package-lock.json', root)));
const cargoLock = readFileSync(new URL('src-tauri/Cargo.lock', root), 'utf8').replace(/\r\n/g, '\n');
const cargo = readFileSync(new URL('src-tauri/Cargo.toml', root), 'utf8').replace(/\r\n/g, '\n');
if (lock.version !== pkg.version || lock.packages[''].version !== pkg.version || !cargo.split(/\n\[/)[0].includes(`version = "${pkg.version}"`) || !cargoLock.includes(`name = "strafe-desktop"\nversion = "${pkg.version}"`)) {
 throw new Error('Desktop package, lockfile and Cargo versions must match');
}
if (process.env.GITHUB_REF_TYPE === 'tag' && process.env.GITHUB_REF_NAME !== `v${pkg.version}`) {
 throw new Error('Release tag does not match desktop version');
}
console.log(`Release identity: ${pkg.version}`);

if (process.env.GITHUB_OUTPUT) appendFileSync(process.env.GITHUB_OUTPUT, `version=${pkg.version}\nprerelease=${pkg.version.includes('-')}\nwindows_bundles=${pkg.version.includes('-') ? 'nsis' : 'nsis,msi'}\n`);
