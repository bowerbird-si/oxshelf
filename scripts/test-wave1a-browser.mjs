// Real headless Chromium CDP verifier for Wave 1A v2 UI Shell across Desktop, Wide Mode, and Phone viewports.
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
  let expectBrokenStream = false;
  let brokenStreamEvents = 0;
  const brokenStreamRequestIds = new Set();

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
      const text = params.entry.text || JSON.stringify(params.entry);
      if (expectBrokenStream && text.includes('ERR_INCOMPLETE_CHUNKED_ENCODING')) {
        return;
      }
      consoleErrors.push(text);
    }
  });
  cdp.on('Network.requestWillBeSent', (params) => {
    const url = params.request?.url || '';
    const hasNavHeader =
      params.request?.headers?.['X-Livewire-Navigate'] === '1' ||
      params.request?.headers?.['x-livewire-navigate'] === '1';
    if (expectBrokenStream && hasNavHeader && url.includes('/pages/recently-updated')) {
      brokenStreamRequestIds.add(params.requestId);
    }
  });
  let darkToggleResponses = 0;
  let loadEvents = 0;
  cdp.on('Page.loadEventFired', () => {
    loadEvents += 1;
  });
  cdp.on('Network.responseReceived', (params) => {
    const status = params.response?.status ?? 0;
    const url = params.response?.url || '';
    if (status >= 200 && status < 300 && url.includes('/preferences/toggle-dark-mode')) {
      darkToggleResponses += 1;
    }
    if (status >= 400) {
      failedRequests.push(`HTTP ${status}: ${url}`);
    }
  });
  cdp.on('Network.loadingFailed', (params) => {
    if (!params.canceled) {
      if (expectBrokenStream && brokenStreamRequestIds.has(params.requestId)) {
        brokenStreamRequestIds.delete(params.requestId);
        brokenStreamEvents += 1;
      } else {
        failedRequests.push(`${params.type}: ${params.errorText}`);
      }
    }
  });

  // Desktop viewport (1440x900)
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
  try {
    await cdp.waitFor(`window.Livewire && window.__oxShelfShellReady && document.querySelector('#lib-rows')`, 'Library mounted');
  } catch (err) {
    const diag = await cdp.eval(`({
      href: location.href,
      title: document.title,
      livewire: Boolean(window.Livewire),
      shellReady: Boolean(window.__oxShelfShellReady),
      hasLibRows: Boolean(document.querySelector('#lib-rows')),
      bodyPreview: document.body?.innerText?.slice(0, 300),
    })`);
    throw new Error(`${err.message}\ndiag=${JSON.stringify(diag)}\nconsole=${JSON.stringify(consoleErrors)}\nexc=${JSON.stringify(exceptions)}\nnet=${JSON.stringify(failedRequests)}`);
  }

  const libInitial = await cdp.eval(`(() => ({
    hasHandbook: document.body.innerText.includes('Platform Handbook'),
    hasSecret: document.body.innerText.includes('Vault Secrets'),
    hasAskWiki: document.body.innerText.includes('Ask the Wiki'),
    hasGitSync: document.body.innerText.includes('Git sync'),
    dark: document.documentElement.classList.contains('dark'),
    v2Css: Boolean(document.querySelector('link[href*="/dist/v2.css"]')),
    shellJs: Boolean(document.querySelector('script[src*="/dist/shell.js"]')),
    manualFilter: document.querySelector('#ox-cmdk-dialog .command')?.getAttribute('data-filter'),
  }))()`);
  assert.equal(libInitial.hasHandbook, true, 'Platform Handbook missing on /books');
  assert.equal(libInitial.hasSecret, false, 'Vault Secrets leaked on /books');
  assert.equal(libInitial.hasAskWiki, false, 'Ask the Wiki must not exist');
  assert.equal(libInitial.hasGitSync, false, 'Git sync must not exist');
  assert.equal(libInitial.dark, false, 'Expected light mode initially');
  assert.equal(libInitial.v2Css, true, 'v2.css missing');
  assert.equal(libInitial.shellJs, true, 'shell.js missing');
  assert.equal(libInitial.manualFilter, 'manual', 'cmd-dialog must use manual-filter');

  // 2. Test Library keyboard shortcuts: 'f' focuses filter, typing inside input does NOT trigger 'd' dark mode!
  await cdp.eval(`document.dispatchEvent(new KeyboardEvent('keydown', { key: 'f', bubbles: true }))`);
  const focusedFilter = await cdp.eval(`document.activeElement?.id === 'lib-q'`);
  assert.equal(focusedFilter, true, 'f shortcut did not focus #lib-q');
  await cdp.eval(`document.getElementById('lib-q').dispatchEvent(new KeyboardEvent('keydown', { key: 'd', bubbles: true }))`);
  assert.equal(await cdp.eval(`document.documentElement.classList.contains('dark')`), false, 'd inside input must not toggle dark mode');
  await cdp.eval(`document.activeElement.blur()`);

  // 3. Test Library view switch ('g' toggles Covers grid -> Table) and Shelf group toggle
  await cdp.eval(`document.dispatchEvent(new KeyboardEvent('keydown', { key: 'g', bubbles: true }))`);
  await cdp.waitFor(`Boolean(document.querySelector('#lib-grid .ox-card'))`, 'Grid view rendered via g shortcut');
  await cdp.eval(`document.dispatchEvent(new KeyboardEvent('keydown', { key: 'g', bubbles: true }))`);
  await cdp.waitFor(`Boolean(document.querySelector('#lib-table #lib-rows'))`, 'Table view restored via g shortcut');

  // Test Library J/K cursor & X selection + bulk bar + toast
  await cdp.eval(`document.dispatchEvent(new KeyboardEvent('keydown', { key: 'j', bubbles: true }))`);
  assert.equal(await cdp.eval(`Boolean(document.querySelector('#lib-rows tr[data-cursor="true"]'))`), true, 'J shortcut sets row cursor');
  await cdp.eval(`document.dispatchEvent(new KeyboardEvent('keydown', { key: 'x', bubbles: true }))`);
  await cdp.waitFor(`document.querySelector('#lib-toolbar')?.hasAttribute('data-selected')`, 'X shortcut selected row and showed bulk bar');
  await cdp.eval(`document.querySelector('#lib-clearsel')?.click()`);
  await cdp.waitFor(`!document.querySelector('#lib-toolbar')?.hasAttribute('data-selected')`, 'Clear selection hid bulk bar');

  // 4. Test Dark Mode 'd' shortcut -> instant class toggle + persists across full reload!
  const beforeDarkPatch = darkToggleResponses;
  await cdp.eval(`document.dispatchEvent(new KeyboardEvent('keydown', { key: 'd', bubbles: true }))`);
  await cdp.waitFor(`document.documentElement.classList.contains('dark')`, 'dark mode toggled on client');
  {
    const deadline = Date.now() + 10000;
    while (darkToggleResponses <= beforeDarkPatch) {
      if (Date.now() > deadline) throw new Error('Timed out waiting for dark-mode PATCH response');
      await new Promise((r) => setTimeout(r, 25));
    }
  }
  const beforeReloadLoads = loadEvents;
  await cdp.send('Page.reload', {});
  {
    const deadline = Date.now() + 10000;
    while (loadEvents <= beforeReloadLoads) {
      if (Date.now() > deadline) throw new Error('Timed out waiting for reload lifecycle after dark mode');
      await new Promise((r) => setTimeout(r, 25));
    }
  }
  await cdp.waitFor(`window.Livewire && window.__oxShelfShellReady`, 'reloaded after dark mode');
  assert.equal(await cdp.eval(`document.documentElement.classList.contains('dark')`), true, 'dark mode must persist server-side without FOUC');
  // Toggle back to light mode and await PATCH completion
  const beforeLightPatch = darkToggleResponses;
  await cdp.eval(`document.dispatchEvent(new KeyboardEvent('keydown', { key: 'd', bubbles: true }))`);
  await cdp.waitFor(`!document.documentElement.classList.contains('dark')`, 'light mode restored');
  {
    const deadline = Date.now() + 10000;
    while (darkToggleResponses <= beforeLightPatch) {
      if (Date.now() > deadline) throw new Error('Timed out waiting for light-mode PATCH response');
      await new Promise((r) => setTimeout(r, 25));
    }
  }

  // 5. Test Sidebar lazy tree expand (Shelf -> Book -> Chapter -> Page) + negative ACL
  await cdp.eval(`document.querySelector('[data-ox-component="nav-tree"] button[data-kind="shelf"]').click()`);
  await cdp.waitFor(`document.querySelector('[data-ox-component="nav-tree"] button[data-kind="book"]')`, 'book expanded in tree');
  assert.equal(
    await cdp.eval(`document.querySelector('[data-ox-component="nav-tree"]').innerText.includes('Vault Secrets')`),
    false,
    'Vault Secrets must never appear in tree',
  );
  await cdp.eval(`document.querySelector('[data-ox-component="nav-tree"] button[data-kind="book"]').click()`);
  await cdp.waitFor(`document.querySelector('[data-ox-component="nav-tree"] button[data-kind="chapter"]')`, 'chapter expanded in tree');
  await cdp.eval(`document.querySelector('[data-ox-component="nav-tree"] button[data-kind="chapter"]').click()`);
  await cdp.waitFor(
    `document.querySelector('[data-ox-component="nav-tree"]').innerText.includes('Zero-downtime migrations')`,
    'page rendered under expanded chapter',
  );

  // 6. Test wire:navigate from tree to Page Reading View (no full reload!)
  await cdp.eval(`window.__wave1aNavMarker = 'kept-across-wire-navigate'`);
  await cdp.eval(`(() => {
    const link = [...document.querySelectorAll('[data-ox-component="nav-tree"] a[data-kind="page"]')]
      .find((a) => a.textContent.includes('Zero-downtime migrations'));
    if (!link) throw new Error('page link not found');
    link.click();
  })()`);
  await cdp.waitFor(`document.querySelector('#prose') && location.pathname.includes('${pageSlug}')`, 'wire:navigate landed on page');
  assert.equal(
    await cdp.eval(`window.__wave1aNavMarker === 'kept-across-wire-navigate'`),
    true,
    'Expected SPA wire:navigate without full document reload between v2 pages',
  );

  // Verify Page Reading View elements: prose, code copy button, TOC headings, live Backlinks (with negative ACL!)
  const pageState = await cdp.eval(`(() => ({
    title: document.querySelector('#title')?.textContent?.trim(),
    hasExpandToc: Boolean(document.querySelector('.ox-rail .ox-toc a[href="#expand"]')),
    hasBacklink: Boolean(document.querySelector('.ox-rail .ox-backlinks')?.innerText.includes('Release process')),
    leakedBacklink: Boolean(document.querySelector('.ox-rail .ox-backlinks')?.innerText.includes('Secret Key Rotation')),
    hasCopyBtn: Boolean(document.querySelector('#prose pre .ox-code-copy')),
  }))()`);
  assert.equal(pageState.title, 'Zero-downtime migrations');
  assert.equal(pageState.hasExpandToc, true, 'TOC missing #expand');
  assert.equal(pageState.hasBacklink, true, 'Backlinks missing Release process');
  assert.equal(pageState.leakedBacklink, false, 'Restricted backlink leaked into rail');
  assert.equal(pageState.hasCopyBtn, true, 'Code copy button missing');

  // 7. Test Page overflow menu (ox-page-menu) Favourite toggle -> dispatches toast into #toaster!
  await cdp.eval(`document.querySelector('#page-menu-trigger').click()`);
  await cdp.waitFor(`document.querySelector('#page-menu-popover')?.getAttribute('aria-hidden') === 'false'`, 'page menu opened');
  await cdp.eval(`document.querySelector('#pm-2').click()`);
  await cdp.waitFor(`document.querySelector('#toaster')?.innerText.includes('Added to favourites')`, 'favourite toast shown');

  // 8. Test Cmd+K palette keyboard shortcut, server search, focus restoration
  await cdp.eval(`document.querySelector('.ox-search').focus()`);
  await cdp.eval(`document.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true }))`);
  await cdp.waitFor(`document.querySelector('#ox-cmdk-dialog')?.open === true`, 'Cmd+K opened dialog');
  await cdp.eval(`(() => {
    const input = document.querySelector('#ox-cmdk-dialog input[data-ox-cmdk-input="1"]');
    input.value = 'Release';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  await cdp.waitFor(
    `document.querySelector('#ox-cmdk-dialog [role="menu"]')?.innerText.includes('Release process')`,
    'Cmd+K returned Release process hit',
  );
  await cdp.eval(`document.querySelector('#ox-cmdk-dialog').close()`);
  await cdp.waitFor(`document.activeElement?.classList.contains('ox-search')`, 'focus restored to palette trigger');

  // 9. Test Wide Mode ('w') + Desktop Right Sheet TOC (#toc-panel becomes .sheet[data-side="right"])
  await cdp.eval(`document.dispatchEvent(new KeyboardEvent('keydown', { key: 'w', bubbles: true }))`);
  await cdp.waitFor(`document.documentElement.hasAttribute('data-wide')`, 'Wide mode activated via w');
  await cdp.eval(`document.querySelector('button[data-ox="toc"][data-show="wide"]').click()`);
  await cdp.waitFor(`document.querySelector('#toc-panel')?.open === true`, 'TOC sheet opened in wide mode');
  const wideSheet = await cdp.eval(`({ cls: document.querySelector('#toc-panel').className, side: document.querySelector('#toc-panel').dataset.side })`);
  assert.equal(wideSheet.cls, 'sheet', 'Wide mode TOC must be a right sheet');
  assert.equal(wideSheet.side, 'right', 'Wide mode TOC side must be right');
  await cdp.eval(`document.querySelector('#toc-panel').close()`);
  await cdp.eval(`document.dispatchEvent(new KeyboardEvent('keydown', { key: 'w', bubbles: true }))`);
  assert.equal(await cdp.eval(`document.documentElement.hasAttribute('data-wide')`), false, 'Wide mode disabled');

  // 10. Test Sidebar collapse ('[') + persistence across wire:navigate back to Library & history.back()
  await cdp.eval(`document.dispatchEvent(new KeyboardEvent('keydown', { key: '[', bubbles: true }))`);
  await cdp.waitFor(`document.querySelector('#sidebar')?.getAttribute('aria-hidden') === 'true'`, 'sidebar collapsed via [');
  await new Promise((r) => setTimeout(r, 80));
  await cdp.eval(`history.back()`);
  await cdp.waitFor(`Boolean(document.querySelector('#lib-rows'))`, 'history.back returned to Library');
  assert.equal(
    await cdp.eval(`document.querySelector('#sidebar')?.getAttribute('aria-hidden') === 'true'`),
    true,
    'non-privileged sidebar collapsed UI state must persist across navigation',
  );
  // Restore sidebar open
  await cdp.eval(`document.dispatchEvent(new KeyboardEvent('keydown', { key: '[', bubbles: true }))`);
  await cdp.waitFor(`document.querySelector('#sidebar')?.getAttribute('aria-hidden') === 'false'`, 'sidebar reopened');

  // 10b. Verify Library input, Library tag facet click, and Cmd+K search + monotonic seq STILL WORK after history.back()!
  await cdp.eval(`(() => {
    const input = document.querySelector('#lib-q');
    input.value = 'NoSuchBook';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  await cdp.waitFor(
    `document.querySelector('#lib-count')?.textContent?.includes('0 of 1')`,
    'restored Library #lib-q input filters live after history.back()',
  );
  await cdp.eval(`(() => {
    const input = document.querySelector('#lib-q');
    input.value = '';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  await cdp.waitFor(
    `document.querySelector('#lib-count')?.textContent?.includes('1 of 1')`,
    'restored Library #lib-q cleared back to 1 of 1',
  );
  await cdp.eval(`document.querySelector('#f-tag-trigger')?.click()`);
  await cdp.waitFor(
    `document.querySelector('#f-tag-popover')?.getAttribute('aria-hidden') === 'false'`,
    'restored tag dropdown opened after history.back()',
  );
  await cdp.eval(`document.querySelector('[data-ox-lib-tag="database"]')?.click()`);
  await cdp.waitFor(
    `document.querySelector('#f-tag-trigger')?.hasAttribute('data-active')`,
    'restored Library tag click toggled facet after history.back()',
  );
  await cdp.eval(`document.querySelector('#lib-reset')?.click()`);
  await cdp.waitFor(
    `!document.querySelector('#f-tag-trigger')?.hasAttribute('data-active')`,
    'restored Library reset cleared tag facet',
  );

  // Open Cmd+K on restored Library page and search -> verifies rebinding AND seq > restored last_seq!
  await cdp.eval(`document.querySelector('.ox-search').focus()`);
  await cdp.eval(`document.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true }))`);
  await cdp.waitFor(`document.querySelector('#ox-cmdk-dialog')?.open === true`, 'restored Cmd+K opened after history.back()');
  await cdp.eval(`(() => {
    const input = document.querySelector('#ox-cmdk-dialog input[data-ox-cmdk-input="1"]');
    input.value = 'Zero-downtime';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  await cdp.waitFor(
    `document.querySelector('#ox-cmdk-dialog [role="menu"]')?.innerText.includes('Zero-downtime migrations')`,
    'restored Cmd+K search returned live hit after history.back()',
  );
  await cdp.eval(`document.querySelector('#ox-cmdk-dialog').close()`);
  await cdp.waitFor(
    `document.activeElement?.classList.contains('ox-search')`,
    'restored Cmd+K dialog focus restoration works after history.back()',
  );

  // 10c. Verify overlapping navigation ignores a superseded late SAME-POLICY response
  // AND suppresses Livewire's Be[n].whenFailed -> mp() retry past 2 x 250ms!
  const testOrigin = originUrl.origin;
  await fetch(`${testOrigin}/__test/reset-policy`, { method: 'POST' });
  const sameDelayRes = await fetch(`${testOrigin}/__test/delay-recent-same-policy`, { method: 'POST' });
  assert.equal(sameDelayRes.status, 204, 'delay-recent-same-policy endpoint failed');
  await cdp.eval(`(() => {
    window.__oxOverlapMarker = 'kept-on-same-policy-overlap';
    const recentLink = document.querySelector('#sidebar a[href*="/pages/recently-updated"][wire\\\\:navigate]');
    const homeLink = document.querySelector('#sidebar a[href$="/wiki/"][wire\\\\:navigate], #sidebar a[href$="/wiki"][wire\\\\:navigate]');
    if (!recentLink || !homeLink) throw new Error('sidebar nav links not found');
    recentLink.click();
    setTimeout(() => homeLink.click(), 30);
  })()`);
  await cdp.waitFor(
    `document.body.innerText.includes('Workspace overview') && window.__oxOverlapMarker === 'kept-on-same-policy-overlap'`,
    'second click landed on Home during same-policy overlap',
  );
  // Wait 700ms (> 2 x 250ms) so both the original prefetch and any unsuppressed retry would have completed.
  await new Promise((r) => setTimeout(r, 700));
  assert.equal(
    await cdp.eval(`!location.pathname.includes('/pages/recently-updated') && document.body.innerText.includes('Workspace overview') && window.__oxOverlapMarker === 'kept-on-same-policy-overlap'`),
    true,
    'superseded same-policy navigation A (and any retry) must not replace navigation B',
  );
  const samePolicyCount = Number(await (await fetch(`${testOrigin}/__test/recent-nav-count`)).text());
  assert.equal(
    samePolicyCount,
    1,
    `superseded prefetch must not trigger a fallback retry request (got ${samePolicyCount})`,
  );
  await fetch(`${testOrigin}/__test/reset-policy`, { method: 'POST' });

  // 10c-2. Verify a slow streaming response body after fast headers cannot replace a newer navigation!
  await cdp.eval(`document.querySelector('#sidebar a[href*="/books"][wire\\\\:navigate]')?.click()`);
  await cdp.waitFor(`Boolean(document.querySelector('#lib-rows'))`, 'returned to Library for delayed-body overlap test');
  const bodyDelayRes = await fetch(`${testOrigin}/__test/delay-recent-body`, { method: 'POST' });
  assert.equal(bodyDelayRes.status, 204, 'delay-recent-body endpoint failed');
  await cdp.eval(`(() => {
    window.__oxOverlapMarker = 'kept-on-delayed-body';
    const recentLink = document.querySelector('#sidebar a[href*="/pages/recently-updated"][wire\\\\:navigate]');
    const homeLink = document.querySelector('#sidebar a[href$="/wiki/"][wire\\\\:navigate], #sidebar a[href$="/wiki"][wire\\\\:navigate]');
    if (!recentLink || !homeLink) throw new Error('sidebar nav links not found');
    recentLink.click();
    setTimeout(() => homeLink.click(), 30);
  })()`);
  await cdp.waitFor(
    `document.body.innerText.includes('Workspace overview') && window.__oxOverlapMarker === 'kept-on-delayed-body'`,
    'second click landed on Home while navigation A body was still streaming',
  );
  await new Promise((r) => setTimeout(r, 480));
  assert.equal(
    await cdp.eval(`!location.pathname.includes('/pages/recently-updated') && document.body.innerText.includes('Workspace overview') && window.__oxOverlapMarker === 'kept-on-delayed-body'`),
    true,
    'superseded delayed-body navigation A must not replace navigation B',
  );
  const delayedBodyCount = Number(await (await fetch(`${testOrigin}/__test/recent-nav-count`)).text());
  assert.equal(
    delayedBodyCount,
    1,
    `superseded delayed-body prefetch must not retry (got ${delayedBodyCount})`,
  );
  await fetch(`${testOrigin}/__test/reset-policy`, { method: 'POST' });

  // 10c-2b. Verify a superseded stream that FAILS mid-body also suppresses Livewire's retry!
  await cdp.eval(`document.querySelector('#sidebar a[href*="/books"][wire\\\\:navigate]')?.click()`);
  await cdp.waitFor(`Boolean(document.querySelector('#lib-rows'))`, 'returned to Library for failing-body overlap test');
  const bodyFailRes = await fetch(`${testOrigin}/__test/fail-recent-body`, { method: 'POST' });
  assert.equal(bodyFailRes.status, 204, 'fail-recent-body endpoint failed');
  expectBrokenStream = true;
  brokenStreamEvents = 0;
  brokenStreamRequestIds.clear();
  await cdp.eval(`(() => {
    window.__oxOverlapMarker = 'kept-on-failed-body';
    const recentLink = document.querySelector('#sidebar a[href*="/pages/recently-updated"][wire\\\\:navigate]');
    const homeLink = document.querySelector('#sidebar a[href$="/wiki/"][wire\\\\:navigate], #sidebar a[href$="/wiki"][wire\\\\:navigate]');
    if (!recentLink || !homeLink) throw new Error('sidebar nav links not found');
    recentLink.click();
    setTimeout(() => homeLink.click(), 30);
  })()`);
  await cdp.waitFor(
    `document.body.innerText.includes('Workspace overview') && window.__oxOverlapMarker === 'kept-on-failed-body'`,
    'second click landed on Home before failing navigation A stream errored',
  );
  // Wait past the 250ms failure AND any potential retry round-trip!
  await new Promise((r) => setTimeout(r, 650));
  expectBrokenStream = false;
  assert.ok(brokenStreamEvents >= 1, 'simulated broken stream must actually fail in Chromium');
  assert.equal(
    await cdp.eval(`!location.pathname.includes('/pages/recently-updated') && document.body.innerText.includes('Workspace overview') && window.__oxOverlapMarker === 'kept-on-failed-body'`),
    true,
    'failed superseded navigation A must not trigger retry that replaces navigation B',
  );
  const failedBodyCount = Number(await (await fetch(`${testOrigin}/__test/recent-nav-count`)).text());
  assert.equal(
    failedBodyCount,
    1,
    `failed superseded prefetch must not trigger a fallback retry request (got ${failedBodyCount})`,
  );
  await fetch(`${testOrigin}/__test/reset-policy`, { method: 'POST' });

  // Return to Library, then also test overlapping navigation when A has a mismatched policy!
  await cdp.eval(`document.querySelector('#sidebar a[href*="/books"][wire\\\\:navigate]')?.click()`);
  await cdp.waitFor(`Boolean(document.querySelector('#lib-rows'))`, 'returned to Library for mismatched-policy overlap test');

  const delayRes = await fetch(`${testOrigin}/__test/delay-recent-mismatch`, { method: 'POST' });
  assert.equal(delayRes.status, 204, 'delay-recent-mismatch endpoint failed');
  await cdp.eval(`(() => {
    window.__oxOverlapMarker = 'kept-on-overlap';
    const recentLink = document.querySelector('#sidebar a[href*="/pages/recently-updated"][wire\\\\:navigate]');
    const homeLink = document.querySelector('#sidebar a[href$="/wiki/"][wire\\\\:navigate], #sidebar a[href$="/wiki"][wire\\\\:navigate]');
    if (!recentLink || !homeLink) throw new Error('sidebar nav links not found');
    recentLink.click();
    setTimeout(() => homeLink.click(), 30);
  })()`);
  await cdp.waitFor(
    `document.body.innerText.includes('Workspace overview') && window.__oxOverlapMarker === 'kept-on-overlap'`,
    'second click landed on Home via SPA navigate',
  );
  // Wait past the 250ms delay so the superseded link-A response definitely finishes and must NOT hijack location!
  await new Promise((r) => setTimeout(r, 380));
  assert.equal(
    await cdp.eval(`!location.pathname.includes('/pages/recently-updated') && document.body.innerText.includes('Workspace overview') && window.__oxOverlapMarker === 'kept-on-overlap'`),
    true,
    'superseded policy-mismatched navigation A must not hijack navigation B',
  );
  await fetch(`${testOrigin}/__test/reset-policy`, { method: 'POST' });

  // 10c-3. Verify cached Back navigation revalidates session/policy and forces a full reload without showing stale HTML!
  await cdp.eval(`document.querySelector('#sidebar a[href*="/books"][wire\\\\:navigate]')?.click()`);
  await cdp.waitFor(`Boolean(document.querySelector('#lib-rows'))`, 'returned to Library before cached-history flip test');
  await cdp.eval(`(() => {
    const link = document.querySelector('#lib-rows a[wire\\\\:navigate]');
    if (!link) throw new Error('library book link not found for cached-history test');
    link.click();
  })()`);
  await cdp.waitFor(`location.pathname.includes('/books/${bookSlug}')`, 'navigated Library -> Book to populate cached history');
  await cdp.eval(`(() => {
    window.__oxCachedBackMarker = 'old-account-doc';
    sessionStorage.removeItem('oxshelf:test:cached-back-swapped');
    document.addEventListener('livewire:navigating', () => {
      sessionStorage.setItem('oxshelf:test:cached-back-swapped', '1');
    }, { once: true });
  })()`);
  const flipBackRes = await fetch(`${testOrigin}/__test/flip-policy`, { method: 'POST' });
  assert.equal(flipBackRes.status, 204, 'flip-policy endpoint failed before cached back test');
  await cdp.eval(`window.history.back()`);
  await cdp.waitFor(
    `location.pathname.endsWith('/books') && window.__oxCachedBackMarker === undefined && window.Livewire && window.__oxShelfShellReady`,
    'cached history.back() after session/policy change must force full document reload',
  );
  assert.equal(
    await cdp.eval(`sessionStorage.getItem('oxshelf:test:cached-back-swapped')`),
    null,
    'cached history.back() must never render stale cached HTML before full reload',
  );
  await fetch(`${testOrigin}/__test/reset-policy`, { method: 'POST' });

  // 10c-3b. Verify cached Back navigation follows a SAME-POLICY canonical redirect instead of restoring obsolete snapshot!
  await cdp.eval(`(() => {
    const link = document.querySelector('#lib-rows a[wire\\\\:navigate]');
    if (!link) throw new Error('library book link not found for redirect-back test');
    link.click();
  })()`);
  await cdp.waitFor(`location.pathname.includes('/books/${bookSlug}')`, 'navigated Library -> Book before same-policy redirect back test');
  await cdp.eval(`(() => {
    window.__oxRedirectBackMarker = 'obsolete-slug-doc';
    sessionStorage.removeItem('oxshelf:test:redirect-back-swapped');
    document.addEventListener('livewire:navigating', () => {
      sessionStorage.setItem('oxshelf:test:redirect-back-swapped', '1');
    }, { once: true });
  })()`);
  const redirectBackRes = await fetch(`${testOrigin}/__test/redirect-books`, { method: 'POST' });
  assert.equal(redirectBackRes.status, 204, 'redirect-books endpoint failed');
  await cdp.eval(`window.history.back()`);
  await cdp.waitFor(
    `location.pathname.endsWith('/shelves') && window.__oxRedirectBackMarker === undefined && window.Livewire && window.__oxShelfShellReady`,
    'cached history.back() after same-policy canonical redirect must follow redirect via full document navigation',
  );
  assert.equal(
    await cdp.eval(`sessionStorage.getItem('oxshelf:test:redirect-back-swapped')`),
    null,
    'cached history.back() must never restore obsolete cached HTML before following canonical redirect',
  );
  await fetch(`${testOrigin}/__test/reset-policy`, { method: 'POST' });

  // 10c-4. Verify /shelves?tab=books header/title/CTA sync on load, live tab switch, and same-document history.back()!
  await cdp.send('Page.navigate', { url: `${baseUrl}/shelves?tab=books` });
  await cdp.waitFor(
    `window.Livewire && window.__oxShelfShellReady && Boolean(document.querySelector('#lib-tabs-panel-1'))`,
    '/shelves?tab=books loaded in Chromium',
  );
  const readPrimaryCta = `(() => {
    const cta = document.querySelector('.ox-top a[data-ox-new-href]');
    const quick = document.querySelector('#sidebar a[data-ox-new-href]');
    return {
      ctaHidden: Boolean(cta?.hidden),
      ctaHref: cta?.getAttribute('href') || '',
      ctaLabel: cta?.querySelector('[data-ox-new-label]')?.textContent?.trim() || '',
      quickHref: quick?.getAttribute('href') || '',
      quickLabel: quick?.getAttribute('aria-label') || '',
    };
  })()`;
  assert.equal(
    await cdp.eval(`document.querySelector('#crumb-title')?.textContent?.trim()`),
    'Books',
    '/shelves?tab=books must display Books in breadcrumb',
  );
  assert.equal(
    await cdp.eval(`document.title.startsWith('Books')`),
    true,
    '/shelves?tab=books must display Books in document.title',
  );
  assert.deepEqual(
    await cdp.eval(readPrimaryCta),
    {
      ctaHidden: false,
      ctaHref: '/wiki/create-book',
      ctaLabel: 'New book',
      quickHref: '/wiki/create-book',
      quickLabel: 'New book',
    },
    '/shelves?tab=books must show New book CTA on initial load',
  );
  await cdp.eval(`document.querySelector('#lib-tabs-tab-2')?.click()`);
  await cdp.waitFor(
    `location.pathname.endsWith('/shelves') && location.search === '' && Boolean(document.querySelector('#lib-tabs-panel-2')) && document.querySelector('#crumb-title')?.textContent?.trim() === 'Shelves'`,
    'switching to Shelves tab updated URL and breadcrumb to Shelves',
  );
  assert.equal(
    await cdp.eval(`document.title.startsWith('Shelves')`),
    true,
    'switching to Shelves tab updated document.title to Shelves',
  );
  assert.deepEqual(
    await cdp.eval(readPrimaryCta),
    {
      ctaHidden: false,
      ctaHref: '/wiki/create-shelf',
      ctaLabel: 'New shelf',
      quickHref: '/wiki/create-shelf',
      quickLabel: 'New shelf',
    },
    'switching to Shelves tab must update create CTA to New shelf',
  );
  await cdp.eval(`window.history.back()`);
  await cdp.waitFor(
    `location.search === '?tab=books' && Boolean(document.querySelector('#lib-tabs-panel-1')) && document.querySelector('#crumb-title')?.textContent?.trim() === 'Books'`,
    'same-document history.back() restored Books tab and synced breadcrumb to Books',
  );
  assert.equal(
    await cdp.eval(`document.title.startsWith('Books')`),
    true,
    'same-document history.back() synced document.title back to Books',
  );
  assert.deepEqual(
    await cdp.eval(readPrimaryCta),
    {
      ctaHidden: false,
      ctaHref: '/wiki/create-book',
      ctaLabel: 'New book',
      quickHref: '/wiki/create-book',
      quickLabel: 'New book',
    },
    'same-document history.back() must restore create CTA back to New book',
  );

  // Navigate back to Library for the single-click policy-change full-reload check.
  await cdp.eval(`document.querySelector('#sidebar a[href*="/books"][wire\\\\:navigate]')?.click()`);
  await cdp.waitFor(`Boolean(document.querySelector('#lib-rows'))`, 'returned to Library for policy flip test');

  // 10d. Verify CSP policy change on server forces a FULL document reload BEFORE swapping DOM!
  await cdp.eval(`(() => {
    window.__oxPolicyMarker = 'stale-strict-tab';
    sessionStorage.removeItem('oxshelf:test:swapped-before-reload');
    document.addEventListener('livewire:navigating', () => {
      sessionStorage.setItem('oxshelf:test:swapped-before-reload', '1');
    }, { once: true });
  })()`);
  const flipRes = await fetch(`${testOrigin}/__test/flip-policy`, { method: 'POST' });
  assert.equal(flipRes.status, 204, 'flip-policy endpoint failed');
  await cdp.eval(`(() => {
    const link = document.querySelector('#lib-rows a[wire\\\\:navigate]');
    if (!link) throw new Error('library book link not found');
    link.click();
  })()`);
  await cdp.waitFor(
    `location.pathname.includes('/books/${bookSlug}') && window.__oxPolicyMarker === undefined && window.Livewire && window.__oxShelfShellReady`,
    'policy change forced full document reload instead of SPA swap under stale CSP',
  );
  assert.equal(
    await cdp.eval(`sessionStorage.getItem('oxshelf:test:swapped-before-reload')`),
    null,
    'destination DOM must not be swapped before full reload on policy mismatch',
  );
  const resetRes = await fetch(`${testOrigin}/__test/reset-policy`, { method: 'POST' });
  assert.equal(resetRes.status, 204, 'reset-policy endpoint failed');

  // 11. Phone viewport (390x844): verify bottom drawer TOC sheet & mobile sidebar slide-over
  await cdp.send('Emulation.setDeviceMetricsOverride', {
    width: 390,
    height: 844,
    deviceScaleFactor: 2,
    mobile: true,
  });
  await cdp.send('Page.navigate', { url: `${baseUrl}/books/${bookSlug}/page/${pageSlug}` });
  await cdp.waitFor(`window.Livewire && window.__oxShelfShellReady && document.querySelector('#prose')`, 'Phone page loaded');
  await cdp.eval(`document.querySelector('button[data-ox="toc"][data-only="mobile"]').click()`);
  await cdp.waitFor(`document.querySelector('#toc-panel')?.open === true`, 'Phone TOC drawer opened');
  const phoneDrawer = await cdp.eval(`({ cls: document.querySelector('#toc-panel').className, side: document.querySelector('#toc-panel').dataset.side })`);
  assert.equal(phoneDrawer.cls, 'drawer', 'Phone TOC must be a bottom drawer');
  assert.equal(phoneDrawer.side, 'bottom', 'Phone TOC side must be bottom');
  // Switch to Backlinks tab inside drawer
  await cdp.eval(`document.querySelector('dialog#toc-panel [data-ox-toc-tab="2"]').click()`);
  await cdp.waitFor(`!document.querySelector('dialog#toc-panel [data-ox-toc-panel="2"]').hidden`, 'Backlinks tab panel visible on phone');
  assert.equal(
    await cdp.eval(`document.querySelector('dialog#toc-panel [data-ox-toc-panel="2"]').innerText.includes('Release process')`),
    true,
    'Phone backlinks tab missing Release process',
  );
  await cdp.eval(`document.querySelector('#toc-panel').close()`);

  assert.deepEqual(exceptions, [], `Uncaught exceptions: ${exceptions.join('; ')}`);
  assert.deepEqual(consoleErrors, [], `Console/CSP errors: ${consoleErrors.join('; ')}`);
  assert.deepEqual(failedRequests, [], `Failed network requests: ${failedRequests.join('; ')}`);
  console.log('Wave 1A Chromium 3-viewport (Desktop, Wide, Phone) strict-CSP suite PASSED.');
  ws.close();
}

try {
  await run();
} finally {
  chrome.kill('SIGTERM');
  await new Promise((resolve) => {
    if (chrome.exitCode !== null) return resolve();
    chrome.once('exit', resolve);
    setTimeout(() => { chrome.kill('SIGKILL'); resolve(); }, 1000);
  });
  try { rmSync(userDataDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 }); } catch (_) {}
}
