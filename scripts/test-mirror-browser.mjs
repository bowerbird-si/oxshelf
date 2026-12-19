// Checks mirrored Markdown in the mounted reader over Chrome DevTools Protocol.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtempSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { once } from 'node:events';

const input = [];
for await (const chunk of process.stdin) input.push(chunk);
const fixture = JSON.parse(Buffer.concat(input));
assert.ok(process.env.CHROMIUM);
const userDataDir = mkdtempSync('/tmp/oxshelf-mirror-cdp-');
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

  async waitFor(expression, label, timeoutMs = 12000) {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      const value = await this.eval(expression);
      if (value) return value;
      await new Promise((r) => setTimeout(r, 50));
    }
    throw new Error(`Timed out waiting for: ${label}`);
  }
}

async function client(target) {
  const ws = new WebSocket(target.webSocketDebuggerUrl);
  await once(ws, 'open');
  const cdp = new CdpClient(ws);
  await Promise.all(['Page', 'Runtime', 'Network'].map((domain) => cdp.send(`${domain}.enable`)));
  return cdp;
}

async function targets(origin) {
  return (await fetch(`${origin}/json/list`)).json();
}

async function openLargeTables(cdp, { page, book, marker, rows, tables }) {
  const pageUrl = fixture.base + page;
  const bookUrl = fixture.base + book;
  const timeoutMs = 60_000;

  // Record DOM availability inside Chromium, before the next CDP poll.
  await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: `
    (() => {
      const observer = new MutationObserver(() => {
        if (location.href !== ${JSON.stringify(pageUrl)}) return;
        const mounted = performance.now();
        const reader = document.querySelector('[data-ox-page-content]');
        if (!reader) return;
        const tables = reader.querySelectorAll('table');
        const rows = reader.querySelectorAll('tr').length;
        if (tables.length !== ${tables} || rows !== ${rows}) return;
        const markerCells = reader.querySelectorAll('table td');
        if (![...markerCells].some((cell) => cell.textContent.includes(${JSON.stringify(marker)}))) return;
        window.mirrorLargeRows = { rows, tables: tables.length, mounted };
        observer.disconnect();
      });
      observer.observe(document, { childList: true, subtree: true });
    })();
  ` });

  await cdp.send('Page.navigate', { url: pageUrl });
  const full = await cdp.waitFor(`(() => {
    const rendered = window.mirrorLargeRows;
    const nav = performance.getEntriesByType('navigation')[0];
    if (!rendered || !nav?.loadEventEnd) return false;
    return {
      visit: 'document',
      ttfbMs: nav.responseStart,
      responseMs: nav.responseEnd,
      domContentLoadedMs: nav.domContentLoadedEventEnd,
      loadMs: nav.loadEventEnd,
      rowsRenderedMs: rendered.mounted,
      rows: rendered.rows,
      tables: rendered.tables,
    };
  })()`, 'large mirrored page and document load', timeoutMs);
  console.log(JSON.stringify(full));
  assert.ok(Math.max(full.loadMs, full.rowsRenderedMs) <= timeoutMs);

  await cdp.send('Page.navigate', { url: bookUrl });
  const link = `[...document.links].find((link) => link.href === ${JSON.stringify(pageUrl)})`;
  await cdp.waitFor(
    `location.href === ${JSON.stringify(bookUrl)} && Boolean(${link})`,
    'large mirrored page link on the book',
    timeoutMs,
  );
  await cdp.eval(`window.mirrorClickStart = performance.now(); (${link}).click()`);
  const inertia = await cdp.waitFor(`(() => {
    const rendered = window.mirrorLargeRows;
    if (!rendered) return false;
    return {
      visit: window.mirrorClickStart === undefined ? 'document fallback' : 'inertia',
      rowsRenderedMs: rendered.mounted - (window.mirrorClickStart ?? 0),
      rows: rendered.rows,
      tables: rendered.tables,
    };
  })()`, 'large mirrored page after clicking the book link', timeoutMs);
  console.log(JSON.stringify(inertia));
  assert.ok(inertia.rowsRenderedMs <= timeoutMs);
}

