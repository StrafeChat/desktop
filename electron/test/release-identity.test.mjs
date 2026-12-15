import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { spawnSync } from 'node:child_process';

for (const newline of ['\n', '\r\n']) {
  test(`release identity accepts ${newline === '\n' ? 'LF' : 'CRLF'} and rejects a mismatched Cargo version`, () => {
    const root = mkdtempSync(join(tmpdir(), 'strafe-release-identity-'));
    try {
      mkdirSync(join(root, 'scripts'));
      mkdirSync(join(root, 'src-tauri'));
      writeFileSync(join(root, 'scripts/check-release.mjs'), readFileSync(new URL('../../scripts/check-release.mjs', import.meta.url)));
      writeFileSync(join(root, 'package.json'), JSON.stringify({ version: '1.2.3-beta.1' }));
      writeFileSync(join(root, 'package-lock.json'), JSON.stringify({ version: '1.2.3-beta.1', packages: { '': { version: '1.2.3-beta.1' } } }));
      writeFileSync(join(root, 'src-tauri/Cargo.toml'), ['[package]', 'name = "strafe-desktop"', 'version = "1.2.3-beta.1"', ''].join(newline));
      const lock = ['[[package]]', 'name = "strafe-desktop"', 'version = "1.2.3-beta.1"', ''].join(newline);
      writeFileSync(join(root, 'src-tauri/Cargo.lock'), lock);
      const run = () => spawnSync(process.execPath, [join(root, 'scripts/check-release.mjs')], {
        encoding: 'utf8', env: { ...process.env, GITHUB_REF_TYPE: 'branch', GITHUB_OUTPUT: join(root, 'outputs') },
      });
      let result = run();
      assert.equal(result.status, 0, result.stderr);
      assert.match(readFileSync(join(root, 'outputs'), 'utf8'), /windows_bundles=nsis\n/);
      writeFileSync(join(root, 'src-tauri/Cargo.lock'), lock.replace('1.2.3-beta.1', '1.2.4'));
      result = run();
      assert.notEqual(result.status, 0);
      assert.match(result.stderr, /versions must match/);
      // Stable versions retain both Windows installer formats.
      for (const path of ['package.json', 'package-lock.json', 'src-tauri/Cargo.toml', 'src-tauri/Cargo.lock']) {
        const file = join(root, path);
        writeFileSync(file, readFileSync(file, 'utf8').replaceAll('1.2.3-beta.1', '1.2.3').replaceAll('1.2.4', '1.2.3'));
      }
      result = run();
      assert.equal(result.status, 0, result.stderr);
      assert.match(readFileSync(join(root, 'outputs'), 'utf8'), /windows_bundles=nsis,msi\n$/);

    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
}
