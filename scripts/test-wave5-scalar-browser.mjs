// Mounted Wave 5 Scalar API Reference strict-CSP browser check against a live HTTP fixture.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtempSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { once } from 'node:events';

const input = [];
for await (const chunk of process.stdin) input.push(chunk);
const fixture = JSON.parse(Buffer.concat(input));
assert.ok(process.env.CHROMIUM, 'CHROMIUM env var required');

const userDataDir = mkdtempSync('/tmp/oxshelf-wave5-scalar-cdp-');
const chromeEnv = { ...process.env, TMPDIR: '/tmp', XDG_RUNTIME_DIR: '/tmp' };
delete chromeEnv.DBUS_SESSION_BUS_ADDRESS;
const chrome = spawn(process.env.CHROMIUM, [
  '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
  '--disable-background-networking', '--no-first-run', '--no-default-browser-check',
  '--remote-debugging-port=0', `--user-data-dir=${userDataDir}`, 'about:blank',
], {
  stdio: ['ignore', 'ignore', 'pipe'],
  env: chromeEnv,
});

function waitForWsEndpoint(proc) {
  return new Promise((resolve, reject) => {
    let stderr = '';
    const timer = setTimeout(() => reject(new Error(`Timed out waiting for Chromium CDP:\n${stderr}`)), 30000);
    proc.stderr.on('data', (chunk) => {
      stderr += chunk.toString();
      const match = stderr.match(/DevTools listening on (ws:\/\/[^\s]+)/);
      if (match) {
        clearTimeout(timer);
        resolve(match[1]);
      }
    });
    proc.once('exit', (code) => {
      clearTimeout(timer);
      reject(new Error(`Chromium exited early (${code}):\n${stderr}`));
    });
  });
}

class CdpClient {
  constructor(ws) {
    this.ws = ws;
    this.nextId = 1;
    this.pending = new Map();
    this.listeners = new Map();
    ws.addEventListener('close', () => {
      for (const req of this.pending.values()) req.reject(new Error('Chromium CDP closed'));
      this.pending.clear();
    });
    ws.addEventListener('message', (event) => {
      const msg = JSON.parse(String(event.data));
      if (msg.id) {
        const entry = this.pending.get(msg.id);
        if (entry) {
          this.pending.delete(msg.id);
          if (msg.error) entry.reject(new Error(`CDP ${entry.method}: ${JSON.stringify(msg.error)}`));
          else entry.resolve(msg.result);
        }
      } else if (msg.method) {
        for (const fn of (this.listeners.get(msg.method) || [])) fn(msg.params);
      }
    });
  }

  on(method, fn) {
    const list = this.listeners.get(method) || [];
    list.push(fn);
    this.listeners.set(method, list);
  }

  send(method, params = {}) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { method, resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async eval(expression) {
    const res = await this.send('Runtime.evaluate', {
      expression,
      awaitPromise: true,
      returnByValue: true,
    });
    if (res.exceptionDetails) {
      throw new Error(`Page exception: ${JSON.stringify(res.exceptionDetails)}`);
    }
    return res.result?.value;
  }

  async waitFor(expression, label, timeoutMs = 20000) {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      const value = await this.eval(expression);
      if (value) return value;
      await new Promise((r) => setTimeout(r, 100));
    }
    throw new Error(`Timed out waiting for: ${label}`);
  }
}

