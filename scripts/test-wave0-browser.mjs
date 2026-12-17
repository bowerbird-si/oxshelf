// Real headless Chromium CDP verifier for Wave 0 strict-CSP + Inertia v3 + subpath mount.
// Invoked by tests/v2_wave0_wire.rs or manually:
//   TMPDIR=/tmp CHROMIUM=/path/to/chrome node scripts/test-wave0-browser.mjs <baseUrl> <cookieName> <cookieValue>
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';

const [baseUrl, cookieName, cookieValue] = process.argv.slice(2);
assert.ok(baseUrl && cookieName && cookieValue, 'usage: test-wave0-browser.mjs <baseUrl> <cookieName> <cookieValue>');

const chromiumPath = process.env.CHROMIUM;
assert.ok(chromiumPath, 'CHROMIUM env var is required');

const userDataDir = mkdtempSync('/tmp/oxshelf-cdp-');
const chrome = spawn(
  chromiumPath,
  [
    '--headless=new',
    '--no-sandbox',
    '--disable-gpu',
    '--disable-dev-shm-usage',
    '--remote-debugging-port=0',
    `--user-data-dir=${userDataDir}`,
    'about:blank',
  ],
  {
    env: { ...process.env, TMPDIR: '/tmp' },
    stdio: ['ignore', 'pipe', 'pipe'],
  },
);

