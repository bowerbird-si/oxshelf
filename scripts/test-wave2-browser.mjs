// Live Chromium CDP checks for Wave 2 Knowledge Graph under the production strict CSP.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { once } from 'node:events';

const [baseUrl, cookieName, cookieValue, pagePath] = process.argv.slice(2);
assert.ok(baseUrl && cookieName && cookieValue && pagePath && process.env.CHROMIUM);
const userDataDir = mkdtempSync('/tmp/oxshelf-wave2-cdp-');
const chrome = spawn(process.env.CHROMIUM, [
  '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
  '--remote-debugging-port=0', `--user-data-dir=${userDataDir}`, 'about:blank',
], { env: { ...process.env, TMPDIR: '/tmp' }, stdio: ['ignore', 'ignore', 'pipe'] });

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
    ws.addEventListener('close', () => {
      for (const request of this.pending.values()) request.reject(new Error('Chromium CDP closed'));
      this.pending.clear();
    });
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

  const errors = [];
  const csp = [];
  const exceptions = [];
  const failed = [];
  const previews = [];
  const graphRequests = [];
  const pageHeaders = [];
  await cdp.send('Page.enable');
  await cdp.send('Runtime.enable');
  await cdp.send('Network.enable');
  await cdp.send('Log.enable');
  cdp.on('Runtime.consoleAPICalled', ({ type, args }) => {
    const message = args.map((item) => item.value ?? item.description).join(' ');
    if (type === 'error') errors.push(message);
    if (message.startsWith('WAVE2_CSP_VIOLATION:')) csp.push(message);
  });
  cdp.on('Runtime.exceptionThrown', ({ exceptionDetails }) => {
    exceptions.push(exceptionDetails?.exception?.description ?? exceptionDetails?.text);
  });
  cdp.on('Log.entryAdded', ({ entry }) => {
    if (entry.level === 'error') errors.push(entry.text);
  });
  cdp.on('Network.loadingFailed', (event) => {
    if (!event.canceled) failed.push(event.errorText);
  });
  cdp.on('Network.responseReceived', ({ type, response }) => {
    if (response.status >= 400) failed.push(`${response.status} ${response.url}`);
    if (type === 'Document') pageHeaders.push(response.headers);
    if (response.url.includes('/ajax/hover-preview/')) previews.push(response.status);
    if (response.url.includes('/ajax/graph/')) graphRequests.push(response.status);
  });
  await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
    source: `document.addEventListener('securitypolicyviolation', e => {
      console.error('WAVE2_CSP_VIOLATION:', e.violatedDirective, e.blockedURI);
    });`,
  });
  await cdp.send('Emulation.setDeviceMetricsOverride', {
    width: 1440, height: 900, deviceScaleFactor: 1, mobile: false,
  });
  await cdp.send('Network.setCookie', {
    name: cookieName, value: cookieValue, domain: new URL(baseUrl).hostname, path: '/',
    httpOnly: true, sameSite: 'Lax',
  });

  async function pointer(selector, click = false) {
    const query = JSON.stringify(selector);
    await cdp.waitFor(`document.querySelector(${query})?.getBoundingClientRect().width > 0`, selector);
    await cdp.eval(`document.querySelector(${query}).scrollIntoView({ block: 'nearest' })`);
    const point = `(() => {
      const node = document.querySelector(${query});
      if (!node) return null;
      const rect = node.getBoundingClientRect();
      const x = rect.x + rect.width / 2;
      const y = rect.y + rect.height / 2;
      return node.contains(document.elementFromPoint(x, y)) ? { x, y } : null;
    })()`;
    const { x, y } = await cdp.waitFor(point, `pointer can reach ${selector}`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
    if (click) {
      await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', button: 'left', clickCount: 1, x, y });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', button: 'left', clickCount: 1, x, y });
    }
  }

  try {
    await cdp.send('Page.navigate', { url: baseUrl + pagePath });
    await cdp.waitFor(
      `document.readyState === 'complete' && document.querySelector('[data-ox-page-content] a.ox-wikilink') !== null`,
      'Wave 2 page',
    );
    const policy = Object.entries(pageHeaders.at(-1)).find(([key]) => key.toLowerCase() === 'content-security-policy')?.[1];
    assert.match(policy, /script-src[^;]*'nonce-/);
    assert.doesNotMatch(policy.split(';').find((directive) => directive.trim().startsWith('script-src')), /unsafe-inline|unsafe-eval/);

    // 1. Hover preview over wikilink renders literal safe text and zero XSS.
    await pointer('[data-ox-page-content] a.ox-wikilink');
    await cdp.waitFor(
      `document.querySelector('[role="tooltip"]')?.textContent.includes('Browser Target')`,
      'hover preview',
    );
    assert.equal(
      await cdp.eval(`document.querySelector('[role="tooltip"]')?.textContent.includes('<img src=x onerror=window.__xss=1>')`),
      true,
      'hover preview must show escaped literal text',
    );
    assert.equal(
      await cdp.eval(`document.querySelector('[role="tooltip"] img') === null && window.__xss === undefined`),
      true,
      'hover preview must never inject raw HTML or execute XSS',
    );
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await cdp.waitFor(`!document.querySelector('[role="tooltip"]')`, 'Escape dismiss');
    await cdp.eval(`document.querySelector('[data-ox-page-content] a.ox-wikilink').focus()`);
    await cdp.waitFor(`document.querySelector('[role="tooltip"]')?.textContent.includes('Browser Target')`, 'keyboard focus preview');
    assert.ok(previews.length >= 1 && previews[0] === 200, `expected 200 preview fetch: ${JSON.stringify(previews)}`);

    // 2. Breadcrumb contains Browser Parent.
    assert.equal(
      await cdp.eval(`[...document.querySelectorAll('nav[aria-label="Breadcrumb"] a')].some(a => a.textContent.trim() === 'Browser Parent')`),
      true,
      'breadcrumb must link to Browser Parent',
    );

    // 3. Workflow status dropdown updates to Verified and persists across reload.
    await pointer('button[aria-label="Set a status"]', true);
    await cdp.waitFor(
      `[...document.querySelectorAll('[role="menuitem"]')].some((el) => el.textContent.includes('Verified'))`,
      'workflow status menu open',
    );
    await cdp.eval(`(() => {
      const item = [...document.querySelectorAll('[role="menuitem"]')].find((el) => el.textContent.includes('Verified'));
      if (!item) throw new Error('Verified menuitem missing');
      item.click();
    })()`);
    await cdp.waitFor(
      `document.querySelector('button[aria-label*="Status: Verified"]') !== null`,
      'status updated to Verified',
    );
    await cdp.send('Page.reload');
    await cdp.waitFor(
      `document.querySelector('button[aria-label*="Status: Verified"]') !== null`,
      'status persisted across reload',
    );

    // 4. Knowledge Graph page renders nodes and fetches /ajax/graph/.
    await cdp.send('Page.navigate', { url: `${baseUrl}/graph` });
    await cdp.waitFor(
      `document.readyState === 'complete' && document.querySelectorAll('svg[aria-label="Link graph"] circle').length >= 1 && document.body.innerText.includes('Browser Target')`,
      'knowledge graph rendered',
    );
    assert.ok(graphRequests.some((st) => st === 200), `expected 200 /ajax/graph/ response: ${graphRequests}`);

    // 5. Library status=verified filter isolates Browser Manual from Empty Manual.
    await cdp.send('Page.navigate', { url: `${baseUrl}/books?status=verified` });
    await cdp.waitFor(
      `document.readyState === 'complete' && document.body.innerText.includes('Browser Manual')`,
      'filtered library loaded',
    );
    assert.equal(
      await cdp.eval(`document.querySelector('table')?.innerText.includes('Empty Manual') ?? false`),
      false,
      'verified status filter must hide Empty Manual',
    );

    assert.deepEqual(csp, [], 'CSP violations');
    assert.deepEqual(errors, [], 'console errors');
    assert.deepEqual(exceptions, [], 'page exceptions');
    assert.deepEqual(failed, [], 'failed requests');
    console.log('Wave 2 Chromium passed: hover & focus preview, safe literal text, status persistence, sub-pages, graph, Library facet, clean CSP and network.');
  } catch (error) {
    console.error({ errors, csp, exceptions, failed, previews, graphRequests });
    throw error;
  } finally {
    await cdp.send('Browser.close').catch(() => {});
    ws.close();
  }
}

try {
  await run();
} finally {
  if (chrome.exitCode === null && chrome.signalCode === null) {
    const exited = once(chrome, 'exit');
    chrome.kill();
    await exited;
  }
  try {
    rmSync(userDataDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  } catch (error) {
    if (!['EBUSY', 'ENOTEMPTY'].includes(error.code)) throw error;
  }
}