try {
  const browserWsUrl = await waitForWsEndpoint(chrome);
  const targetsRes = await fetch(browserWsUrl.replace('ws://', 'http://').replace(/\/devtools\/browser\/.*$/, '/json/list'));
  const targets = await targetsRes.json();
  const pageTarget = targets.find((t) => t.type === 'page') || targets[0];
  const ws = new WebSocket(pageTarget.webSocketDebuggerUrl);
  await once(ws, 'open');
  const cdp = new CdpClient(ws);

  await cdp.send('Page.enable');
  await cdp.send('Runtime.enable');
  await cdp.send('Network.enable');
  await cdp.send('Emulation.setDeviceMetricsOverride', {
    width: 1280,
    height: 900,
    deviceScaleFactor: 1,
    mobile: false,
  });

  const expectedOrigin = new URL(fixture.base_url).origin;
  const externalRequests = [];
  const specResponses = [];
  const consoleErrors = [];
  const pageExceptions = [];

  cdp.on('Network.requestWillBeSent', ({ request }) => {
    const url = request.url;
    if (url.startsWith('data:') || url.startsWith('blob:') || url === 'about:blank') return;
    try {
      const parsed = new URL(url);
      if (parsed.origin !== expectedOrigin) {
        externalRequests.push(url);
      }
    } catch {
      externalRequests.push(url);
    }
  });
  cdp.on('Network.responseReceived', ({ response }) => {
    if (response.url.endsWith('/api/openapi.json')) {
      specResponses.push({ url: response.url, status: response.status });
    }
  });
  cdp.on('Runtime.consoleAPICalled', ({ type, args }) => {
    if (type === 'error') {
      consoleErrors.push(args.map((a) => a.value ?? a.description ?? '').join(' '));
    }
  });
  cdp.on('Runtime.exceptionThrown', ({ exceptionDetails }) => {
    pageExceptions.push(exceptionDetails.text || JSON.stringify(exceptionDetails));
  });

  // Record every CSP violation before scripts run.
  await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
    source: `
      window.__oxCspViolations = [];
      document.addEventListener('securitypolicyviolation', (e) => {
        window.__oxCspViolations.push({
          violatedDirective: e.violatedDirective,
          effectiveDirective: e.effectiveDirective,
          blockedURI: e.blockedURI,
          sample: e.sample || '',
          target: e.target && e.target.outerHTML ? e.target.outerHTML.slice(0, 220) : '',
        });
      });
    `,
  });

  // Set authenticated session cookie on the exact origin before opening /kb/api/reference.
  const originUrl = new URL(fixture.base_url);
  await cdp.send('Network.setCookie', {
    name: fixture.cookie_name,
    value: fixture.session_id,
    domain: originUrl.hostname,
    path: '/',
    httpOnly: true,
    sameSite: 'Lax',
  });

  await cdp.send('Page.navigate', { url: `${fixture.base_url}/api/reference` });

  // Wait for Scalar to fetch /api/openapi.json and render API endpoints into the DOM.
  try {
    await cdp.waitFor(
      `(() => {
        const text = document.body ? document.body.innerText : '';
        return text.includes('OpenAPI 3.1.0') && text.includes('OxShelf') && text.toLowerCase().includes('pages');
      })()`,
      'Scalar API Reference to render OpenAPI 3.1 endpoints',
      15000,
    );
  } catch (err) {
    const diag = await cdp.eval(`(() => ({
      url: location.href,
      title: document.title,
      csp: window.__oxCspViolations,
      bodyText: document.body ? document.body.innerText.slice(0, 500) : '',
      rootHtml: document.getElementById('ox-scalar-root')?.innerHTML?.slice(0, 500) || '',
    }))()`);
    throw new Error(`${err.message}\ndiag=${JSON.stringify({ diag, consoleErrors, pageExceptions, specResponses, externalRequests }, null, 2)}`);
  }

  // Give any trailing async style/script tasks a moment to settle.
  await new Promise((r) => setTimeout(r, 500));

  const cspViolations = await cdp.eval('window.__oxCspViolations');
  const bodySummary = await cdp.eval(`(() => ({
    title: document.title,
    textLen: document.body.innerText.length,
    hasPages: document.body.innerText.toLowerCase().includes('pages'),
    hasBooks: document.body.innerText.toLowerCase().includes('books'),
    hasServer: document.body.innerText.includes(${JSON.stringify(fixture.base_url)}),
    hasScalarApp: Boolean(document.querySelector('#ox-scalar-root .scalar-app, #ox-scalar-root [class*="scalar"]')),
  }))()`);

  assert.equal(cspViolations.length, 0, `Expected 0 CSP violations, got: ${JSON.stringify(cspViolations)}`);
  assert.equal(externalRequests.length, 0, `Expected 0 external network requests, got: ${JSON.stringify(externalRequests)}`);
  assert.equal(pageExceptions.length, 0, `Expected 0 uncaught page exceptions, got: ${JSON.stringify(pageExceptions)}`);
  assert.equal(consoleErrors.length, 0, `Expected 0 console errors, got: ${JSON.stringify(consoleErrors)}`);
  assert.ok(
    specResponses.some((r) => r.status === 200 && r.url === `${fixture.base_url}/api/openapi.json`),
    `Expected 200 fetch of ${fixture.base_url}/api/openapi.json, got: ${JSON.stringify(specResponses)}`,
  );
  assert.ok(bodySummary.hasScalarApp, `Expected mounted Scalar DOM: ${JSON.stringify(bodySummary)}`);
  assert.ok(bodySummary.hasPages && bodySummary.hasBooks, `Expected OpenAPI endpoints rendered: ${JSON.stringify(bodySummary)}`);

  console.log('Wave 5 Scalar strict-CSP Chromium check passed:', JSON.stringify(bodySummary));
  ws.close();
} finally {
  chrome.kill('SIGKILL');
  await rm(userDataDir, { recursive: true, force: true });
}