async function run() {
  const endpoint = new URL(await waitForWsEndpoint(chrome));
  const origin = `http://${endpoint.host}`;
  const target = (await targets(origin)).find((item) => item.type === 'page');
  assert.ok(target);
  const cdp = await client(target);
  const errors = [];
  cdp.on('Runtime.consoleAPICalled', ({ type, args }) => {
    if (type === 'error') errors.push(args.map((arg) => arg.value ?? arg.description).join(' '));
  });
  cdp.on('Runtime.exceptionThrown', ({ exceptionDetails }) => {
    errors.push(exceptionDetails.exception?.description ?? exceptionDetails.text);
  });
  await cdp.send('Network.setCookie', {
    name: fixture.cookie, value: fixture.session, url: fixture.base, path: '/docs',
  });
  const guide = fixture.base + fixture.guide;
  const destination = fixture.base + fixture.other + '#some-heading';
  const selector = 'a[href*="/link/"][href$="#some-heading"]';
  const openGuide = async () => {
    await cdp.send('Page.navigate', { url: guide });
    await cdp.waitFor(`location.href === ${JSON.stringify(guide)} && document.querySelector('[data-mirror-source]')?.textContent.includes('guide.md')`, 'mirrored page');
  };
  const atHeading = `(() => {
    if (location.href !== ${JSON.stringify(destination)}) return false;
    const rect = document.getElementById('some-heading')?.getBoundingClientRect();
    return rect && rect.top >= 0 && rect.bottom < innerHeight;
  })()`;
  try {
    if (fixture.largeTables) {
      await openLargeTables(cdp, fixture.largeTables);
      return;
    }
    await openGuide();
    assert.equal(await cdp.eval(`document.querySelector('a[href="${fixture.base + fixture.guide}/edit"], a[href$="${fixture.guide}/edit"]') !== null`), false);
    await cdp.waitFor('document.querySelectorAll("pre code.language-mermaid").length === 7', 'seven Mermaid fences');
    for (let i = 0; i < 7; i += 1) {
      await cdp.eval(`document.querySelectorAll('pre code.language-mermaid')[${i}].scrollIntoView()`);
      await cdp.waitFor(`document.querySelectorAll('pre code.language-mermaid')[${i}].parentElement.dataset.oxDiagram === 'done'`, `Mermaid diagram ${i + 1}`, 15000);
    }
    assert.equal(await cdp.eval('document.querySelectorAll(".ox-mermaid-output svg").length'), 7);
    assert.equal(await cdp.eval('document.querySelectorAll(".ox-mermaid-error").length'), 0);
    const link = `document.querySelector(${JSON.stringify(selector)})`;
    assert.equal(await cdp.eval(`Boolean(${link}?.dataset.oxPreviewId)`), true, 'the reader handles this link through Inertia');
    await cdp.eval(`window.mirrorClickSentinel = true; ${link}.click()`);
    await cdp.waitFor(atHeading, 'ordinary click scrolls to the remote heading');
    assert.equal(await cdp.eval('window.mirrorClickSentinel'), true, 'ordinary click kept the Inertia document');

    await openGuide();
    await cdp.send('Runtime.evaluate', {
      expression: `${link}.target = "_blank"; ${link}.click()`,
      userGesture: true,
    });
    let newTab;
    const until = Date.now() + 12000;
    while (!newTab && Date.now() < until) {
      newTab = (await targets(origin)).find((item) => item.type === 'page' && item.id !== target.id);
      if (!newTab) await new Promise((resolve) => setTimeout(resolve, 50));
    }
    assert.ok(newTab, 'the link opened a new tab');
    const other = await client(newTab);
    try {
      await other.waitFor(atHeading, 'new tab scrolls to the remote heading');
    } finally {
      other.ws.close();
    }
    assert.deepEqual(errors, [], 'reader console errors');
  } catch (error) {
    console.error(await cdp.eval(`({
      url: location.href,
      heading: document.getElementById('some-heading')?.getBoundingClientRect()?.toJSON(),
      title: document.title,
      tables: document.querySelectorAll('[data-ox-page-content] table').length,
      rows: document.querySelectorAll('[data-ox-page-content] tr').length,
      scroll: scrollY,
      headings: [...document.querySelectorAll('h2')].slice(0, 5).map((heading) => heading.id),
    })`), errors);
    throw error;
  } finally {
    await cdp.send('Browser.close').catch(() => {});
    cdp.ws.close();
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
  await rm(userDataDir, { recursive: true, force: true, maxRetries: 5 });
}
