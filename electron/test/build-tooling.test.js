const { test } = require('node:test');
const assert = require('node:assert/strict');
const { mkdtemp, writeFile, mkdir, readFile, rm } = require('node:fs/promises');
const { tmpdir } = require('node:os');
const path = require('node:path');
const tar = require('tar');

test('patched tar retains the builder create/extract API', async () => {
 const dir = await mkdtemp(path.join(tmpdir(), 'strafe-builder-tar-'));
 try {
  await writeFile(path.join(dir, 'source.txt'), 'candidate asset');
  const archive = path.join(dir, 'asset.tar');
  await tar.create({ cwd: dir, file: archive }, ['source.txt']);
  const destination = path.join(dir, 'unpacked');
  await mkdir(destination);
  await tar.extract({ cwd: destination, file: archive });
  assert.equal(await readFile(path.join(destination, 'source.txt'), 'utf8'), 'candidate asset');
 } finally { await rm(dir, { recursive: true, force: true }); }
});
