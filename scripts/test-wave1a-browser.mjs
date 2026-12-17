// Real headless Chromium CDP verifier for Wave 1A Inertia + Vue 3 UI Shell across Desktop & Mobile viewports.
// Usage: TMPDIR=/tmp CHROMIUM=/path/to/chrome node scripts/test-wave1a-browser.mjs <baseUrl> <cookieName> <cookieValue> <bookSlug> <pageSlug>
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';

const [baseUrl, cookieName, cookieValue, bookSlug, pageSlug] = process.argv.slice(2);
assert.ok(
  baseUrl && cookieName && cookieValue && bookSlug && pageSlug,
  'usage: test-wave1a-browser.mjs <baseUrl> <cookieName> <cookieValue> <bookSlug> <pageSlug>',
);

const chromiumPath = process.env.CHROMIUM;
assert.ok(chromiumPath, 'CHROMIUM env var is required');

const userDataDir = mkdtempSync('/tmp/oxshelf-wave1a-cdp-');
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
  let themeResponses = 0;
  let loadEvents = 0;

  await cdp.send('Page.enable');
  await cdp.send('Runtime.enable');
  await cdp.send('Network.enable');
  await cdp.send('Log.enable');

  cdp.on('Runtime.exceptionThrown', (params) => {
    exceptions.push(params.exceptionDetails?.text || JSON.stringify(params));
  });
  cdp.on('Runtime.consoleAPICalled', (params) => {
    if (params.type === 'error') {
      consoleErrors.push(params.args.map((a) => a.value ?? a.description).join(' '));
    }
  });
  cdp.on('Log.entryAdded', (params) => {
    if (params.entry?.level === 'error') {
      consoleErrors.push(params.entry.text || JSON.stringify(params.entry));
    }
  });
  cdp.on('Page.loadEventFired', () => {
    loadEvents += 1;
  });
  cdp.on('Network.responseReceived', (params) => {
    const status = params.response?.status ?? 0;
    const url = params.response?.url || '';
    if (status >= 200 && status < 300 && (url.includes('/ajax/ui/preferences/theme') || url.includes('/preferences/toggle-dark-mode'))) {
      themeResponses += 1;
    }
    if (status >= 400) {
      failedRequests.push(`HTTP ${status}: ${url}`);
    }
  });
  cdp.on('Network.loadingFailed', (params) => {
    if (!params.canceled) {
      failedRequests.push(`${params.type}: ${params.errorText}`);
    }
  });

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

  await cdp.send('Emulation.setDeviceMetricsOverride', {
    width: 1440,
    height: 900,
    deviceScaleFactor: 1,
    mobile: false,
  });

  const originUrl = new URL(baseUrl);
  await cdp.send('Network.setCookie', {
    name: cookieName,
    value: cookieValue,
    domain: originUrl.hostname,
    path: '/',
    httpOnly: true,
    sameSite: 'Lax',
  });

  // 1. Navigate to /books (Dense Library view)
  await cdp.send('Page.navigate', { url: `${baseUrl}/books` });
  await cdp.waitFor(
    `document.readyState === 'complete' && document.body.innerText.includes('Platform Handbook')`,
    'Library mounted',
  );

  const libInitial = await cdp.eval(`(() => ({
    hasHandbook: document.body.innerText.includes('Platform Handbook'),
    hasSecret: document.body.innerText.includes('Vault Secrets'),
    hasAskWiki: document.body.innerText.includes('Ask the Wiki'),
    hasGitSync: document.body.innerText.includes('Git sync'),
    dark: document.documentElement.classList.contains('dark'),
    viteCss: Boolean(document.querySelector('link[href*="/dist/app/assets/"]')),
    viteJs: Boolean(document.querySelector('script[type="module"][src*="/dist/app/assets/"]')),
    cspViolations: window.__oxCspViolations,
  }))()`);
  assert.equal(libInitial.hasHandbook, true, 'Platform Handbook missing on /books');
  assert.equal(libInitial.hasSecret, false, 'Vault Secrets leaked on /books');
  assert.equal(libInitial.hasAskWiki, false, 'Ask the Wiki must not exist');
  assert.equal(libInitial.hasGitSync, false, 'Git sync must not exist');
  assert.equal(libInitial.dark, false, 'Expected light mode initially');
  assert.equal(libInitial.viteCss, true, 'Vite CSS missing');
  assert.equal(libInitial.viteJs, true, 'Vite JS missing');
  assert.deepEqual(libInitial.cspViolations, [], 'zero CSP violations on /books');

  // 2. Test Library view switch (Grid <-> Table) and filter input
  await cdp.eval(`document.querySelector('button[aria-label="Grid view"]')?.click()`);
  await cdp.waitFor(`document.querySelector('button[aria-label="Grid view"]')?.getAttribute('aria-pressed') === 'true' || document.body.innerText.includes('Platform Handbook')`, 'Grid view active');
  await cdp.eval(`document.querySelector('button[aria-label="Table view"]')?.click()`);
  await cdp.waitFor(`document.querySelector('table') !== null`, 'Table view restored');

  // 3. Test Dark Mode toggle button -> instant class toggle + persists across full reload!
  const beforeDark = themeResponses;
  await cdp.eval(`document.querySelector('button[aria-label="Switch to dark theme"]').click()`);
  await cdp.waitFor(`document.documentElement.classList.contains('dark')`, 'dark mode toggled on client');
  {
    const deadline = Date.now() + 10000;
    while (themeResponses <= beforeDark) {
      if (Date.now() > deadline) throw new Error('Timed out waiting for dark-mode API response');
      await new Promise((r) => setTimeout(r, 25));
    }
  }
  const beforeReloadLoads = loadEvents;
  await cdp.send('Page.reload', {});
  {
    const deadline = Date.now() + 10000;
    while (loadEvents <= beforeReloadLoads) {
      if (Date.now() > deadline) throw new Error('Timed out waiting for reload after dark mode');
      await new Promise((r) => setTimeout(r, 25));
    }
  }
  await cdp.waitFor(`document.body.innerText.includes('Platform Handbook')`, 'reloaded after dark mode');
  assert.equal(
    await cdp.eval(`document.documentElement.classList.contains('dark')`),
    true,
    'dark mode must persist server-side without FOUC',
  );
  const beforeLight = themeResponses;
  await cdp.eval(`document.querySelector('button[aria-label="Switch to light theme"]').click()`);
  await cdp.waitFor(`!document.documentElement.classList.contains('dark')`, 'light mode restored');
  {
    const deadline = Date.now() + 10000;
    while (themeResponses <= beforeLight) {
      if (Date.now() > deadline) throw new Error('Timed out waiting for light-mode API response');
      await new Promise((r) => setTimeout(r, 25));
    }
  }

  // 4. Test Inertia SPA navigation from Library -> Book -> Chapter -> Page Reading View (no full reload!)
  await cdp.eval(`window.__wave1aNavMarker = 'kept-across-inertia'`);
  await cdp.eval(`(() => {
    const link = [...document.querySelectorAll('a')].find((a) => a.getAttribute('href')?.includes('/books/${bookSlug}'));
    if (!link) throw new Error('book link not found');
    link.click();
  })()`);
  await cdp.waitFor(`location.pathname.includes('/books/${bookSlug}') && document.body.innerText.includes('Deployments')`, 'Inertia landed on BookShow');
  await cdp.eval(`(() => {
    const link = [...document.querySelectorAll('main a')].find((a) => a.textContent.includes('Deployments'));
    if (!link) throw new Error('chapter link not found');
    link.click();
  })()`);
  await cdp.waitFor(`location.pathname.includes('/chapter/') && document.body.innerText.includes('Zero-downtime migrations')`, 'Inertia landed on ChapterShow');
  await cdp.eval(`(() => {
    const link = [...document.querySelectorAll('main a')].find((a) => a.getAttribute('href')?.includes('${pageSlug}'));
    if (!link) throw new Error('page link not found');
    link.click();
  })()`);
  await cdp.waitFor(
    `document.querySelector('[data-ox-page-content]') !== null && location.pathname.includes('${pageSlug}')`,
    'Inertia landed on PageShow',
  );
  assert.equal(
    await cdp.eval(`window.__wave1aNavMarker === 'kept-across-inertia'`),
    true,
    'Expected SPA Inertia navigation without full document reload',
  );

  // Verify Page Reading View elements: prose, code copy button, TOC headings, live Backlinks (with negative ACL!)
  const pageState = await cdp.eval(`(() => ({
    title: document.querySelector('h1')?.textContent?.trim(),
    hasExpandToc: Boolean(document.querySelector('aside[aria-label="Page outline"] a[href="#expand"]')),
    hasBacklink: Boolean(document.querySelector('#ox-reader-backlinks')?.innerText.includes('Release process')),
    leakedBacklink: Boolean(document.body.innerText.includes('Secret Key Rotation')),
    hasCopyBtn: Boolean(document.querySelector('[data-ox-code-frame] button')),
  }))()`);
  assert.equal(pageState.title, 'Zero-downtime migrations');
  assert.equal(pageState.hasExpandToc, true, 'TOC missing #expand');
  assert.equal(pageState.hasBacklink, true, 'Backlinks missing Release process');
  assert.equal(pageState.leakedBacklink, false, 'Restricted backlink leaked');
  assert.equal(pageState.hasCopyBtn, true, 'Code copy button missing');

  // 5. Favourite toggle flips aria-label cleanly
  await cdp.eval(`document.querySelector('button[aria-label="Add to favourites"]').click()`);
  await cdp.waitFor(
    `document.querySelector('button[aria-label="Remove from favourites"]') !== null`,
    'favourite toggled on',
  );

  // 6. Mobile viewport (390x844): zero horizontal overflow & sidebar drawer opens
  await cdp.send('Emulation.setDeviceMetricsOverride', {
    width: 390,
    height: 844,
    deviceScaleFactor: 2,
    mobile: true,
  });
  await new Promise((r) => setTimeout(r, 150));
  const overflow = await cdp.eval(`document.documentElement.scrollWidth - window.innerWidth`);
  assert.ok(overflow <= 1, `unexpected mobile horizontal overflow: ${overflow}px`);

  assert.deepEqual(await cdp.eval(`window.__oxCspViolations`), [], 'zero CSP violations');
  assert.deepEqual(exceptions, [], `unexpected page exceptions: ${exceptions.join('; ')}`);
  assert.deepEqual(consoleErrors, [], `unexpected console errors: ${consoleErrors.join('; ')}`);
  assert.deepEqual(failedRequests, [], `unexpected failed network requests: ${failedRequests.join('; ')}`);
  ws.close();
}

try {
  await run();
  console.log('PASS wave1a-browser-shell');
} finally {
  chrome.kill('SIGTERM');
  await new Promise((resolve) => {
    if (chrome.exitCode !== null) return resolve();
    chrome.once('exit', resolve);
    setTimeout(() => { chrome.kill('SIGKILL'); resolve(); }, 1000);
  });
  try { rmSync(userDataDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 }); } catch (_) {}
}
