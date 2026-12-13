// Single sign-on's way back into the app (RFC 8252 loopback redirect). The person signs in at
// their instance's identity provider in the system browser; the instance's /auth/sso/callback
// page then forwards the code and state to http://127.0.0.1:<port>/sso, which is this
// listener. The page in the app (web src/lib/sso.ts) finishes the sign-in with them and the
// client binding it kept - the code alone is useless to anyone else.
//
// One listener per sign-in, on a port the system picks, bound to 127.0.0.1 only. It takes the
// first /sso request and closes; it gives up after ten minutes or when cancelled.

const http = require('node:http');

const TIMEOUT_MS = 10 * 60 * 1000;
// What the browser tab shows once the app has the code. No script, nothing loaded from anywhere.
const DONE_PAGE = `<!doctype html><html><head><meta charset="utf-8"><title>Strafe</title>
<meta name="viewport" content="width=device-width,initial-scale=1">
<style>body{font-family:system-ui,sans-serif;background:#101216;color:#e6e6e6;display:grid;place-items:center;min-height:100vh;margin:0}
main{text-align:center;padding:2rem}h1{font-size:1.4rem;margin:0 0 .5rem}p{color:#a0a4ab;margin:0}</style></head>
<body><main><h1>You're signed in</h1><p>Return to the Strafe app. You can close this tab.</p></main></body></html>`;

/** Only these may come back, and only as short plain strings. */
function pick(params) {
  const out = {};
  for (const k of ['code', 'state', 'error']) {
    const v = params.get(k);
    if (typeof v === 'string' && v.length > 0 && v.length <= 4096) out[k] = v;
  }
  return out;
}

/**
 * @param {{ onArrive?: () => void, timeoutMs?: number }} [opts] onArrive brings the app forward.
 */
function createSsoLoopback(opts = {}) {
  const timeoutMs = opts.timeoutMs ?? TIMEOUT_MS;
  /** port -> { server, result: Promise, settle(value) } */
  const open = new Map();

  function finish(port, value) {
    const entry = open.get(port);
    if (!entry) return;
    open.delete(port);
    clearTimeout(entry.timer);
    entry.settle(value);
    entry.server.close();
    // A browser keeps its connection alive; drop it so the port is really free.
    entry.server.closeAllConnections?.();
  }

  /** Start a listener; resolves with its port. */
  function listen() {
    return new Promise((resolve, reject) => {
      let settle;
      const result = new Promise((r) => {
        settle = r;
      });
      const server = http.createServer((req, res) => {
        const url = new URL(req.url || '/', 'http://127.0.0.1');
        if (req.method !== 'GET' || url.pathname !== '/sso') {
          res.writeHead(404, { 'Content-Type': 'text/plain' });
          res.end('Not found');
          return;
        }
        res.writeHead(200, {
          'Content-Type': 'text/html; charset=utf-8',
          'Cache-Control': 'no-store',
          'Content-Security-Policy': "default-src 'none'; style-src 'unsafe-inline'",
          'Referrer-Policy': 'no-referrer',
          Connection: 'close',
        });
        const params = pick(url.searchParams);
        const port = server.address().port;
        // Flush DONE_PAGE to the socket before finish() closes the server and tears down
        // connections, otherwise the browser gets ERR_CONNECTION_RESET instead of the page.
        res.end(DONE_PAGE, () => {
          finish(port, params);
          opts.onArrive?.();
        });
      });
      server.on('error', reject);
      server.listen(0, '127.0.0.1', () => {
        const port = server.address().port;
        const timer = setTimeout(() => finish(port, null), timeoutMs);
        timer.unref?.();
        open.set(port, { server, result, settle, timer });
        resolve(port);
      });
    });
  }

  /** What the browser brought back to `port`, or null (timed out, cancelled, unknown port). */
  function wait(port) {
    const entry = open.get(Number(port));
    return entry ? entry.result : Promise.resolve(null);
  }

  function cancel(port) {
    finish(Number(port), null);
  }

  function closeAll() {
    for (const port of [...open.keys()]) finish(port, null);
  }

  return { listen, wait, cancel, closeAll };
}

module.exports = { createSsoLoopback };
