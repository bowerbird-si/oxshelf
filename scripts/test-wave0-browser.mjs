// Real headless Chromium CDP verifier for Wave 0 strict-CSP + Oxwire + wire:navigate.
// Invoked by tests/v2_wave0_wire.rs or manually:
//   TMPDIR=/tmp CHROMIUM=/path/to/chrome node scripts/test-wave0-browser.mjs <baseUrl> <cookieName> <cookieValue>
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { join } from 'node:path';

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

  await cdp.send('Page.enable');
  await cdp.send('Runtime.enable');
  await cdp.send('Network.enable');

  cdp.on('Runtime.exceptionThrown', (params) => {
    exceptions.push(params.exceptionDetails?.text || JSON.stringify(params));
  });
  cdp.on('Runtime.consoleAPICalled', (params) => {
    if (params.type === 'error') {
      consoleErrors.push(params.args.map((a) => a.value ?? a.description).join(' '));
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

  // 1. Navigate to /wiki/_v2/shell and verify strict CSP + Livewire boot + styles nonce + module run.
  await cdp.send('Page.navigate', { url: `${baseUrl}/_v2/shell` });
  await cdp.waitFor('document.readyState === "complete" && typeof window.Livewire === "object"', 'Livewire boot');
  await cdp.waitFor('document.querySelector(\'[data-ox-component="cmd-palette"]\')?.[Symbol.for("oxshelf.palette.bound")] === true', 'component JS module execution');

  const initialCheck = await cdp.eval(`(() => {
    const style = document.querySelector('style[data-livewire-style]');
    const script = document.querySelector('script[src*="/wire/livewire.csp.min.js"]');
    const bcScript = document.querySelector('script[src*="/vendor/basecoat/js/oxblade-basecoat.min.js"]');
    const preload = document.querySelector('link[rel="modulepreload"][href*="/wire/js/ox-cmd-palette.js"]');
    const cmd = document.querySelector('#ox-cmdk-dialog .command');
    return {
      title: document.querySelector('h1.ox-title')?.textContent?.trim(),
      hasStyleNonce: Boolean(style && style.nonce),
      hasScriptNonce: Boolean(script && script.nonce),
      hasBasecoatNonce: Boolean(bcScript && bcScript.nonce && bcScript.hasAttribute('data-navigate-once')),
      hasManualFilter: cmd?.dataset.filter === 'manual',
      hasPreload: Boolean(preload),
      bodyText: document.body.innerText,
      cspViolations: window.__oxCspViolations,
    };
  })()`);
  assert.equal(initialCheck.title, 'Workspace Shell');
  assert.equal(initialCheck.hasStyleNonce, true, 'style[data-livewire-style] must carry nonce');
  assert.equal(initialCheck.hasScriptNonce, true, 'livewire.csp.min.js script must carry nonce');
  assert.equal(initialCheck.hasBasecoatNonce, true, 'oxblade-basecoat.min.js must carry nonce + data-navigate-once');
  assert.equal(initialCheck.hasManualFilter, true, 'command-dialog must carry data-filter="manual"');
  assert.equal(initialCheck.hasPreload, true, 'component modulepreload must be emitted');
  assert.ok(initialCheck.bodyText.includes('Engineering'), 'tree should render visible shelf');
  assert.ok(!initialCheck.bodyText.includes('Secret Runbook'), 'tree must not leak restricted book');
  assert.ok(!initialCheck.bodyText.includes('Platform Docs'), 'collapsed shelved book must not duplicate in loose_books');
  assert.deepEqual(initialCheck.cspViolations, [], 'zero CSP violations on initial load');

  // 2. Click Engineering shelf button -> live POST /wiki/wire/update expands Platform Docs.
  await cdp.eval(`document.querySelector('[data-ox-component="nav-tree"] button[data-kind="shelf"]').click()`);
  await cdp.waitFor(`document.querySelector('[data-ox-component="nav-tree"]').innerText.includes('Platform Docs')`, 'shelf expansion');
  const treeText = await cdp.eval(`document.querySelector('[data-ox-component="nav-tree"]').innerText`);
  assert.ok(!treeText.includes('Secret Runbook'), 'expanded shelf must not leak restricted book');

  // 3. Open Basecoat command-dialog via data-bc-dialog-open and type into sibling ox-cmd-palette.
  await cdp.eval(`document.querySelector('[data-bc-dialog-open="ox-cmdk-dialog"]').click()`);
  await cdp.waitFor(`document.querySelector('#ox-cmdk-dialog')?.open === true`, 'command-dialog open');
  await cdp.eval(`(() => {
    const input = document.querySelector('#ox-cmdk-dialog input[data-ox-cmdk-input="1"]');
    input.value = 'Deployment';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  await cdp.waitFor(`document.querySelector('#ox-cmdk-dialog [role="menu"]')?.innerText.includes('Deployment Guide')`, 'palette search hit');
  const stayedOpen = await cdp.eval(`document.querySelector('#ox-cmdk-dialog')?.open === true`);
  assert.equal(stayedOpen, true, 'command-dialog must stay open across Oxwire morph');

  await cdp.eval(`(() => {
    const input = document.querySelector('#ox-cmdk-dialog input[data-ox-cmdk-input="1"]');
    input.value = 'Secret';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  await cdp.waitFor(`document.querySelector('#ox-cmdk-dialog [role="menu"]')?.dataset.resultsCount === '0'`, 'palette hides restricted hit');
  await cdp.eval(`document.querySelector('#ox-cmdk-dialog').close()`);

  // 4. Click wire:navigate link to Secondary Shell and confirm zero CSP errors + live Basecoat + Oxwire after swap.
  await cdp.eval(`document.querySelector('header.ox-top a[wire\\\\:navigate]').click()`);
  await cdp.waitFor(`location.pathname.endsWith('/_v2/shell/other') && document.querySelector('h1.ox-title')?.textContent?.trim() === 'Secondary Shell'`, 'wire:navigate swap to page B');
  const postNavViolations = await cdp.eval(`window.__oxCspViolations`);
  assert.deepEqual(postNavViolations, [], 'zero CSP violations after wire:navigate');

  // Confirm Basecoat dialog trigger AND ox-nav-tree work on page B after wire:navigate swap.
  await cdp.eval(`document.querySelector('[data-bc-dialog-open="ox-cmdk-dialog"]').click()`);
  await cdp.waitFor(`document.querySelector('#ox-cmdk-dialog')?.open === true`, 'command-dialog opens after wire:navigate');
  await cdp.eval(`document.querySelector('#ox-cmdk-dialog').close()`);
  await cdp.eval(`document.querySelector('[data-ox-component="nav-tree"] button[data-kind="shelf"]').click()`);
  await cdp.waitFor(`document.querySelector('[data-ox-component="nav-tree"]').innerText.includes('Platform Docs')`, 'nav-tree interactive after wire:navigate');

  // 5. History Back restores page A with zero CSP violations and live Basecoat controls.
  await cdp.eval(`history.back()`);
  await cdp.waitFor(`location.pathname.endsWith('/_v2/shell') && document.querySelector('h1.ox-title')?.textContent?.trim() === 'Workspace Shell'`, 'history back to page A');
  await cdp.eval(`document.querySelector('[data-bc-dialog-open="ox-cmdk-dialog"]').click()`);
  await cdp.waitFor(`document.querySelector('#ox-cmdk-dialog')?.open === true`, 'command-dialog opens after history.back()');
  await cdp.eval(`document.querySelector('#ox-cmdk-dialog').close()`);
  const afterBackViolations = await cdp.eval(`window.__oxCspViolations`);
  assert.deepEqual(afterBackViolations, [], 'zero CSP violations after history.back()');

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
