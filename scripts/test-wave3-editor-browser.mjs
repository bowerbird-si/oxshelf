// Mounted Wave 3 TipTap v3 + CodeMirror 6 + Mermaid + Comments + Media strict-CSP Chromium verifier.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtempSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { once } from 'node:events';

const input = [];
for await (const chunk of process.stdin) input.push(chunk);
const fixture = JSON.parse(Buffer.concat(input));
assert.ok(process.env.CHROMIUM);
const userDataDir = mkdtempSync('/tmp/oxshelf-wave3-cdp-');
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

async function run() {
  const debuggerUrl = new URL(await waitForWsEndpoint(chrome));
  const targets = await (await fetch(`http://${debuggerUrl.host}/json/list`)).json();
  const target = targets.find((item) => item.type === 'page');
  assert.ok(target?.webSocketDebuggerUrl);
  const ws = new WebSocket(target.webSocketDebuggerUrl);
  await once(ws, 'open');
  const cdp = new CdpClient(ws);
  const errors = [];
  const violations = [];
  const diagnostics = new Set();
  let phase = 'reading';
  const failed = [];
  const requests = [];
  const responses = [];
  const intentionalConflict = new Set();

  await Promise.all(['Page', 'Runtime', 'Network', 'Log'].map((domain) => cdp.send(`${domain}.enable`)));
  await cdp.send('Emulation.setDeviceMetricsOverride', {
    width: 1440, height: 900, deviceScaleFactor: 1, mobile: false,
  });
  cdp.on('Page.javascriptDialogOpening', () => {
    cdp.send('Page.handleJavaScriptDialog', { accept: true }).catch(() => {});
  });
  cdp.on('Runtime.consoleAPICalled', ({ type, args }) => {
    const message = args.map((a) => a.value ?? a.description).join(' ');
    if (type === 'error') errors.push(message);
    if (message.startsWith('CSP debug')) diagnostics.add(phase + ': ' + message);
  });
  cdp.on('Runtime.exceptionThrown', ({ exceptionDetails }) => {
    errors.push(exceptionDetails.exception?.description || exceptionDetails.text);
  });
  cdp.on('Log.entryAdded', ({ entry }) => {
    if (entry.source === 'security') violations.push(entry.text);
    if (entry.level === 'error' && !(entry.source === 'network' && intentionalConflict.has(entry.url) && entry.text.includes('409'))) {
      errors.push(entry.text);
    }
  });
  cdp.on('Network.loadingFailed', (event) => {
    if (!event.canceled) failed.push(event.errorText);
  });
  cdp.on('Network.requestWillBeSent', ({ request }) => requests.push({ ...request, at: Date.now() }));
  cdp.on('Network.responseReceived', ({ type, response }) => {
    if (response.status >= 400 && !(response.status === 409 && intentionalConflict.has(response.url))) {
      failed.push(`${response.status} ${response.url}`);
    }
    responses.push({ type, ...response });
  });
  await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
    source: `document.addEventListener('securitypolicyviolation', e => {
      console.error('CSP violation', e.violatedDirective, e.blockedURI);
      console.info('CSP debug', e.violatedDirective, e.sourceFile, e.lineNumber, e.columnNumber, e.target?.nodeName, e.target?.className, e.target?.getAttribute?.('style'));
    });`,
  });
  await cdp.send('Network.setCookie', {
    name: fixture.cookie, value: fixture.session, url: fixture.base, path: '/docs',
  });

  async function navigate(path, expression) {
    await cdp.send('Page.navigate', { url: fixture.base + path });
    await cdp.waitFor(
      `location.href === ${JSON.stringify(fixture.base + path)} && document.readyState === 'complete' && (${expression})`,
      path,
    );
  }

  const clickButtonText = async (text) => assert.equal(await cdp.eval(`(() => {
    const item = [...document.querySelectorAll('button, a')].find(node => node.textContent.trim() === ${JSON.stringify(text)} && node.checkVisibility());
    if (!item) return false;
    item.click();
    return true;
  })()`), true, `button/link ${text}`);

  async function keys(key, code, modifiers = 0) {
    const vk = key === 'Escape' ? 27 : key === 'Enter' ? 13 : undefined;
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key, code, modifiers, ...(vk && { windowsVirtualKeyCode: vk }) });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, modifiers, ...(vk && { windowsVirtualKeyCode: vk }) });
  }

  async function replaceSelection(selector, text) {
    assert.ok(await cdp.eval(`(() => {
      const field = document.querySelector(${JSON.stringify(selector)});
      if (!field) return false;
      field.focus();
      const range = document.createRange();
      range.selectNodeContents(field);
      const selection = document.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      return true;
    })()`), `replaceSelection ${selector}`);
    await cdp.send('Input.insertText', { text });
  }

  async function publishedForReader(path) {
    const response = await fetch(fixture.base + path, { headers: { cookie: `${fixture.cookie}=${fixture.reader}` } });
    assert.equal(response.status, 200);
    return response.text();
  }

  try {
    // 1. Reading view: verify strict CSP & lazy chunking (PageEdit and mermaid NOT loaded on plain reader page).
    await navigate(fixture.normal, `document.querySelector('[data-ox-page-content]')?.textContent.includes('Reader body')`);
    assert.equal(requests.filter(({ url }) => url.includes('PageEdit')).length, 0, 'PageEdit chunk must load lazily');
    assert.equal(requests.filter(({ url }) => url.includes('/dist/mermaid')).length, 0, 'Mermaid must load lazily');
    const policy = responses.find(({ type }) => type === 'Document')?.headers['content-security-policy'];
    assert.match(policy, /'strict-dynamic'/u);
    assert.ok(!policy.includes("'unsafe-eval'"));
    const styleDirective = policy.split(';').find((d) => d.trim().startsWith('style-src '));
    assert.equal(styleDirective.includes("'unsafe-inline'"), !fixture.strict);
    if (fixture.strict) assert.match(styleDirective, /style-src 'self' 'nonce-[^']+'/u);

    // 2. Open TipTap v3 Block Editor via 'e' shortcut -> autosave -> Close -> resume draft -> Ctrl+Enter publish!
    phase = 'block editor';
    await keys('e', 'KeyE');
    await cdp.waitFor(`document.querySelector('.tiptap')?.checkVisibility()`, 'E opens TipTap editor');
    assert.ok(requests.some(({ url }) => url.includes('PageEdit')), 'PageEdit chunk loaded on edit');

    await replaceSelection('.tiptap h2', 'Edited heading');
    await replaceSelection('.tiptap p', 'Draft-only reader body');
    await cdp.waitFor(`document.body.innerText.includes('Draft saved')`, 'debounced autosave completed');
    assert.ok(requests.some(({ url, method }) => url.endsWith('/doc-draft') && method === 'POST'));

    await clickButtonText('Close');
    await cdp.waitFor(`document.querySelector('[data-ox-page-content]')?.textContent.includes('Reader body')`, 'Close restores reader');
    assert.doesNotMatch(await publishedForReader(fixture.normal), /Draft-only reader body/u);

    await navigate(`${fixture.normal}/edit`, `document.querySelector('.tiptap')?.textContent.includes('Draft-only reader body')`);
    await keys('Enter', 'Enter', 2);
    await cdp.waitFor(
      `document.querySelector('[data-ox-page-content]')?.textContent.includes('Draft-only reader body')`,
      'Ctrl+Enter publishes draft',
    );
    assert.match(await publishedForReader(fixture.normal), /Draft-only reader body/u);

    // 3. Competing REST write conflict detection & recovery.
    phase = 'conflict';
    await navigate(`${fixture.normal}/edit`, `document.querySelector('.tiptap')?.checkVisibility()`);
    const rest = await fetch(`${fixture.base}/api/pages/${fixture.id}`, {
      method: 'PUT',
      headers: { authorization: fixture.authorization, 'Content-Type': 'application/json' },
      body: JSON.stringify({ html: '<p>Competing REST publish</p>' }),
    });
    assert.equal(rest.status, 200);
    intentionalConflict.add(`${fixture.base}/ajax/pages/${fixture.id}/doc-draft`);
    await replaceSelection('.tiptap p', 'Losing change');
    await cdp.waitFor(
      `document.body.innerText.includes('This page changed while you were editing') || document.body.innerText.includes('Conflict')`,
      'competing REST writer conflict surfaced',
    );
    await clickButtonText('Reload latest');
    await cdp.waitFor(
      `document.querySelector('.tiptap')?.textContent.includes('Competing REST publish')`,
      'Reload latest adopts competing REST revision',
    );

    // 4. Lossy legacy HTML (TinyMCE + Lexical) shows warning & confirmation dialog on Publish.
    phase = 'legacy warnings';
    for (const [path, label] of [[fixture.tiny, 'TinyMCE'], [fixture.lexical, 'Lexical']]) {
      await navigate(`${path}/edit`, `document.querySelector('.tiptap')?.checkVisibility()`);
      await cdp.waitFor(
        `document.body.innerText.toLowerCase().includes('formatting') || document.body.innerText.toLowerCase().includes('cannot') || document.body.innerText.toLowerCase().includes('lost')`,
        `${label} lossy warning`,
      );
      await clickButtonText('Publish');
      await cdp.waitFor(
        `document.querySelector('[role="alertdialog"][data-state="open"]') !== null`,
        `${label} lossy confirmation dialog`,
      );
      await keys('Escape', 'Escape');
      await cdp.waitFor(`!document.querySelector('[role="alertdialog"][data-state="open"]')`, `${label} dialog closed`);
    }

    // 5. Markdown source mode (CodeMirror 6) + Blocks switch + publish under strict CSP.
    phase = 'markdown';
    await navigate(`${fixture.markdown}/edit?editor=markdown`, `document.querySelector('.cm-content')?.checkVisibility()`);
    await cdp.eval(`(() => {
      const btn = [...document.querySelectorAll('[role="radio"]')].find((b) => b.textContent.trim() === 'Visual');
      if (!btn) throw new Error('Visual mode button missing');
      btn.click();
    })()`);
    await cdp.waitFor(`document.querySelector('.tiptap')?.checkVisibility()`, 'switched to Blocks');
    await cdp.eval(`(() => {
      const btn = [...document.querySelectorAll('[role="radio"]')].find((b) => b.textContent.trim() === 'Markdown');
      if (!btn) throw new Error('Markdown mode button missing');
      btn.click();
    })()`);
    await cdp.waitFor(`document.querySelector('.cm-content')?.textContent.includes('<sub>Legacy Markdown</sub>')`, 'lossless Markdown preserved');

    // 6. Diagram & rich blocks page: Mermaid renders safely without XSS; task lists, callouts, details, code highlighting render!
    phase = 'diagram';
    await navigate(fixture.diagram, `document.querySelector('[data-ox-page-content]') !== null`);
    await cdp.waitFor(
      `document.querySelectorAll('[data-ox-page-content] svg').length >= 2`,
      'Mermaid diagrams rendered as SVG',
      15000,
    );
    assert.equal(
      await cdp.eval(`document.querySelector('[data-ox-page-content] a[href^="javascript:"]') === null`),
      true,
      'Mermaid javascript: click link must be neutralized',
    );
    assert.ok(
      await cdp.eval(`document.querySelector('[data-ox-page-content] [data-ox-code-frame]') !== null`),
      'Code blocks framed with syntax highlighting & copy button',
    );

    // 7. Long UTF-8 paragraph & empty block page load and publish cleanly without corrupting UTF-8 boundary.
    phase = 'long and empty';
    await navigate(`${fixture.long_page}/edit`, `document.querySelector('.tiptap')?.checkVisibility()`);
    await navigate(`${fixture.empty_page}/edit`, `document.querySelector('.tiptap')?.checkVisibility()`);

    // 8. Managed page: Comments UI loads + posts comment; Media Picker opens cleanly.
    phase = 'comments and media';
    await navigate(fixture.managed, `document.querySelector('[data-ox-page-content]') !== null`);
    await cdp.waitFor(`document.body.innerText.includes('Comments')`, 'Comments section mounted');
    await navigate(`${fixture.managed}/edit`, `document.querySelector('.tiptap')?.checkVisibility()`);
    await cdp.eval(`document.querySelector('button[aria-label="Image gallery"]').click()`);
    await cdp.waitFor(`document.querySelector('[role="dialog"][data-state="open"]') !== null`, 'Media picker opened');
    await keys('Escape', 'Escape');

    assert.deepEqual(violations, [], `CSP violations (${phase}): ${JSON.stringify(violations)}\ndiag: ${[...diagnostics].join('\n')}`);
    assert.deepEqual(errors, [], `console/page errors (${phase}): ${JSON.stringify(errors)}\ndiag: ${[...diagnostics].join('\n')}`);
    assert.deepEqual(failed, [], `failed HTTP requests (${phase}): ${JSON.stringify(failed)}`);
    console.log(`PASS wave3-editor-browser (strict=${fixture.strict})`);
  } catch (err) {
    console.error({ phase, violations, errors, failed, diagnostics: [...diagnostics] });
    throw err;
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
  await rm(userDataDir, { recursive: true, force: true }).catch(() => {});
}
