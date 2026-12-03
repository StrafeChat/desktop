const test = require('node:test');
const assert = require('node:assert/strict');
const { createSsoLoopback } = require('../src/ssoLoopback');

test('the first /sso request brings back the code and state, then the port closes', async () => {
  let arrived = 0;
  const lb = createSsoLoopback({ onArrive: () => arrived++ });
  const port = await lb.listen();
  assert.ok(port > 0);
  const waiting = lb.wait(port);
  const res = await fetch(`http://127.0.0.1:${port}/sso?code=abc&state=d.l.${port}.ff&extra=nope`);
  assert.equal(res.status, 200);
  assert.match(await res.text(), /Return to the Strafe app/);
  assert.equal(res.headers.get('cache-control'), 'no-store');
  assert.deepEqual(await waiting, { code: 'abc', state: `d.l.${port}.ff` });
  assert.equal(arrived, 1);
  await assert.rejects(fetch(`http://127.0.0.1:${port}/sso?code=again`));
});

test('the provider error comes back too', async () => {
  const lb = createSsoLoopback();
  const port = await lb.listen();
  const waiting = lb.wait(port);
  await fetch(`http://127.0.0.1:${port}/sso?error=access_denied&state=s`);
  assert.deepEqual(await waiting, { error: 'access_denied', state: 's' });
});

test('other paths are 404 and do not end the wait', async () => {
  const lb = createSsoLoopback();
  const port = await lb.listen();
  const res = await fetch(`http://127.0.0.1:${port}/favicon.ico`);
  assert.equal(res.status, 404);
  const waiting = lb.wait(port);
  lb.cancel(port);
  assert.equal(await waiting, null);
});

test('it gives up after the timeout, and an unknown port waits for nothing', async () => {
  const lb = createSsoLoopback({ timeoutMs: 50 });
  const port = await lb.listen();
  assert.equal(await lb.wait(port), null);
  assert.equal(await lb.wait(1), null);
});