function waitForWsEndpoint(proc) {
  return new Promise((resolve, reject) => {
    let stderr = '';
    const timer = setTimeout(() => reject(new Error(`Timed out waiting for Chromium CDP:\n${stderr}`)), 15000);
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
    ws.addEventListener('message', (event) => {
      const msg = JSON.parse(String(event.data));
      if (msg.id) {
        const entry = this.pending.get(msg.id);
        if (entry) {
          this.pending.delete(msg.id);
          if (msg.error) {
            entry.reject(new Error(`CDP ${entry.method}: ${JSON.stringify(msg.error)}`));
          } else {
            entry.resolve(msg.result);
          }
        }
      } else if (msg.method) {
        const fns = this.listeners.get(msg.method) || [];
        for (const fn of fns) fn(msg.params);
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

  async waitFor(expression, label, timeoutMs = 10000) {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      const value = await this.eval(expression);
      if (value) return value;
      await new Promise((r) => setTimeout(r, 50));
    }
    throw new Error(`Timed out waiting for: ${label}`);
  }
}

async function run() {
  const browserWsUrl = await waitForWsEndpoint(chrome);
  const parsed = new URL(browserWsUrl);
  const targetsRes = await fetch(`http://${parsed.host}/json/list`);
  const targets = await targetsRes.json();
  const pageTarget = targets.find((t) => t.type === 'page') || targets[0];
  assert.ok(pageTarget?.webSocketDebuggerUrl, 'no page target found');

  const ws = new WebSocket(pageTarget.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    ws.addEventListener('open', resolve, { once: true });
    ws.addEventListener('error', reject, { once: true });
  });
  const cdp = new CdpClient(ws);

  const consoleErrors = [];
  const exceptions = [];
  const failedRequests = [];
  const pageHeaders = [];

  await cdp.send('Page.enable');
  await cdp.send('Runtime.enable');
  await cdp.send('Network.enable');
  await cdp.send('Emulation.setDeviceMetricsOverride', {
    width: 1440,
    height: 900,
    deviceScaleFactor: 1,
    mobile: false,
  });

  cdp.on('Runtime.exceptionThrown', (params) => {
    exceptions.push(params.exceptionDetails?.text || JSON.stringify(params));
  });
  cdp.on('Runtime.consoleAPICalled', (params) => {
    if (params.type === 'error') {
      consoleErrors.push(params.args.map((a) => a.value ?? a.description).join(' '));
    }
  });
  cdp.on('Network.responseReceived', ({ type, response }) => {
    if (type === 'Document') pageHeaders.push(response.headers);
    if (response.status >= 400) {
      failedRequests.push(`HTTP ${response.status}: ${response.url}`);
    }
  });
  cdp.on('Network.loadingFailed', (params) => {
    if (!params.canceled) {
      failedRequests.push(`${params.type}: ${params.errorText}`);
    }
  });

  // Record securitypolicyviolation events on every document load.
  await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
    source: `
      window.__oxCspViolations = [];
      document.addEventListener('securitypolicyviolation', (e) => {
        window.__oxCspViolations.push({
          directive: e.violatedDirective,
          blocked: e.blockedURI,
          sample: e.sample || '',
        });
      });
    `,
  });

  const url = new URL(baseUrl);
  await cdp.send('Network.setCookie', {
    name: cookieName,
    value: cookieValue,
    domain: url.hostname,
    path: '/',
    httpOnly: true,
    sameSite: 'Lax',
  });

  // 1. Navigate to /wiki/books under subpath mount and verify strict CSP + Vue/Inertia boot.
  await cdp.send('Page.navigate', { url: `${baseUrl}/books` });
  await cdp.waitFor(
    `document.readyState === 'complete' && document.querySelector('ul[role="tree"][aria-label="Shelves"]') !== null && document.body.innerText.includes('Platform Docs')`,
    'Inertia Vue app boot on /wiki/books',
  );

  const policyHeader = Object.entries(pageHeaders.at(-1) || {}).find(
    ([k]) => k.toLowerCase() === 'content-security-policy',
  )?.[1] || '';
  assert.match(policyHeader, /script-src[^;]*'nonce-/);
  assert.match(policyHeader, /'strict-dynamic'/);
  assert.ok(!policyHeader.includes("'unsafe-eval'"), 'CSP must not allow unsafe-eval');

  const initialCheck = await cdp.eval(`(() => {
    const entryScript = document.querySelector('script[type="module"][src*="/wiki/dist/app/assets/"]');
    const cssLink = document.querySelector('link[rel="stylesheet"][href*="/wiki/dist/app/assets/"]');
    const navText = document.querySelector('aside')?.innerText || '';
    return {
      hasScriptNonce: Boolean(entryScript && entryScript.nonce),
      hasCssLink: Boolean(cssLink),
      hasShelf: navText.includes('Engineering'),
      leakedSecret: document.body.innerText.includes('Secret Runbook'),
      cspViolations: window.__oxCspViolations,
    };
  })()`);
  assert.equal(initialCheck.hasScriptNonce, true, 'Vite module script must carry CSP nonce');
  assert.equal(initialCheck.hasCssLink, true, 'Vite stylesheet link must load under /wiki mount');
  assert.equal(initialCheck.hasShelf, true, 'sidebar tree should render visible shelf');
  assert.equal(initialCheck.leakedSecret, false, 'page must not leak restricted book');
  assert.deepEqual(initialCheck.cspViolations, [], 'zero CSP violations on initial load');

  // 2. Small library auto-expands Engineering -> Platform Docs is visible; toggle collapse & re-expand works; expand Platform Docs -> lazy book nav.
  await cdp.waitFor(
    `document.querySelector('ul[role="tree"][aria-label="Shelves"]')?.innerText.includes('Platform Docs')`,
    'auto-expanded shelf shows Platform Docs',
  );
  await cdp.eval(`(() => {
    const shelfBtn = [...document.querySelectorAll('ul[role="tree"][aria-label="Shelves"] button')]
      .find((b) => b.closest('li')?.innerText.includes('Engineering'));
    if (!shelfBtn) throw new Error('Engineering shelf toggle not found');
    shelfBtn.click();
  })()`);
  await cdp.waitFor(
    `!document.querySelector('ul[role="tree"][aria-label="Shelves"]')?.innerText.includes('Platform Docs')`,
    'shelf collapse hides Platform Docs',
  );
  await cdp.eval(`(() => {
    const shelfBtn = [...document.querySelectorAll('ul[role="tree"][aria-label="Shelves"] button')]
      .find((b) => b.closest('li')?.innerText.includes('Engineering'));
    if (!shelfBtn) throw new Error('Engineering shelf toggle not found');
    shelfBtn.click();
  })()`);
  await cdp.waitFor(
    `document.querySelector('ul[role="tree"][aria-label="Shelves"]')?.innerText.includes('Platform Docs')`,
    'shelf re-expansion shows Platform Docs',
  );
  assert.equal(
    await cdp.eval(`document.querySelector('aside')?.innerText.includes('Secret Runbook')`),
    false,
    'expanded shelf must not leak restricted book',
  );

  await cdp.eval(`(() => {
    const bookToggle = [...document.querySelectorAll('ul[role="tree"][aria-label="Shelves"] button[aria-label*="Expand"], ul[role="tree"][aria-label="Shelves"] button[aria-expanded]')]
      .find((b) => b.closest('li')?.innerText.includes('Platform Docs') && !b.closest('li')?.innerText.includes('Engineering\\n'));
    if (bookToggle) bookToggle.click();
  })()`);

  // 3. Open Command Palette via topbar Search button -> query 'Deployment' finds Deployment Guide; 'Secret' finds nothing.
  await cdp.eval(`document.querySelector('button[aria-label="Search"]').click()`);
  await cdp.waitFor(`document.querySelector('[data-slot="command-palette"] input') !== null`, 'command palette open');
  await cdp.eval(`(() => {
    const input = document.querySelector('[data-slot="command-palette"] input');
    input.focus();
    input.value = 'Deployment';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  await cdp.waitFor(
    `document.querySelector('#palette-listbox')?.innerText.includes('Deployment Guide')`,
    'palette search finds Deployment Guide',
  );
  await cdp.eval(`(() => {
    const input = document.querySelector('[data-slot="command-palette"] input');
    input.value = 'Secret';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  await cdp.waitFor(
    `!document.querySelector('#palette-listbox')?.innerText.includes('Deployment Guide') && !document.querySelector('#palette-listbox')?.innerText.includes('Secret Runbook') && !document.querySelector('#palette-listbox')?.innerText.includes('Secret Incident')`,
    'palette hides restricted hits',
  );
  await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
  await cdp.waitFor(`!document.querySelector('[data-slot="command-palette"]')`, 'Escape closed command palette');

  // 4. Inertia SPA navigation from /wiki/books to /wiki/shelves/engineering (no full page reload) + history.back().
  await cdp.eval(`window.__oxInertiaNavMarker = 'kept-across-inertia'`);
  await cdp.eval(`(() => {
    const link = [...document.querySelectorAll('aside a')].find((a) => a.getAttribute('href')?.includes('/shelves/engineering'));
    if (!link) throw new Error('engineering shelf link not found');
    link.click();
  })()`);
  await cdp.waitFor(
    `location.pathname.includes('/wiki/shelves/engineering') && document.body.innerText.includes('Engineering')`,
    'Inertia SPA visit to /wiki/shelves/engineering',
  );
  assert.equal(
    await cdp.eval(`window.__oxInertiaNavMarker === 'kept-across-inertia'`),
    true,
    'Inertia SPA navigation must not trigger full document reload',
  );
  assert.deepEqual(await cdp.eval(`window.__oxCspViolations`), [], 'zero CSP violations after Inertia visit');

  await cdp.eval(`history.back()`);
  await cdp.waitFor(
    `location.pathname.endsWith('/wiki/books') && document.body.innerText.includes('Platform Docs')`,
    'history.back() restores /wiki/books',
  );
  assert.deepEqual(await cdp.eval(`window.__oxCspViolations`), [], 'zero CSP violations after history.back()');

  assert.deepEqual(exceptions, [], `unexpected page exceptions: ${exceptions.join('; ')}`);
  assert.deepEqual(consoleErrors, [], `unexpected console errors: ${consoleErrors.join('; ')}`);
  assert.deepEqual(failedRequests, [], `unexpected failed network requests: ${failedRequests.join('; ')}`);
  ws.close();
}

try {
  await run();
  console.log('PASS wave0-browser-csp-navigate');
} finally {
  chrome.kill('SIGTERM');
  await new Promise((resolve) => {
    if (chrome.exitCode !== null) return resolve();
    chrome.once('exit', resolve);
    setTimeout(() => { chrome.kill('SIGKILL'); resolve(); }, 1000);
  });
  try { rmSync(userDataDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 }); } catch (_) {}
}
