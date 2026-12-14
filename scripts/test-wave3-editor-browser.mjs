// Mounted Wave 3 editor checks against an isolated live HTTP fixture.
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
], { stdio: ['ignore', 'ignore', 'pipe'] });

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

let gracefulClose = false;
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
  const rejectedTemplates = new Set([
    `${fixture.base}/ajax/editor/templates/${fixture.rejected_id}?mode=blocks`,
    `${fixture.base}/ajax/editor/templates/${fixture.rejected_md_id}?mode=markdown`,
  ]);
  await Promise.all(['Page', 'Runtime', 'Network', 'Log'].map((domain) => cdp.send(`${domain}.enable`)));
  cdp.on('Runtime.consoleAPICalled', ({ type, args }) => {
    const message = args.map((a) => a.value ?? a.description).join(' ');
    if (type === 'error') errors.push(message);
    if (message.startsWith('CSP debug')) diagnostics.add(phase + ': ' + message);
  });
  cdp.on('Runtime.exceptionThrown', ({ exceptionDetails }) => {
    errors.push(exceptionDetails.exception?.description || exceptionDetails.text);
  });
  cdp.on('Page.javascriptDialogOpening', ({ type, message }) => {
    errors.push(`Unexpected browser dialog (${type}): ${message}`);
    void cdp.send('Page.handleJavaScriptDialog', { accept: false });
  });
  cdp.on('Log.entryAdded', ({ entry }) => {
    if (entry.source === 'security') violations.push(entry.text);
    if (entry.level === 'error' && !(entry.source === 'network'
        && ((intentionalConflict.has(entry.url) && entry.text.includes('409'))
          || (rejectedTemplates.has(entry.url) && entry.text.includes('422'))))) errors.push(entry.text);
  });
  cdp.on('Network.loadingFailed', (event) => {
    if (!event.canceled) failed.push(event.errorText);
  });
  cdp.on('Network.requestWillBeSent', ({ request }) => requests.push({ ...request, at: Date.now() }));
  cdp.on('Network.responseReceived', ({ type, response }) => {
    if (response.status >= 400 && !(response.status === 409 && intentionalConflict.has(response.url))
      && !(response.status === 422 && rejectedTemplates.has(response.url))) {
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
    await cdp.waitFor(`location.href === ${JSON.stringify(fixture.base + path)} && document.readyState === 'complete' && (${expression})`, path);
  }

  const editorAssets = () => requests.filter(({ url }) => /\/dist\/editor[^/]*\.js(?:\?|$)/u.test(url));
  const status = (text) => `document.querySelector('.ox-edit-status')?.textContent === ${JSON.stringify(text)}`;
  const visible = (selector) => `document.querySelector(${JSON.stringify(selector)})?.checkVisibility()`;
  const click = async (selector) => assert.equal(await cdp.eval(`(() => {
    const node = document.querySelector(${JSON.stringify(selector)});
    if (!node) return false;
    node.click();
    return true;
  })()`), true, selector);
  const clickText = async (text) => assert.equal(await cdp.eval(`(() => {
    const item = [...document.querySelectorAll('button')].find(node => node.textContent.trim() === ${JSON.stringify(text)} && node.checkVisibility());
    if (!item) return false;
    item.click();
    return true;
  })()`), true, text);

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
    })()`));
    await cdp.send('Input.insertText', { text });
  }

  async function publishedForReader(path) {
    const response = await fetch(fixture.base + path, { headers: { cookie: `${fixture.cookie}=${fixture.reader}` } });
    assert.equal(response.status, 200);
    return response.text();
  }

  await navigate(fixture.normal, "document.querySelector('#prose')?.textContent.includes('Reader body')");
  assert.equal(editorAssets().length, 0);
  assert.equal(requests.filter(({ url }) => url.includes('/dist/mermaid')).length, 0);
  assert.deepEqual(errors, []);
  assert.deepEqual(violations, []);
  assert.deepEqual(failed, []);
  const policy = responses.find(({ type }) => type === 'Document')?.headers['content-security-policy'];
  assert.match(policy, /'strict-dynamic'/u);
  assert.ok(!policy.includes("'unsafe-eval'"));
  const style = policy.split(';').find((directive) => directive.trim().startsWith('style-src '));
  assert.equal(style.includes("'unsafe-inline'"), !fixture.strict);
  if (fixture.strict) assert.match(style, /style-src 'self' 'nonce-[^']+'/u);

  phase = 'block editor';
  await keys('e', 'KeyE');
  await cdp.waitFor(visible('.tiptap'), 'E opens lazy editor');
  assert.equal(editorAssets().length, 1);
  assert.ok(editorAssets()[0].url.includes('/docs/dist/editor.js'));
  await replaceSelection('.tiptap h2', 'Edited heading');
  await replaceSelection('.tiptap p', 'Draft-only reader body');
  const typed = Date.now();
  await cdp.waitFor(status('Draft saved'), 'debounced autosave');
  const autosave = requests.filter(({ url, method }) => url.endsWith('/doc-draft') && method === 'POST');
  assert.equal(autosave.length, 1);
  assert.ok(autosave[0].at - typed >= 1750, 'autosave must be debounced');
  await clickText('Cancel');
  await cdp.waitFor(visible('#prose'), 'Cancel restores the reader view');
  assert.match(await cdp.eval("document.querySelector('#prose').textContent"), /Reader body/u);
  assert.doesNotMatch(await publishedForReader(fixture.normal), /Draft-only reader body/u);
  await click('a[data-ox-edit-href]');
  await cdp.waitFor("document.querySelector('.tiptap')?.textContent.includes('Draft-only reader body')", 'private draft resumes');
  await keys('Enter', 'Enter', 2);
  await cdp.waitFor(visible('#prose'), 'Ctrl+Enter publishes');
  assert.match(await cdp.eval("document.querySelector('#prose').textContent"), /Draft-only reader body/u);
  assert.equal(await cdp.eval("document.querySelector('.ox-toc a')?.textContent"), 'Edited heading');
  assert.match(await publishedForReader(fixture.normal), /Draft-only reader body/u);

  await click('a[data-ox-edit-href]');
  await cdp.waitFor(visible('.tiptap'), 'editor reopens');
  const rest = await fetch(`${fixture.base}/api/pages/${fixture.id}`, {
    method: 'PUT',
    headers: { authorization: fixture.authorization, 'Content-Type': 'application/json' },
    body: JSON.stringify({ html: '<p>Competing REST publish</p>' }),
  });
  assert.equal(rest.status, 200);
  intentionalConflict.add(`${fixture.base}/ajax/pages/${fixture.id}/doc-draft`);
  await replaceSelection('.tiptap p', 'Losing change');
  await cdp.waitFor(status('Conflict'), 'competing REST writer conflict');
  // The confirmation is expected only for this explicit recovery action.
  let confirmed = false;
  const previous = cdp.listeners.get('Page.javascriptDialogOpening');
  cdp.listeners.set('Page.javascriptDialogOpening', [({ type }) => {
    confirmed = type === 'confirm';
    void cdp.send('Page.handleJavaScriptDialog', { accept: confirmed });
  }]);
  await clickText('Discard draft');
  cdp.listeners.set('Page.javascriptDialogOpening', previous);
  assert.ok(confirmed);
  await cdp.waitFor("document.querySelector('.tiptap')?.textContent.includes('Competing REST publish')", 'discard refreshes edit state');
  await clickText('Cancel');

  phase = 'legacy dialogs';
  for (const [path, name] of [[fixture.tiny, 'TinyMCE'], [fixture.lexical, 'Lexical']]) {
    await navigate(path, "document.querySelector('#prose') !== null");
    await click('a[data-ox-edit-href]');
    await cdp.waitFor("document.querySelector('.ox-edit-alerts')?.textContent.includes('cannot be represented')", `${name} warning`);
    await clickText('Publish');
    await cdp.waitFor("document.querySelector('.ox-edit-dialog')?.open", `${name} confirmation`);
    assert.ok(
      await cdp.eval(`(() => {
        const d = document.querySelector('.ox-edit-dialog[open]');
        return d?.getAttribute('aria-label') === 'Publish with conversion losses?'
          && !d.hasAttribute('aria-labelledby')
          && !d.querySelector('#ox-editor-dialog-title');
      })()`),
      `${name} confirmation dialog uses direct aria-label without fixed ID`,
    );
    await clickText('Go back');
    await cdp.waitFor("!document.querySelector('.ox-edit-dialog')", `${name} confirmation closed`);
    await clickText('Cancel');
  }

  const markdownRoot = "document.querySelector('[data-ox-markdown]')?.shadowRoot";
  const markdownContent = `${markdownRoot}?.querySelector('.cm-content')`;
  const markdownVisible = `${markdownContent}?.checkVisibility()`;
  phase = 'markdown';
  await navigate(fixture.markdown, "document.querySelector('#prose') !== null");
  await click('a[data-ox-edit-href]');
  await cdp.waitFor(markdownVisible, 'CodeMirror source mode');
  if (fixture.strict) assert.ok(await cdp.eval(`(() => {
    const root = ${markdownRoot};
    const styles = [...root.querySelectorAll('style')];
    return root.adoptedStyleSheets.length > 0 || (styles.length > 0 && styles.every(style => !!style.nonce));
  })()`));
  await clickText('Switch to Blocks');
  await cdp.waitFor(visible('.tiptap'), 'Markdown block projection');
  await clickText('Publish');
  await cdp.waitFor("document.querySelector('.ox-edit-dialog')?.open", 'Markdown lossy conversion confirmation');
  await clickText('Go back');
  // Editing only the title in Blocks on a lossy Markdown page and switching back
  // must preserve the exact original Markdown source without overwriting the draft.
  await cdp.eval(`(() => {
    const input = document.querySelector('.ox-edit-title');
    input.value = 'Markdown Title Only';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  await clickText('Switch to Markdown');
  await cdp.waitFor(markdownVisible, 'CodeMirror source mode restored');
  assert.ok(await cdp.eval(`${markdownContent}?.textContent.includes('<sub>Legacy Markdown</sub>')`),
    'title-only block switch preserved exact lossless Markdown including <sub> tags');
  assert.equal(await cdp.eval("document.querySelector('.ox-edit-title')?.value"), 'Markdown Title Only');
  // Editing the block body on a lossy Markdown page and switching back to
  // Markdown must keep the warning banner and open confirmation on Publish in Markdown mode.
  await clickText('Switch to Blocks');
  await cdp.waitFor(visible('.tiptap'), 're-entered Blocks on lossy Markdown');
  await replaceSelection('.tiptap p', 'Edited in blocks');
  await cdp.waitFor(status('Draft saved'), 'lossy block draft saved');
  await clickText('Switch to Markdown');
  await cdp.waitFor(markdownVisible, 'switched to Markdown after lossy block edit');
  assert.ok(await cdp.eval("document.querySelector('.ox-edit-alerts')?.textContent.includes('lossy block conversion')"),
    'Markdown mode displays conversion-loss warning after block edit');
  await clickText('Publish');
  await cdp.waitFor("document.querySelector('.ox-edit-dialog')?.open", 'Markdown-mode conversion-loss confirmation dialog');
  await clickText('Go back');
  await cdp.waitFor("!document.querySelector('.ox-edit-dialog')", 'Markdown-mode confirmation closed');
  await cdp.eval(`${markdownContent}.focus()`);
  await keys('a', 'KeyA', 2);
  await cdp.send('Input.insertText', { text: '# Source edit\n\nMarkdown **body**' });
  await cdp.waitFor(status('Draft saved'), 'Markdown autosave');
  // Round 23 P2: Ctrl+Enter and Escape inside the open command palette must not
  // publish or cancel the underlying inline editor.
  const publishBeforePalette = requests.filter(({ url }) => url.endsWith('/doc-publish')).length;
  await keys('k', 'KeyK', 2);
  await cdp.waitFor("Boolean(document.querySelector('#ox-cmdk-dialog')?.open)", 'command palette opened over inline editor');
  await cdp.eval(`(() => {
    const input = document.querySelector('#ox-cmdk-dialog input');
    input.focus();
    input.value = 'zzz-no-palette-match';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  await cdp.waitFor(
    "document.querySelectorAll('#ox-cmdk-dialog [role=\"menuitem\"]').length === 0",
    'command palette filtered to zero matches before shortcut check',
  );
  await keys('Enter', 'Enter', 2);
  await new Promise((resolve) => setTimeout(resolve, 150));
  assert.equal(
    requests.filter(({ url }) => url.endsWith('/doc-publish')).length,
    publishBeforePalette,
    'Ctrl+Enter in open command palette must not publish the underlying draft',
  );
  assert.equal(await cdp.eval("Boolean(document.querySelector('.ox-edit-dialog')?.open)"), false, 'Ctrl+Enter in palette must not open publish confirmation');
  assert.equal(await cdp.eval(`Boolean(${markdownVisible})`), true, 'inline editor stays open after Ctrl+Enter in palette');
  await cdp.eval(`(() => {
    const input = document.querySelector('#ox-cmdk-dialog input');
    input.value = '';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  await cdp.waitFor(
    "document.querySelectorAll('#ox-cmdk-dialog [role=\"menuitem\"]').length > 0",
    'command palette query cleared',
  );
  await keys('Escape', 'Escape');
  await cdp.waitFor("!document.querySelector('#ox-cmdk-dialog')?.open", 'Escape closed command palette');
  assert.equal(await cdp.eval(`Boolean(${markdownVisible})`), true, 'Escape in palette must not cancel the inline editor');
  await clickText('Publish');
  await cdp.waitFor("document.querySelector('.ox-edit-dialog')?.open", 'confirmation still enforced after editing derived Markdown');
  await clickText('Publish anyway');
  await cdp.waitFor(visible('#prose'), 'Markdown publish after confirmation');
  assert.equal(await cdp.eval("document.querySelector('#prose strong')?.textContent"), 'body');
  // Round 23 P3: inline publish must refresh command-palette headings for both
  // newly added headings and heading removal without a full page reload.
  await cdp.waitFor(
    "[...document.querySelectorAll('#ox-cmdk-dialog [id^=\"ox-cmdk-heading-\"]')].some((el) => el.textContent.includes('Source edit'))",
    'command palette refreshed newly published heading',
  );
  await click('a[data-ox-edit-href]');
  await cdp.waitFor(markdownVisible, 'reopen Markdown page to remove heading');
  const mdDocUrl = requests.findLast(({ url }) => url.endsWith('/doc'))?.url || '';
  assert.ok(mdDocUrl.endsWith('/doc'), `expected captured Markdown /doc URL, got ${mdDocUrl}`);
  await cdp.eval(`${markdownContent}.focus()`);
  await keys('a', 'KeyA', 2);
  await cdp.send('Input.insertText', { text: 'Markdown **body** without headings' });
  await cdp.waitFor(status('Draft saved'), 'heading-removed Markdown autosave');
  // A2-8: Ctrl+Enter inside CodeMirror Markdown mode publishes verbatim Markdown without inserting a blank line.
  await keys('Enter', 'Enter', 2);
  await cdp.waitFor(visible('#prose'), 'heading-removed Markdown published via Ctrl+Enter');
  const mdAfterCtrlEnter = await cdp.eval(`fetch(${JSON.stringify(mdDocUrl)}, { cache: 'no-store' }).then((r) => r.json())`);
  assert.equal(
    mdAfterCtrlEnter.raw_markdown,
    'Markdown **body** without headings',
    `A2-8 Ctrl+Enter in Markdown mode must publish verbatim without spurious blank lines: ${JSON.stringify(mdAfterCtrlEnter.raw_markdown)}`,
  );
  await cdp.waitFor(
    "document.querySelectorAll('#ox-cmdk-dialog [id^=\"ox-cmdk-heading-\"]').length === 0",
    'command palette cleared removed heading after inline publish',
  );
  // Round 31 P3: publish prose introducing the drawer's current ID so client-side
  // collision repair bumps the drawer prefix and preserves all four ARIA links.
  assert.equal(
    await cdp.eval("document.querySelector('dialog#toc-panel [data-ox-toc-panel=\"1\"]')?.id"),
    'ox-toc-drawer-panel-1',
    'Markdown page drawer starts with default ox-toc-drawer prefix',
  );
  await click('a[data-ox-edit-href]');
  await cdp.waitFor(markdownVisible, 'reopen Markdown page for post-publish drawer ID collision');
  await cdp.eval(`${markdownContent}.focus()`);
  await keys('a', 'KeyA', 2);
  await cdp.send('Input.insertText', { text: '<h2 id="ox-toc-drawer-panel-1">Post Publish Collision</h2>\n\nMarkdown **body**' });
  await cdp.waitFor(status('Draft saved'), 'post-publish collision Markdown autosave');
  await clickText('Publish');
  await cdp.waitFor(visible('#prose'), 'post-publish collision Markdown published');
  assert.ok(
    await cdp.eval(`(() => {
      const heading = document.querySelector('#prose h2#ox-toc-drawer-panel-1');
      const drawer = document.querySelector('dialog#toc-panel');
      const t1 = drawer?.querySelector('[data-ox-toc-tab="1"]');
      const t2 = drawer?.querySelector('[data-ox-toc-tab="2"]');
      const p1 = drawer?.querySelector('[data-ox-toc-panel="1"]');
      const p2 = drawer?.querySelector('[data-ox-toc-panel="2"]');
      return heading?.textContent === 'Post Publish Collision'
        && p1?.id === 'ox-toc-drawer-2-panel-1'
        && t1?.id === 'ox-toc-drawer-2-tab-1'
        && document.getElementById(t1.getAttribute('aria-controls')) === p1
        && document.getElementById(t2.getAttribute('aria-controls')) === p2
        && document.getElementById(p1.getAttribute('aria-labelledby')) === t1
        && document.getElementById(p2.getAttribute('aria-labelledby')) === t2;
    })()`),
    'post-publish collision repair bumped drawer IDs to ox-toc-drawer-2 and preserved ARIA links',
  );

  // Title-only Markdown edit must preserve exact CRLF line endings; and a
  // warning-free Setext Markdown draft must survive a title-only edit AND
  // direct Publish in Blocks mode without being rewritten to ATX headings.
  await navigate(fixture.setext, "document.querySelector('#prose') !== null");
  assert.ok(
    await cdp.eval("document.querySelector('.ox-meta .ox-who')?.textContent.includes('Jane Van Placeholder')"),
    'Setext page initially credits Jane Van Placeholder in the byline',
  );
  // Open Local graph before editing so we also verify open graphs refresh on rename.
  assert.equal(
    await cdp.eval("document.querySelector('[data-ox-rail-backlinks] .ox-count')?.textContent"),
    '0',
    'Setext page starts with zero resolved backlinks',
  );
  assert.equal(
    await cdp.eval("Boolean(document.querySelector('[data-ox-rail-backlinks] .ox-raillink')?.hidden)"),
    true,
    'references rail link starts hidden when backlink count is zero',
  );
  assert.equal(
    await cdp.eval("document.querySelector('dialog#toc-panel [data-ox-toc-tab=\"2\"]')?.textContent"),
    'Backlinks · 0',
    'mobile backlinks tab starts at zero',
  );
  await click('details[data-ox-graph] summary');
  await cdp.waitFor(
    "Boolean(document.querySelector('details[data-ox-graph][open] [data-ox-graph-result] a'))",
    'Local graph opened and loaded before editing',
  );
  await click('a[data-ox-edit-href]');
  await cdp.waitFor(markdownVisible, 'Setext CodeMirror mode');
  await cdp.eval(`(() => {
    const input = document.querySelector('.ox-edit-title');
    input.value = 'Setext CRLF Renamed';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  await cdp.waitFor(status('Draft saved'), 'CRLF title-only Markdown autosave');
  const crlfRes = await cdp.eval(`fetch(${JSON.stringify(`${fixture.base}/ajax/pages/${fixture.setext_id}/doc`)}, { cache: 'no-store' }).then(r => r.json())`);
  assert.ok(crlfRes.raw_markdown.includes('\r\n'), 'title-only Markdown autosave preserved CRLF line endings');
  await cdp.eval(`${markdownContent}.focus()`);
  await keys('a', 'KeyA', 2);
  await cdp.send('Input.insertText', { text: 'Setext Draft\n============\n\nDraft body' });
  await cdp.waitFor(status('Draft saved'), 'Setext draft autosave');
  await clickText('Switch to Blocks');
  await cdp.waitFor(visible('.tiptap'), 'Setext Blocks mode');
  await cdp.eval(`(() => {
    const input = document.querySelector('.ox-edit-title');
    input.value = 'Setext Direct Publish';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  await clickText('Publish');
  await cdp.waitFor(visible('#prose'), 'Setext direct publish from Blocks');
  // Round 24 P2 & Round 25 P3: renaming a page inline must refresh More actions
  // (#page-menu), the command palette, the sidebar navigation tree, and the
  // author byline without requiring a full page reload.
  assert.ok(
    await cdp.eval("(() => { const who = document.querySelector('.ox-meta .ox-who'); return Boolean(who) && who.textContent.includes('Admin') && !who.textContent.includes('Jane Van Placeholder') && who.querySelector('.avatar span')?.textContent === 'A'; })()"),
    'inline publish updated author byline from Jane Van Placeholder to Admin',
  );
  // Round 27 P3: renaming to a title matched by a pending wikilink must refresh
  // desktop rail Backlinks, mobile drawer Backlinks, and the references link.
  assert.ok(
    await cdp.eval(`(() => {
      const rail = document.querySelector('[data-ox-rail-backlinks]');
      const railRef = rail?.querySelector('.ox-raillink');
      const mobilePanel = document.querySelector('dialog#toc-panel [data-ox-toc-panel="2"]');
      return rail?.querySelector('.ox-count')?.textContent === '1'
        && Boolean(rail?.querySelector('.ox-backlinks a')?.textContent.includes('Backlink Source'))
        && railRef && !railRef.hidden
        && railRef.textContent.includes('View all references (1)')
        && (railRef.getAttribute('href') || '').endsWith(location.pathname + '/references')
        && document.querySelector('dialog#toc-panel [data-ox-toc-tab="2"]')?.textContent === 'Backlinks · 1'
        && Boolean(mobilePanel?.querySelector('.ox-backlinks a')?.textContent.includes('Backlink Source'));
    })()`),
    'inline rename refreshed desktop rail backlinks, references link, and mobile backlinks drawer',
  );
  await cdp.waitFor(
    `(() => {
      const edit = document.querySelector('#pm-0')?.getAttribute('href') || '';
      const rev = document.querySelector('#pm-4')?.getAttribute('href') || '';
      const cmdEdit = document.querySelector('#ox-cmdk-act-edit')?.getAttribute('href') || '';
      const treeLink = document.querySelector('[data-ox-component="nav-tree"] [data-active-page] a[aria-current="page"]');
      const treeHref = treeLink?.getAttribute('href') || '';
      const graphLink = [...document.querySelectorAll('details[data-ox-graph][open] [data-ox-graph-result] a')]
        .find((a) => a.dataset.oxPreviewId === ${JSON.stringify(String(fixture.setext_id))});
      const graphHref = graphLink?.getAttribute('href') || '';
      return edit.endsWith(location.pathname + '/edit')
        && rev.endsWith(location.pathname + '/revisions')
        && cmdEdit.endsWith(location.pathname + '/edit')
        && treeLink?.textContent.trim() === 'Setext Direct Publish'
        && treeHref.endsWith(location.pathname)
        && graphLink?.textContent.trim() === 'Setext Direct Publish'
        && graphHref.endsWith(location.pathname);
    })()`,
    'overflow menu, palette actions, sidebar nav tree, and open Local graph refreshed to renamed title and slug',
  );
  assert.equal(
    await cdp.eval("fetch(document.querySelector('#pm-4').href, { redirect: 'manual' }).then(r => r.status)"),
    200,
    'refreshed More actions Revisions link must return 200 after inline rename',
  );
  await click('a[data-ox-edit-href]');
  await cdp.waitFor(markdownVisible, 'reopen published Setext page in CodeMirror');
  assert.ok(await cdp.eval(`${markdownContent}?.textContent.includes('Setext Draft') && ${markdownContent}?.textContent.includes('============')`),
    'direct Blocks publish preserved Setext underline heading verbatim');
  assert.equal(await cdp.eval("document.querySelector('.ox-edit-title')?.value"), 'Setext Direct Publish');
  // Round 20 & 21: malformed reload payloads (unknown node type, cross-origin or
  // credential-bearing page_url, or non-array conversion_warnings with lossless: false)
  // must be rejected before tearing down the live editor.
  await cdp.eval(`(() => {
    const prevFetch = window.fetch;
    window.__restoreReloadFetch = () => { window.fetch = prevFetch; };
    window.__badReloadMutations = [
      (p) => ({ ...p, page_url: 'https://evil.example/books/x/page/y' }),
      (p) => ({ ...p, page_url: location.protocol + '//user:pass@' + location.host + '/docs/books/x/page/y' }),
      (p) => ({ ...p, lossless: false, conversion_warnings: null }),
      (p) => ({ ...p, doc: { type: 'doc', content: [{ type: 'unknownNode' }] } }),
    ];
    window.fetch = async (...args) => {
      const url = typeof args[0] === 'string' ? args[0] : args[0]?.url || '';
      if (url.endsWith('/doc') && (!args[1]?.method || args[1].method === 'GET') && window.__badReloadMutations.length) {
        const res = await prevFetch(...args);
        const data = await res.json();
        const mutated = window.__badReloadMutations.shift()(data);
        return new Response(JSON.stringify(mutated), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      return prevFetch(...args);
    };
  })()`);
  for (const [index, [label, expectedAlert]] of [
    ['cross-origin page_url reload', 'Invalid editor page state'],
    ['credential-bearing page_url reload', 'Invalid editor page state'],
    ['null conversion_warnings reload', 'Invalid editor page state'],
    ['unknown ProseMirror node reload', 'Unknown node type'],
  ].entries()) {
    const remaining = 3 - index;
    await clickText('Switch to Blocks');
    await cdp.waitFor(
      `window.__badReloadMutations.length === ${remaining} && document.querySelector('.ox-edit-alerts')?.textContent.includes(${JSON.stringify(expectedAlert)}) && ${markdownVisible}`,
      `${label} rejected while preserving live CodeMirror view`,
    );
    assert.ok(await cdp.eval(`${markdownContent}?.textContent.includes('Setext Draft')`),
      `${label} preserved live CodeMirror document content`);
  }
  await cdp.eval('window.__restoreReloadFetch(); delete window.__restoreReloadFetch; delete window.__badReloadMutations;');
  // Round 22 P2: switching mode when another session changed the page's editor
  // from markdown to wysiwyg must stay in Blocks (not strand the user in an
  // empty, unsavable Markdown editor).
  await clickText('Switch to Blocks');
  await cdp.waitFor(visible('.tiptap'), 'Setext switched cleanly to Blocks');
  await cdp.eval(`(() => {
    const prevFetch = window.fetch;
    window.__restoreEditorChangeFetch = () => { window.fetch = prevFetch; };
    window.__editorChangeDone = false;
    window.fetch = async (...args) => {
      const url = typeof args[0] === 'string' ? args[0] : args[0]?.url || '';
      if (url.endsWith('/doc') && (!args[1]?.method || args[1].method === 'GET') && !window.__editorChangeDone) {
        window.__editorChangeDone = true;
        const res = await prevFetch(...args);
        const data = await res.json();
        return new Response(JSON.stringify({
          ...data,
          editor: 'wysiwyg',
          raw_markdown: null,
          published_markdown: null,
          draft_mode: 'blocks',
        }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      return prevFetch(...args);
    };
  })()`);
  await clickText('Switch to Markdown');
  await cdp.waitFor(
    `(() => {
      const btn = [...document.querySelectorAll('#ox-editor-topbar button')]
        .find((b) => /Switch to /.test(b.textContent));
      return window.__editorChangeDone && Boolean(btn?.hidden) && ${visible('.tiptap')} && !document.querySelector('[data-ox-markdown]');
    })()`,
    'mode switch to non-markdown page kept Blocks editor active and hid mode toggle',
  );
  await cdp.eval('window.__restoreEditorChangeFetch(); delete window.__restoreEditorChangeFetch; delete window.__editorChangeDone;');
  await clickText('Cancel');

  phase = 'diagram';
  await navigate(fixture.diagram, "document.querySelectorAll('#prose .ox-mermaid-output svg').length >= 2");
  assert.equal(
    await cdp.eval("document.querySelector('#prose h2#dox-diagram-1')?.textContent ?? null"),
    'Mermaid Protected Heading',
    'Mermaid cleanup must not remove a prose heading owning dox-diagram-1',
  );
  // Round 31 P3: initial server render must detect occupied ox-toc-drawer-* IDs
  // in prose and bump the drawer prefix to ox-toc-drawer-2 before any edit.
  assert.ok(
    await cdp.eval(`(() => {
      const drawer = document.querySelector('dialog#toc-panel');
      const t1 = drawer?.querySelector('[data-ox-toc-tab="1"]');
      const t2 = drawer?.querySelector('[data-ox-toc-tab="2"]');
      const p1 = drawer?.querySelector('[data-ox-toc-panel="1"]');
      const p2 = drawer?.querySelector('[data-ox-toc-panel="2"]');
      return t2?.id === 'ox-toc-drawer-2-tab-2'
        && p1?.id === 'ox-toc-drawer-2-panel-1'
        && document.getElementById(t1.getAttribute('aria-controls')) === p1
        && document.getElementById(t2.getAttribute('aria-controls')) === p2
        && document.getElementById(p1.getAttribute('aria-labelledby')) === t1
        && document.getElementById(p2.getAttribute('aria-labelledby')) === t2;
    })()`),
    'initial render repaired occupied ox-toc-drawer-* IDs to ox-toc-drawer-2 with valid ARIA links',
  );
  assert.equal(await cdp.eval(`performance.getEntriesByType('resource').filter(
    entry => /\\/dist\\/editor[^/]*\\.js(?:\\?|$)/u.test(entry.name)).length`), 0);

  assert.ok(await cdp.eval(`(() => {
    const outputs = [...document.querySelectorAll('#prose .ox-mermaid-output')];
    return outputs.length >= 2
      && outputs[0].textContent.includes('Finish')
      && outputs[1].textContent.includes('Step Done')
      && outputs.every(output =>
        !output.querySelector('script,style,foreignObject,image,img,a')
        && ![...output.querySelectorAll('*')].some(node => [...node.attributes].some(
          attr => attr.name.startsWith('on') || /javascript:|data:/i.test(attr.value))));
  })()`));
  await click('a[data-ox-edit-href]');
  await cdp.waitFor("document.querySelectorAll('.ox-edit-mermaid .ox-mermaid-output svg').length >= 2", 'Mermaid editor preview');
  // Custom node-view controls must dispatch ProseMirror transactions that persist across reload.
  await cdp.eval(`(() => {
    const mermaidInput = document.querySelector('.ox-edit-mermaid textarea');
    mermaidInput.value = 'flowchart LR\\n  X[Updated] --> Y[Persisted]';
    mermaidInput.dispatchEvent(new Event('input', { bubbles: true }));
    const taskCheck = document.querySelector('.ox-edit-task input[type="checkbox"]');
    taskCheck.checked = true;
    taskCheck.dispatchEvent(new Event('change', { bubbles: true }));
    const calloutSelect = document.querySelector('.ox-edit-callout select');
    calloutSelect.value = 'warning';
    calloutSelect.dispatchEvent(new Event('change', { bubbles: true }));
    const detailsInput = document.querySelector('.ox-edit-details input[placeholder="Details summary"]');
    detailsInput.value = 'Updated summary';
    detailsInput.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  // Selecting text in a codeBlock must keep the formatting toolbar hidden and never trigger 422 on Mod-b.
  await cdp.eval(`(() => {
    const code = document.querySelector('.tiptap pre code');
    const range = document.createRange();
    range.selectNodeContents(code);
    const sel = window.getSelection();
    sel.removeAllRanges();
    sel.addRange(range);
    document.dispatchEvent(new Event('selectionchange'));
  })()`);
  await keys('b', 'KeyB', 2);
  assert.equal(await cdp.eval("document.querySelector('.ox-edit-format')?.hidden"), true);
  await cdp.waitFor(status('Draft saved'), 'custom block controls & codeBlock autosave');
  await cdp.waitFor("document.querySelector('.ox-edit-mermaid .ox-mermaid-output svg')?.textContent.includes('Persisted')", 'updated Mermaid preview');
  // Reopen the editor to confirm every custom block control persisted in the saved draft.
  await clickText('Cancel');
  await cdp.waitFor(visible('#prose'), 'returned to reader view');
  await click('a[data-ox-edit-href]');
  await cdp.waitFor("document.querySelectorAll('.ox-edit-mermaid .ox-mermaid-output svg').length >= 2", 'reopened Mermaid editor');
  assert.equal(await cdp.eval("document.querySelector('.ox-edit-mermaid textarea')?.value.includes('Persisted')"), true);
  assert.equal(await cdp.eval("document.querySelector('.ox-edit-task input[type=\"checkbox\"]')?.checked"), true);
  assert.equal(await cdp.eval("document.querySelector('.ox-edit-callout select')?.value"), 'warning');
  assert.equal(await cdp.eval("document.querySelector('.ox-edit-details input[placeholder=\"Details summary\"]')?.value"), 'Updated summary');
  // Cutting and pasting the document must remove nodes on cut, autosave a newer
  // generation after paste, and preserve object/string/array drawing scenes
  // (including >2^53 integers like 9007199254740993), zero-ID/empty-label
  // mentions, mermaid, callout, and details.
  // First verify a title-only Blocks autosave preserves 9007199254740993 losslessly.
  await cdp.eval(`(() => {
    const input = document.querySelector('.ox-edit-title');
    input.value = 'Diagram Page Precision';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  await cdp.waitFor(status('Draft saved'), 'title-only Blocks autosave with >2^53 scene integer');
  const beforePasteText = await cdp.eval(`fetch(${JSON.stringify(`${fixture.base}/ajax/pages/${fixture.diagram_id}/doc`)}, { cache: 'no-store' }).then(r => r.text())`);
  assert.ok(beforePasteText.includes('9007199254740993'),
    `title-only Blocks autosave must preserve 9007199254740993 losslessly, got: ${beforePasteText}`);
  const beforePaste = JSON.parse(beforePasteText);
  await cdp.eval("document.querySelector('.tiptap').focus()");
  await keys('a', 'KeyA', 2);
  await cdp.eval(`(() => {
    const root = document.querySelector('.tiptap');
    const dt = new DataTransfer();
    window.__wave3Clipboard = dt;
    root.dispatchEvent(new ClipboardEvent('cut', { clipboardData: dt, bubbles: true, cancelable: true }));
  })()`);
  assert.equal(await cdp.eval(
    "document.querySelectorAll('.ox-edit-drawing, .ox-edit-mermaid, .ox-edit-callout, .ox-edit-details, .ox-edit-task, .ox-edit-token, .tiptap img, .tiptap pre').length",
  ), 0, 'cut removed all custom blocks, tokens, images, and code blocks');
  assert.equal(await cdp.eval("window.__wave3Clipboard.getData('text/html').includes('data-ox-drawing')"), true,
    'cut serialized drawing payload into clipboard HTML');
  await cdp.eval(`(() => {
    const root = document.querySelector('.tiptap');
    root.focus();
    root.dispatchEvent(new ClipboardEvent('paste', { clipboardData: window.__wave3Clipboard, bubbles: true, cancelable: true }));
    delete window.__wave3Clipboard;
  })()`);
  await cdp.waitFor("document.querySelectorAll('.ox-edit-drawing').length === 3 && document.querySelectorAll('.ox-edit-mermaid').length >= 2",
    'paste restored all three drawing nodes and mermaid blocks');
  await cdp.waitFor(status('Draft saved'), 'cut-and-paste autosave status');
  const { text: pastedText, parsed: pastedDoc } = await (async () => {
    const deadline = Date.now() + 10000;
    while (Date.now() < deadline) {
      const text = await cdp.eval(`fetch(${JSON.stringify(`${fixture.base}/ajax/pages/${fixture.diagram_id}/doc`)}, { cache: 'no-store' }).then(r => r.text())`);
      const parsed = JSON.parse(text);
      if (parsed.draft_generation > beforePaste.draft_generation) return { text, parsed };
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
    throw new Error(`Timed out waiting for draft_generation > ${beforePaste.draft_generation}`);
  })();
  assert.ok(pastedText.includes('9007199254740993'),
    `cut-and-paste autosave must preserve 9007199254740993 losslessly, got: ${pastedText}`);
  assert.deepEqual(
    pastedDoc.doc,
    beforePaste.doc,
    'cut-and-paste restored the complete document identically',
  );
  // Round 15 Finding 3: Include dialog must reject 42#2nd (digit-leading
  // section ID rejected by server) and accept 42#part:one (colon allowed by
  // server), then autosave cleanly without 422.
  await click('.ox-edit-handle');
  await clickText('Include page');
  await cdp.waitFor("Boolean(document.querySelector('.ox-edit-dialog input[aria-label=\"Include target\"]'))", 'Include dialog opened');
  await cdp.eval(`(() => {
    const field = document.querySelector('.ox-edit-dialog input[aria-label="Include target"]');
    field.value = '42#2nd';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    document.querySelector('.ox-edit-dialog button[type="submit"]').click();
  })()`);
  assert.equal(await cdp.eval("Boolean(document.querySelector('.ox-edit-dialog')?.open)"), true,
    'Include dialog must reject 42#2nd and stay open');
  await cdp.eval(`(() => {
    const field = document.querySelector('.ox-edit-dialog input[aria-label="Include target"]');
    field.value = '42#part:one';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    document.querySelector('.ox-edit-dialog button[type="submit"]').click();
  })()`);
  await cdp.waitFor("!document.querySelector('.ox-edit-dialog')?.open", 'Include dialog accepted 42#part:one and closed');
  await cdp.waitFor(status('Draft saved'), 'Include 42#part:one autosaved cleanly');
  const includeText = await cdp.eval(`fetch(${JSON.stringify(`${fixture.base}/ajax/pages/${fixture.diagram_id}/doc`)}, { cache: 'no-store' }).then(r => r.text())`);
  assert.ok(includeText.includes('{{@42#part:one}}'), 'Include target 42#part:one persisted');
  assert.ok(includeText.includes('9007199254740993'), '9007199254740993 still lossless after Include autosave');
  // Publish and confirm 9007199254740993 survives publish losslessly as well.
  await clickText('Publish');
  await cdp.waitFor(visible('#prose'), 'Diagram page published');
  // Round 28, 29, 30 & 31: author headings whose IDs occupy default drawer and
  // shell chrome IDs (ox-toc-drawer-tab-2, ox-toc-drawer-panel-2,
  // ox-toc-drawer-panel-1, ox-editor-host, toc-panel) must keep their prose
  // content visible and untouched across initial render, publish, tab
  // switching inside dialog#toc-panel, and clicking a drawer TOC link.
  assert.ok(
    await cdp.eval(`(() => {
      const tabHeading = document.querySelector('#prose h2#ox-toc-drawer-tab-2');
      const panelHeading = document.querySelector('#prose h2#ox-toc-drawer-panel-2');
      const tocHeading = document.querySelector('#prose h2#ox-toc-drawer-panel-1');
      const hostHeading = document.querySelector('#prose h2#ox-editor-host');
      const drawerHeading = document.querySelector('#prose h2#toc-panel');
      const drawer = document.querySelector('dialog#toc-panel');
      const t1 = drawer?.querySelector('[data-ox-toc-tab="1"]');
      const t2 = drawer?.querySelector('[data-ox-toc-tab="2"]');
      const p1 = drawer?.querySelector('[data-ox-toc-panel="1"]');
      const p2 = drawer?.querySelector('[data-ox-toc-panel="2"]');
      return tabHeading?.textContent === 'Author Tab Heading'
        && panelHeading?.textContent === 'Author Panel Heading'
        && !panelHeading.querySelector('.ox-backlinks, .ox-muted')
        && tocHeading?.textContent === 'Author TOC Heading'
        && !tocHeading.querySelector('.ox-toc')
        && hostHeading?.textContent === 'Author Host Heading'
        && drawerHeading?.textContent === 'Author Drawer Heading'
        && t2?.id === 'ox-toc-drawer-2-tab-2'
        && t2?.textContent === 'Backlinks · 0'
        && p2?.querySelector('.ox-muted')?.textContent === 'No pages link here yet.'
        && Boolean(p1?.querySelector('.ox-toc')?.textContent.includes('Author Tab Heading'))
        && document.getElementById(t1.getAttribute('aria-controls')) === p1
        && document.getElementById(t2.getAttribute('aria-controls')) === p2
        && document.getElementById(p1.getAttribute('aria-labelledby')) === t1
        && document.getElementById(p2.getAttribute('aria-labelledby')) === t2;
    })()`),
    'inline publish scoped TOC and backlink updates and ARIA IDs to dialog#toc-panel without colliding with prose headings',
  );
  await cdp.eval(`(() => {
    const drawer = document.querySelector('dialog#toc-panel');
    drawer.showModal();
    drawer.querySelector('[data-ox-toc-tab="2"]').click();
  })()`);
  const backlinksTabState = await cdp.eval(`(() => {
    const drawer = document.querySelector('dialog#toc-panel');
    const p1 = drawer.querySelector('[data-ox-toc-panel="1"]');
    const p2 = drawer.querySelector('[data-ox-toc-panel="2"]');
    const p2Style = getComputedStyle(p2);
    const headings = ['#ox-toc-drawer-tab-2', '#ox-toc-drawer-panel-2', '#ox-toc-drawer-panel-1', '#ox-editor-host', '#toc-panel']
      .map((id) => {
        const h = document.querySelector('#prose h2' + id);
        return [id, Boolean(h && !h.hidden && h.checkVisibility())];
      });
    return {
      open: drawer.open,
      p1Hidden: p1.hidden,
      p2Hidden: p2.hidden,
      p2Visible: p2.checkVisibility(),
      p2Padding: [p2Style.paddingTop, p2Style.paddingRight, p2Style.paddingBottom, p2Style.paddingLeft].join(' '),
      tab2Selected: drawer.querySelector('[data-ox-toc-tab="2"]')?.getAttribute('aria-selected'),
      headings: Object.fromEntries(headings),
    };
  })()`);
  assert.deepEqual(
    backlinksTabState,
    {
      open: true,
      p1Hidden: true,
      p2Hidden: false,
      p2Visible: true,
      p2Padding: '12px 16px 28px 16px',
      tab2Selected: 'true',
      headings: {
        '#ox-toc-drawer-tab-2': true,
        '#ox-toc-drawer-panel-2': true,
        '#ox-toc-drawer-panel-1': true,
        '#ox-editor-host': true,
        '#toc-panel': true,
      },
    },
    'switching to Backlinks tab in dialog#toc-panel must reveal padded drawer Backlinks panel while keeping all colliding prose headings visible',
  );
  await cdp.eval("document.querySelector('dialog#toc-panel [data-ox-toc-tab=\"1\"]').click()");
  const tocTabState = await cdp.eval(`(() => {
    const drawer = document.querySelector('dialog#toc-panel');
    const p1 = drawer.querySelector('[data-ox-toc-panel="1"]');
    const p2 = drawer.querySelector('[data-ox-toc-panel="2"]');
    const p1Style = getComputedStyle(p1);
    const headings = ['#ox-toc-drawer-tab-2', '#ox-toc-drawer-panel-2', '#ox-toc-drawer-panel-1', '#ox-editor-host', '#toc-panel']
      .map((id) => {
        const h = document.querySelector('#prose h2' + id);
        return [id, Boolean(h && !h.hidden && h.checkVisibility())];
      });
    return {
      open: drawer.open,
      p1Hidden: p1.hidden,
      p1Visible: p1.checkVisibility(),
      p1Padding: [p1Style.paddingTop, p1Style.paddingRight, p1Style.paddingBottom, p1Style.paddingLeft].join(' '),
      p2Hidden: p2.hidden,
      tab1Selected: drawer.querySelector('[data-ox-toc-tab="1"]')?.getAttribute('aria-selected'),
      headings: Object.fromEntries(headings),
    };
  })()`);
  assert.deepEqual(
    tocTabState,
    {
      open: true,
      p1Hidden: false,
      p1Visible: true,
      p1Padding: '12px 16px 28px 16px',
      p2Hidden: true,
      tab1Selected: 'true',
      headings: {
        '#ox-toc-drawer-tab-2': true,
        '#ox-toc-drawer-panel-2': true,
        '#ox-toc-drawer-panel-1': true,
        '#ox-editor-host': true,
        '#toc-panel': true,
      },
    },
    'switching back to On this page tab must reveal padded drawer TOC panel while keeping all colliding prose headings visible',
  );
  await cdp.eval("document.querySelector('dialog#toc-panel [data-ox-toc-panel=\"1\"] .ox-toc a[href=\"#toc-panel\"]').click()");
  await cdp.waitFor(
    "!document.querySelector('dialog#toc-panel')?.open",
    'clicking a drawer TOC link closes dialog#toc-panel even when prose contains h2#toc-panel',
  );
  // Round 33 P2 & P3: Mermaid cleanup must keep h2#dox-diagram-1 intact after
  // publish too, and splitting a heading with an explicit ID in the middle must
  // preserve the original anchor on one half and assign a distinct anchor to the other.
  assert.equal(
    await cdp.eval("document.querySelector('#prose h2#dox-diagram-1')?.textContent ?? null"),
    'Mermaid Protected Heading',
    'Mermaid cleanup preserved h2#dox-diagram-1 after inline publish',
  );
  await click('a[data-ox-edit-href]');
  await cdp.waitFor("document.querySelectorAll('.ox-edit-mermaid .ox-mermaid-output svg').length >= 2", 'reopen Diagram page to split anchored heading');
  await cdp.eval(`(() => {
    const heading = document.querySelector('.tiptap h2#dox-diagram-1');
    const textNode = heading?.firstChild;
    if (!textNode) throw new Error('missing h2#dox-diagram-1 text node');
    const range = document.createRange();
    range.setStart(textNode, 'Mermaid '.length);
    range.setEnd(textNode, 'Mermaid '.length);
    const sel = window.getSelection();
    sel.removeAllRanges();
    sel.addRange(range);
  })()`);
  await keys('Enter', 'Enter');
  await cdp.waitFor(
    "document.querySelectorAll('.tiptap h2').length === 7",
    'splitting anchored heading produced a second h2 in the editor',
  );
  await clickText('Publish');
  await cdp.waitFor(visible('#prose'), 'Diagram page published after splitting anchored heading');
  const splitHeadings = await cdp.eval(`(() => {
    const first = document.querySelector('#prose h2#dox-diagram-1');
    const second = [...document.querySelectorAll('#prose h2')].find((el) => el.textContent.trim() === 'Protected Heading');
    const tocLinks = [...document.querySelectorAll('aside.ox-rail [data-ox-editor-rail-toc] .ox-toc a')]
      .map((a) => [a.textContent.trim(), a.getAttribute('href')]);
    return {
      firstText: first?.textContent.trim() ?? null,
      secondId: second?.id ?? null,
      distinct: Boolean(first && second && first.id && second.id && first.id !== second.id),
      tocFirst: tocLinks.find(([t]) => t === 'Mermaid')?.[1] ?? null,
      tocSecond: tocLinks.find(([t]) => t === 'Protected Heading')?.[1] ?? null,
    };
  })()`);
  assert.equal(splitHeadings.firstText, 'Mermaid', 'first half kept original dox-diagram-1 anchor');
  assert.equal(splitHeadings.distinct, true, `split heading halves must have distinct IDs: ${JSON.stringify(splitHeadings)}`);
  assert.equal(splitHeadings.tocFirst, '#dox-diagram-1', 'first TOC link targets original anchor');
  assert.equal(splitHeadings.tocSecond, `#${splitHeadings.secondId}`, 'second TOC link targets fresh unique anchor');
  assert.notEqual(splitHeadings.tocSecond, '#dox-diagram-1', 'second TOC link must not alias first anchor');
  // Round 34 P2: pasting a copy of an anchored heading ABOVE the original must
  // preserve the bookmark ID on the surviving original, not transfer it to the copy.
  await click('a[data-ox-edit-href]');
  await cdp.waitFor("document.querySelectorAll('.ox-edit-mermaid .ox-mermaid-output svg').length >= 2", 'reopen Diagram page for paste-before-original anchor test');
  await cdp.eval(`(() => {
    const root = document.querySelector('.tiptap');
    const above = root.querySelector(':scope > p');
    const textNode = above?.firstChild;
    if (!textNode) throw new Error('missing top-level paragraph above h2#dox-diagram-1');
    root.focus();
    const range = document.createRange();
    range.setStart(textNode, 0);
    range.setEnd(textNode, 0);
    const sel = window.getSelection();
    sel.removeAllRanges();
    sel.addRange(range);
    document.dispatchEvent(new Event('selectionchange'));
  })()`);
  await new Promise((resolve) => setTimeout(resolve, 50));
  await cdp.eval(`(() => {
    const root = document.querySelector('.tiptap');
    const pasteHtml = (html) => {
      const dt = new DataTransfer();
      dt.setData('text/html', html);
      root.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
    };
    const big = 'x'.repeat(530000);
    let deep = 1;
    for (let i = 0; i < 35; i += 1) deep = [deep];
    const oversizedAttr = JSON.stringify({ kind: 'excalidraw', src: '/docs/logo.png', alt: 'Oversized Scene', scene: big, rawScene: JSON.stringify(big) });
    const deepAttr = JSON.stringify({ kind: 'excalidraw', src: '/docs/logo.png', alt: 'Deep Scene', scene: deep });
    const dupKeyRawScene = '{"k":"\\\\ud800","k":"ok"}';
    const dupKeyAttr = JSON.stringify({ kind: 'excalidraw', src: '/docs/logo.png', alt: 'DupKey Surrogate', rawScene: dupKeyRawScene });
    const esc = (s) => s.replace(/&/g, '&amp;').replace(/'/g, '&#39;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
    pasteHtml(
      '<h2 id="dox-diagram-1">Pasted Copy Above</h2>'
      + '<h2 id="2026-results">Numeric ID Heading</h2>'
      + '<table><tbody><tr><td rowspan="3">SpanA</td><td colspan="64">WideB</td><td>TailC</td></tr><tr><td>Row2D</td></tr></tbody></table>'
      + '<table><tbody><tr><td colspan="63" rowspan="2">Span63</td></tr><tr><td>RowTwoA</td><td>RowTwoB</td></tr></tbody></table>'
      + '<div data-ox-drawing=\\'' + esc(oversizedAttr) + '\\'>Oversized</div>'
      + '<div data-ox-drawing=\\'' + esc(deepAttr) + '\\'>Deep</div>'
      + '<div data-ox-drawing=\\'' + esc(dupKeyAttr) + '\\'>DupKey</div>'
      + '<p>Before <span data-ox-mention=\\'{&quot;userId&quot;:1,&quot;label&quot;:&quot;bad\\\\ud800label&quot;}\\'>@bad</span> After</p>',
    );
    pasteHtml(
      '<li data-pm-slice="1 1 [&quot;orderedList&quot;,{&quot;id&quot;:&quot;2026-slice-bad&quot;,&quot;start&quot;:-5}]"><p>Slice Item</p></li><li><p>Slice Item 2</p></li>',
    );
  })()`);
  await cdp.waitFor(
    "document.querySelectorAll('.tiptap h2').length === 9 && document.querySelector('.tiptap')?.textContent.includes('Slice Item')",
    'pasting anchored heading, invalid-ID heading, invalid table spans, bad scenes, lone-surrogate mention, and data-pm-slice list succeeded',
  );
  await cdp.waitFor(status('Draft saved'), 'sanitized complex paste autosaved cleanly');
  await clickText('Publish');
  await cdp.waitFor(visible('#prose'), 'Diagram page published after complex sanitized paste');
  const pastedAbove = await cdp.eval(`(() => {
    const headings = [...document.querySelectorAll('#prose h2')];
    const copy = headings.find((el) => el.textContent.trim().includes('Pasted Copy Above'));
    const numeric = headings.find((el) => el.textContent.trim().includes('Numeric ID Heading'));
    const orig = headings.find((el) => el.textContent.trim() === 'Mermaid');
    const ol = [...document.querySelectorAll('#prose ol')].find((el) => el.textContent.includes('Slice Item'));
    const table = [...document.querySelectorAll('#prose table')].find((el) => el.textContent.includes('SpanA'));
    const span63Table = [...document.querySelectorAll('#prose table')].find((el) => el.textContent.includes('Span63'));
    return {
      copyIndex: headings.indexOf(copy),
      origIndex: headings.indexOf(orig),
      copyId: copy?.id ?? null,
      origId: orig?.id ?? null,
      numericId: numeric?.id ?? null,
      olFound: Boolean(ol),
      olId: ol?.id ?? null,
      olStart: ol?.getAttribute('start') ?? null,
      tableText: table?.textContent ?? '',
      spanARowspan: table?.querySelector('td')?.getAttribute('rowspan') ?? null,
      wideBColspan: table?.querySelectorAll('td')[1]?.getAttribute('colspan') ?? null,
      span63Text: span63Table?.textContent ?? '',
      proseText: document.querySelector('#prose')?.textContent ?? '',
    };
  })()`);
  assert.ok(pastedAbove.copyIndex >= 0 && pastedAbove.copyIndex < pastedAbove.origIndex,
    `pasted copy must precede original heading: ${JSON.stringify(pastedAbove)}`);
  assert.equal(pastedAbove.origId, 'dox-diagram-1',
    `surviving original heading must keep dox-diagram-1 after paste-above: ${JSON.stringify(pastedAbove)}`);
  assert.ok(pastedAbove.copyId && pastedAbove.copyId !== 'dox-diagram-1',
    `pasted copy above must receive a fresh distinct ID: ${JSON.stringify(pastedAbove)}`);
  assert.ok(pastedAbove.numericId && pastedAbove.numericId !== '2026-results' && /^[A-Za-z]/.test(pastedAbove.numericId),
    `pasted invalid ID 2026-results must be discarded and replaced by a valid heading ID: ${JSON.stringify(pastedAbove)}`);
  assert.ok(pastedAbove.olFound,
    `data-pm-slice orderedList must be inserted into prose: ${JSON.stringify(pastedAbove)}`);
  assert.ok(!pastedAbove.olId || pastedAbove.olId !== '2026-slice-bad',
    `data-pm-slice orderedList invalid id must be stripped: ${JSON.stringify(pastedAbove)}`);
  assert.ok(!pastedAbove.olStart || Number(pastedAbove.olStart) >= 1,
    `data-pm-slice orderedList negative start must be reset: ${JSON.stringify(pastedAbove)}`);
  for (const cell of ['SpanA', 'WideB', 'TailC', 'Row2D']) {
    assert.ok(pastedAbove.tableText.includes(cell), `normalized table must keep cell ${cell}: ${pastedAbove.tableText}`);
  }
  assert.equal(pastedAbove.spanARowspan, '2', `rowspan="3" on 2-row table must clamp to 2: ${JSON.stringify(pastedAbove)}`);
  assert.equal(pastedAbove.wideBColspan, '62', `colspan="64" before TailC must shrink to fit: ${JSON.stringify(pastedAbove)}`);
  for (const cell of ['Span63', 'RowTwoA', 'RowTwoB']) {
    assert.ok(pastedAbove.span63Text.includes(cell),
      `63-col+2-row span fallback must preserve cell ${cell}: ${pastedAbove.span63Text}`);
  }
  assert.ok(pastedAbove.proseText.includes('Before') && pastedAbove.proseText.includes('After'),
    `paragraph around rejected lone-surrogate mention must survive: ${pastedAbove.proseText}`);
  const publishedText = await cdp.eval(`fetch(${JSON.stringify(`${fixture.base}/ajax/pages/${fixture.diagram_id}/doc`)}, { cache: 'no-store' }).then(r => r.text())`);
  assert.ok(publishedText.includes('9007199254740993'),
    `publish must preserve 9007199254740993 losslessly, got: ${publishedText}`);
  const publishedDocAfterPaste = JSON.parse(publishedText);
  const sanitizedDrawings = publishedDocAfterPaste.doc.content.filter((node) => node.type === 'drawing');
  const oversizedNode = sanitizedDrawings.find((node) => node.attrs?.alt === 'Oversized Scene');
  const deepNode = sanitizedDrawings.find((node) => node.attrs?.alt === 'Deep Scene');
  const dupKeyNode = sanitizedDrawings.find((node) => node.attrs?.alt === 'DupKey Surrogate');
  assert.ok(oversizedNode && oversizedNode.attrs.scene === undefined,
    `oversized pasted scene (>512 KiB) must be stripped: ${JSON.stringify(oversizedNode)}`);
  assert.ok(deepNode && deepNode.attrs.scene === undefined,
    `over-deep pasted scene (>32 nesting) must be stripped: ${JSON.stringify(deepNode)}`);
  assert.ok(dupKeyNode && dupKeyNode.attrs.scene === undefined,
    `duplicate-key lone-surrogate rawScene must be stripped: ${JSON.stringify(dupKeyNode)}`);
  await click('a[data-ox-edit-href]');
  await cdp.waitFor("document.querySelectorAll('.ox-edit-mermaid .ox-mermaid-output svg').length >= 2", 'reopen published Diagram page');
  // Round 40: verify guard-bomb rejection with ample room, selection survival on
  // rejected paste, plain-text paste into an existing code block, non-vacuous
  // incoming table survival, and complete original table structure equality.
  const beforeBigPaste = await cdp.eval(`(() => {
    const snap = (marker) => {
      const table = [...document.querySelectorAll('.tiptap table')].find((el) => el.textContent.includes(marker));
      return table ? table.outerHTML : null;
    };
    return {
      cells: document.querySelectorAll('.tiptap td, .tiptap th').length,
      spanA: snap('SpanA'),
      span63: snap('Span63'),
    };
  })()`);
  assert.ok(beforeBigPaste.spanA && beforeBigPaste.span63,
    `original tables must exist before budget pastes: ${JSON.stringify(beforeBigPaste)}`);
  // Select the SpanA table and paste an over-budget slice over it: the rejected
  // paste must leave both the selected content and the selection intact.
  const rejectedPasteCheck = await cdp.eval(`(async () => {
    const root = document.querySelector('.tiptap');
    const above = root.querySelector(':scope > p');
    const textNode = above.firstChild;
    const beforeText = above.textContent;
    root.focus();
    const range = document.createRange();
    range.setStart(textNode, 0);
    range.setEnd(textNode, Math.min(textNode.length, 6));
    const sel = window.getSelection();
    sel.removeAllRanges();
    sel.addRange(range);
    document.dispatchEvent(new Event('selectionchange'));
    await new Promise((r) => setTimeout(r, 50));
    const expectedSel = window.getSelection().toString();
    const beforeBlockquotes = root.querySelectorAll('blockquote').length;
    for (const html of [
      '<p>' + '{{@'.repeat(4100) + '</p>',
      '<blockquote data-pm-slice="0 0 []"><table><tbody><tr><td>' + '{{@'.repeat(4100) + '</td></tr></tbody></table></blockquote>',
    ]) {
      const dt = new DataTransfer();
      dt.setData('text/html', html);
      root.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
    }
    await new Promise((r) => setTimeout(r, 50));
    return {
      beforeText,
      afterText: above.textContent,
      expectedSel,
      afterSel: window.getSelection().toString(),
      beforeBlockquotes,
      afterBlockquotes: root.querySelectorAll('blockquote').length,
    };
  })()`);
  assert.equal(rejectedPasteCheck.afterText, rejectedPasteCheck.beforeText,
    `rejected over-budget paste must not delete selected document content: ${JSON.stringify(rejectedPasteCheck)}`);
  assert.ok(rejectedPasteCheck.expectedSel.length > 0 && rejectedPasteCheck.afterSel === rejectedPasteCheck.expectedSel,
    `rejected over-budget paste must preserve selection: ${JSON.stringify(rejectedPasteCheck)}`);
  assert.equal(rejectedPasteCheck.afterBlockquotes, rejectedPasteCheck.beforeBlockquotes,
    `rejected wrapped table must not insert an empty blockquote over selection: ${JSON.stringify(rejectedPasteCheck)}`);
  // Plain-text paste of 3,000 '[' characters at a caret inside an existing code
  // block must inherit the code-block bracket exemption.
  await cdp.eval(`(async () => {
    const root = document.querySelector('.tiptap');
    const code = [...root.querySelectorAll('pre code')].find((el) => el.textContent.includes('code_value'));
    if (!code?.firstChild) throw new Error('missing existing code block for plain-text paste');
    root.focus();
    const range = document.createRange();
    range.setStart(code.firstChild, code.firstChild.length);
    range.setEnd(code.firstChild, code.firstChild.length);
    const sel = window.getSelection();
    sel.removeAllRanges();
    sel.addRange(range);
    document.dispatchEvent(new Event('selectionchange'));
    await new Promise((r) => setTimeout(r, 50));
    const dt = new DataTransfer();
    dt.setData('text/plain', '['.repeat(3000));
    root.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
  })()`);
  await cdp.waitFor(
    "[...document.querySelectorAll('.tiptap pre code')].some((el) => el.textContent.includes('code_value') && el.textContent.includes('['.repeat(3000)))",
    'plain-text paste of 3,000 brackets inside existing code block succeeded',
  );
  await cdp.eval(`(() => {
    const root = document.querySelector('.tiptap');
    const above = root.querySelector(':scope > p');
    root.focus();
    const range = document.createRange();
    range.setStart(above.firstChild, 0);
    range.setEnd(above.firstChild, 0);
    const sel = window.getSelection();
    sel.removeAllRanges();
    sel.addRange(range);
    document.dispatchEvent(new Event('selectionchange'));
  })()`);
  await new Promise((resolve) => setTimeout(resolve, 50));
  await cdp.eval(`(() => {
    const root = document.querySelector('.tiptap');
    const pasteHtml = (html) => {
      const dt = new DataTransfer();
      dt.setData('text/html', html);
      root.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
    };
    // With ample room in the document, a 4,100-{{@ cell must be rejected by guard
    // counting while a normal control cell and a 64-col span table survive.
    pasteHtml('<table><tbody><tr><td>' + '{{@'.repeat(4100) + '</td></tr></tbody></table>');
    pasteHtml('<table><tbody><tr><td>GuardControlCell</td></tr></tbody></table>');
    pasteHtml('<table><tbody><tr><td colspan="64">FullSpan64</td></tr><tr><td>MoveSrcA</td><td>MoveSrcB</td></tr></tbody></table>');
  })()`);
  await cdp.waitFor(
    "document.querySelector('.tiptap')?.textContent.includes('FullSpan64')",
    'control cell and 64-col span table pasted while ample capacity remained',
  );
  // Moving a cell from Row 1 onto Row 0 (already spanning 64 columns) must be
  // rejected atomically, keeping both the source cells and destination colspan="64".
  const rejectedMove = await cdp.eval(`(async () => {
    const root = document.querySelector('.tiptap');
    const editor = root.editor;
    if (!editor) throw new Error('missing Tiptap editor instance on .tiptap');
    const table = [...root.querySelectorAll('table')].find((el) => el.textContent.includes('FullSpan64'));
    const dstCell = [...table.querySelectorAll('td')].find((el) => el.textContent.includes('FullSpan64'));
    const srcA = [...table.querySelectorAll('td')].find((el) => el.textContent.includes('MoveSrcA'));
    const srcB = [...table.querySelectorAll('td')].find((el) => el.textContent.includes('MoveSrcB'));
    const beforeHtml = table.outerHTML;
    root.focus({ preventScroll: true });
    const range = document.createRange();
    range.setStart(srcA.querySelector('p').firstChild, 0);
    range.setEnd(srcB.querySelector('p').firstChild, 4);
    const sel = window.getSelection();
    sel.removeAllRanges();
    sel.addRange(range);
    document.dispatchEvent(new Event('selectionchange'));
    await new Promise((r) => setTimeout(r, 50));
    table.scrollIntoView({ block: 'center', behavior: 'instant' });
    const srcRect = srcA.getBoundingClientRect();
    const dstRect = dstCell.getBoundingClientRect();
    const dropEvents = [];
    const onBeforeTx = ({ transaction, nextState }) => {
      if (!transaction.docChanged || transaction.getMeta('uiEvent') !== 'drop') return;
      let proposedRow0Cols = 0;
      transaction.doc.descendants((node) => {
        if (node.type.name === 'table' && node.textContent.includes('FullSpan64')) {
          const row0 = node.child(0);
          for (let i = 0; i < row0.childCount; i += 1) {
            proposedRow0Cols += row0.child(i).attrs.colspan ?? 1;
          }
        }
      });
      dropEvents.push({
        uiEvent: transaction.getMeta('uiEvent'),
        docChanged: transaction.docChanged,
        proposedRow0Cols,
        appliedDocChanged: !nextState.doc.eq(editor.state.doc),
      });
    };
    editor.on('beforeTransaction', onBeforeTx);
    let dragHtml = '';
    try {
      const dt = new DataTransfer();
      root.dispatchEvent(new DragEvent('dragstart', {
        bubbles: true, cancelable: true, clientX: srcRect.left + 4, clientY: srcRect.top + 4, dataTransfer: dt,
      }));
      dragHtml = dt.getData('text/html');
      dstCell.dispatchEvent(new DragEvent('drop', {
        bubbles: true, cancelable: true, clientX: dstRect.left + 4, clientY: dstRect.top + 4, dataTransfer: dt,
      }));
      await new Promise((r) => setTimeout(r, 50));
    } finally {
      editor.off('beforeTransaction', onBeforeTx);
    }
    const afterTable = [...root.querySelectorAll('table')].find((el) => el.textContent.includes('FullSpan64'));
    return {
      beforeHtml,
      afterHtml: afterTable?.outerHTML ?? null,
      dstInViewport: dstRect.top >= 0 && dstRect.bottom <= window.innerHeight,
      dragHtml,
      dropEvents,
      dstColspan: afterTable?.querySelector('td')?.getAttribute('colspan') ?? null,
      hasSources: Boolean(afterTable?.textContent.includes('MoveSrcA') && afterTable?.textContent.includes('MoveSrcB')),
    };
  })()`);
  assert.equal(rejectedMove.dstInViewport, true,
    `target table must be in viewport for drag/drop regression: ${JSON.stringify(rejectedMove)}`);
  assert.ok(rejectedMove.dragHtml.includes('MoveSrcA') && rejectedMove.dragHtml.includes('<td'),
    `dragstart must serialize table cells for move regression: ${JSON.stringify(rejectedMove)}`);
  assert.ok(
    rejectedMove.dropEvents.some((ev) => ev.docChanged && ev.uiEvent === 'drop' && ev.proposedRow0Cols > 64 && !ev.appliedDocChanged),
    `drop must dispatch a doc-changing >64-col move transaction that filterTransaction rejects: ${JSON.stringify(rejectedMove)}`,
  );
  assert.equal(rejectedMove.dstColspan, '64',
    `rejected move into 64-col row must preserve destination colspan="64": ${JSON.stringify(rejectedMove)}`);
  assert.equal(rejectedMove.hasSources, true,
    `rejected move into 64-col row must preserve source cells: ${JSON.stringify(rejectedMove)}`);
  assert.equal(rejectedMove.afterHtml, rejectedMove.beforeHtml,
    `rejected move must leave table outerHTML unchanged: ${JSON.stringify(rejectedMove)}`);
  const afterGuardCheck = await cdp.eval(`(() => {
    const text = document.querySelector('.tiptap')?.textContent ?? '';
    return {
      hasControl: text.includes('GuardControlCell'),
      hasGuardBomb: text.includes('{{@'.repeat(1000)),
    };
  })()`);
  assert.equal(afterGuardCheck.hasControl, true, `control cell must survive with ample room: ${JSON.stringify(afterGuardCheck)}`);
  assert.equal(afterGuardCheck.hasGuardBomb, false, `4,100-{{@ guard-heavy cell must be rejected even with ample room: ${JSON.stringify(afterGuardCheck)}`);
  await cdp.eval(`(() => {
    const root = document.querySelector('.tiptap');
    const row = '<tr>' + '<td>c</td>'.repeat(50) + '</tr>';
    const bigTable = '<table><tbody>' + row.repeat(52) + '</tbody></table>';
    for (let n = 0; n < 2; n += 1) {
      const dt = new DataTransfer();
      dt.setData('text/html', bigTable);
      root.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
    }
  })()`);
  await cdp.waitFor(status('Draft saved'), 'two 2,600-cell tables capped to doc budget and autosaved cleanly', 20000);
  const afterBigPaste = await cdp.eval(`(() => {
    const snap = (marker) => {
      const table = [...document.querySelectorAll('.tiptap table')].find((el) => el.textContent.includes(marker));
      return table ? table.outerHTML : null;
    };
    return {
      cells: document.querySelectorAll('.tiptap td, .tiptap th').length,
      spanA: snap('SpanA'),
      span63: snap('Span63'),
    };
  })()`);
  assert.ok(afterBigPaste.cells > beforeBigPaste.cells + 500 && afterBigPaste.cells <= 4000,
    `incoming pasted cells must survive within document budget (before=${beforeBigPaste.cells}, after=${afterBigPaste.cells})`);
  assert.equal(afterBigPaste.spanA, beforeBigPaste.spanA,
    'original SpanA table outerHTML must be identical after large pastes above it');
  assert.equal(afterBigPaste.span63, beforeBigPaste.span63,
    'original Span63 table outerHTML must be identical after large pastes above it');
  await clickText('Cancel');
  await cdp.waitFor(visible('#prose'), 'closed editor after oversized multi-table autosave');
  const clearedDraft = await cdp.eval(`(async () => {
    const token = document.querySelector('meta[name="csrf-token"]')?.content || '';
    const state = await fetch(${JSON.stringify(`${fixture.base}/ajax/pages/${fixture.diagram_id}/doc`)}, { cache: 'no-store' }).then((r) => r.json());
    const res = await fetch(${JSON.stringify(`${fixture.base}/ajax/pages/${fixture.diagram_id}/doc-draft`)}, {
      method: 'DELETE',
      headers: { 'Content-Type': 'application/json', 'X-CSRF-TOKEN': token, Accept: 'application/json' },
      body: JSON.stringify({ expected_draft_generation: state.draft_generation }),
    });
    return res.status;
  })()`);
  assert.equal(clearedDraft, 200, `cleanup DELETE /doc-draft must succeed, got ${clearedDraft}`);
  await click('a[data-ox-edit-href]');
  await cdp.waitFor("document.querySelectorAll('.tiptap td, .tiptap th').length < 20 && document.querySelectorAll('.ox-edit-mermaid .ox-mermaid-output svg').length >= 2",
    'reopened Diagram page after discarding multi-table draft cleanly');
  const pastedDrawings = pastedDoc.doc.content.filter((node) => node.type === 'drawing');
  assert.equal(pastedDrawings.length, 3, 'all three drawing nodes persisted after cut-and-paste');
  assert.equal(pastedDrawings[0].attrs.scene?.elements?.[0]?.id, 'clip-1');
  assert.equal(pastedDrawings[1].attrs.scene, 'drawio-42');
  assert.deepEqual(pastedDrawings[2].attrs.scene, ['step-a']);
  const pastedBlockImg = pastedDoc.doc.content.find((node) => node.type === 'image');
  assert.deepEqual(pastedBlockImg?.attrs, { src: '/docs/logo.png', alt: 'Standalone Image', title: 'Stand' },
    'standalone block image survived cut-and-paste as top-level block image');
  const pastedCodeLangs = pastedDoc.doc.content.filter((node) => node.type === 'codeBlock').map((n) => n.attrs?.language);
  assert.deepEqual(pastedCodeLangs, ['c#', 'foo.bar'], 'c# and foo.bar codeBlock languages survived cut-and-paste');
  const mentionPara = pastedDoc.doc.content.find((node) => node.type === 'paragraph'
    && node.content?.some((child) => child.type === 'mention'));
  const pastedMention = mentionPara?.content?.find((child) => child.type === 'mention');
  assert.deepEqual(pastedMention?.attrs, { userId: 0, label: '' }, 'zero-ID empty-label mention survived cut-and-paste');
  const pastedInlineImg = mentionPara?.content?.find((child) => child.type === 'image');
  assert.deepEqual(pastedInlineImg?.attrs, { src: '/docs/logo.png', alt: '123', title: 'true' },
    'numeric/boolean-like inline image string attrs survived cut-and-paste without coercion');
  const pastedLink = mentionPara?.content?.find((child) => child.marks?.some((m) => m.type === 'link'))
    ?.marks?.find((m) => m.type === 'link');
  assert.deepEqual(pastedLink?.attrs, { href: '/books/editor-manual', title: 'false' },
    'boolean-like link title survived cut-and-paste without coercion');
  await cdp.eval(`window.wave3Navigations = 0;
    document.addEventListener('livewire:navigated', () => window.wave3Navigations++);`);
  phase = 'wire navigation';
  await click('a[wire\\:navigate][href$="/books/editor-manual"]');
  await cdp.waitFor("window.wave3Navigations === 1 && !document.querySelector('#ox-editor-host') && location.pathname.endsWith('/books/editor-manual')", 'Livewire navigation tears down');
  await cdp.send('Page.getNavigationHistory').then(({ currentIndex, entries }) =>
    cdp.send('Page.navigateToHistoryEntry', { entryId: entries[currentIndex - 1].id }));
  await cdp.waitFor(`window.wave3Navigations === 2 && ${visible('#prose')}`, 'reader view restored after Livewire back');
  assert.equal(await cdp.eval("document.querySelectorAll('.tiptap, .cm-editor, .ox-edit-dialog').length"), 0);
  const before = requests.filter(({ url }) => url.endsWith('/doc')).length;
  await keys('e', 'KeyE');
  await cdp.waitFor(visible('.tiptap'), 'E works once after returning');
  assert.equal(requests.filter(({ url }) => url.endsWith('/doc')).length, before + 1);
  // Round 16 & 17 Findings: malformed JSON, missing counters, non-safe/negative
  // counters (1e400 / -1), and incomplete 200 {} publish responses must NOT
  // mark the draft saved, clobber concurrency tokens, or clear the dirty guard.
  phase = 'invalid 200 autosave and publish acknowledgements';
  await cdp.eval(`(() => {
    const prevFetch = window.fetch;
    window.__restoreFetch = () => { window.fetch = prevFetch; };
    window.__badDraftBodies = [
      '{truncated',
      '{"draft_generation":999}',
      '{"draft_generation":1e400,"revision_count":-1}',
    ];
    const validMeta = {
      backlinks: [],
      tags: [],
      author_name: 'Admin',
      author_initials: 'A',
      author_hue: 'ox-avatar-hue-1',
      author_avatar: '',
    };
    window.__badPublishBodies = [
      '{}',
      JSON.stringify({
        html: '<p>Corrupted</p>',
        name: 'Corrupted',
        updated_relative: 'just now',
        page_url: location.pathname,
        headings: [null],
        ...validMeta,
      }),
      JSON.stringify({
        html: '<p>Corrupted</p>',
        name: 'Corrupted',
        updated_relative: 'just now',
        page_url: 'http://[::1',
        headings: [],
        ...validMeta,
      }),
      JSON.stringify({
        html: '<p>Corrupted</p>',
        name: 'Corrupted',
        updated_relative: 'just now',
        page_url: '',
        headings: [],
        ...validMeta,
      }),
      JSON.stringify({
        html: '<p>Corrupted</p>',
        name: 'Corrupted',
        updated_relative: 'just now',
        page_url: 'https://evil.example/books/x/page/y',
        headings: [],
        ...validMeta,
      }),
      JSON.stringify({
        html: '<p>Corrupted</p>',
        name: 'Corrupted',
        updated_relative: 'just now',
        page_url: location.origin + '//evil.example/books/x/page/y',
        headings: [],
        ...validMeta,
      }),
      JSON.stringify({
        html: '<p>Corrupted</p>',
        name: 'Corrupted',
        updated_relative: 'just now',
        page_url: location.protocol + '//user:pass@' + location.host + '/docs/books/x/page/y',
        headings: [],
        ...validMeta,
      }),
      JSON.stringify({
        html: '<p>Corrupted</p>',
        name: 'Corrupted',
        updated_relative: 'just now',
        page_url: location.pathname,
        headings: [],
        backlinks: [],
      }),
      JSON.stringify({
        html: '<p>Corrupted</p>',
        name: 'Corrupted',
        updated_relative: 'just now',
        page_url: location.pathname,
        headings: [],
        backlinks: [],
        author_name: 'Corrupted',
        author_initials: 'C',
        author_hue: 'ox-avatar-hue-0',
        author_avatar: 'javascript:alert(1)',
      }),
      JSON.stringify({
        html: '<p>Corrupted</p>',
        name: 'Corrupted',
        updated_relative: 'just now',
        page_url: location.pathname,
        headings: [],
        ...validMeta,
        backlinks: [{
          id: 1, kind: 'page', name: 'Evil', book_name: 'x', url: 'https://evil.example/p',
        }],
      }),
    ];
    window.fetch = (...args) => {
      const url = typeof args[0] === 'string' ? args[0] : args[0]?.url || '';
      if (url.endsWith('/doc-draft') && args[1]?.method === 'POST' && window.__badDraftBodies.length) {
        const body = window.__badDraftBodies.shift();
        return Promise.resolve(new Response(body, {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        }));
      }
      if (url.endsWith('/doc-publish') && args[1]?.method === 'POST' && window.__badPublishBodies.length) {
        const body = window.__badPublishBodies.shift();
        return Promise.resolve(new Response(body, {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        }));
      }
      return prevFetch(...args);
    };
  })()`);
  for (const [label, expectedText] of [
    ['Diagram Page Bad JSON', 'Invalid JSON response'],
    ['Diagram Page Missing Counter', 'Incomplete autosave acknowledgement'],
    ['Diagram Page NonSafe Counter', 'Incomplete autosave acknowledgement'],
  ]) {
    await cdp.eval(`(() => {
      const input = document.querySelector('.ox-edit-title');
      input.value = ${JSON.stringify(label)};
      input.dispatchEvent(new Event('input', { bubbles: true }));
    })()`);
    await cdp.waitFor(
      `document.querySelector('.ox-edit-alerts')?.textContent.includes(${JSON.stringify(expectedText)}) && !document.querySelector('.ox-edit-status')?.textContent.includes('Draft saved')`,
      `${label} rejected cleanly without Draft saved`,
    );
  }
  const readerSnapshot = await cdp.eval(`({
    prose: document.querySelector('#prose')?.innerHTML ?? null,
    title: document.querySelector('#title')?.innerHTML ?? null,
    crumb: document.querySelector('header.ox-top #crumb-title')?.innerHTML ?? null,
    author: document.querySelector('header.ox-head .ox-who')?.outerHTML ?? null,
    backlinks: [
      document.querySelector('aside.ox-rail [data-ox-rail-backlinks]')?.innerHTML ?? null,
      document.querySelector('dialog#toc-panel [data-ox-toc-tab="2"]')?.textContent ?? null,
      document.querySelector('dialog#toc-panel [data-ox-toc-panel="2"]')?.innerHTML ?? null,
    ],
    toc: [...document.querySelectorAll('aside.ox-rail [data-ox-editor-rail-toc], dialog#toc-panel [data-ox-toc-panel="1"]')].map((el) => el.innerHTML),
  })`);
  const badPublishLabels = [
    'empty 200 {} publish',
    'malformed headings publish',
    'unparseable page_url publish',
    'empty page_url publish',
    'cross-origin page_url publish',
    'double-slash pathname page_url publish',
    'credential-bearing page_url publish',
    'missing author fields publish',
    'unsafe author_avatar publish',
    'cross-origin backlink URL publish',
  ];
  for (const [index, label] of badPublishLabels.entries()) {
    const remaining = badPublishLabels.length - 1 - index;
    await clickText('Publish');
    await cdp.waitFor(
      `window.__badPublishBodies.length === ${remaining} && document.querySelector('.ox-edit-alerts')?.textContent.includes('Incomplete publish response') && Boolean(document.querySelector('.tiptap'))`,
      `${label} kept editor open with alert`,
    );
    // Assert immediately (before any further edit) that the unsaved-changes guard
    // stayed active and the reader prose, title, breadcrumb, and TOC are unchanged.
    assert.equal(await cdp.eval(`(() => {
      const ev = new Event('beforeunload', { cancelable: true });
      window.dispatchEvent(ev);
      return ev.defaultPrevented;
    })()`), true, `${label} must keep unsaved-changes beforeunload guard active`);
    const readerAfter = await cdp.eval(`({
      prose: document.querySelector('#prose')?.innerHTML ?? null,
      title: document.querySelector('#title')?.innerHTML ?? null,
      crumb: document.querySelector('header.ox-top #crumb-title')?.innerHTML ?? null,
      author: document.querySelector('header.ox-head .ox-who')?.outerHTML ?? null,
      backlinks: [
        document.querySelector('aside.ox-rail [data-ox-rail-backlinks]')?.innerHTML ?? null,
        document.querySelector('dialog#toc-panel [data-ox-toc-tab="2"]')?.textContent ?? null,
        document.querySelector('dialog#toc-panel [data-ox-toc-panel="2"]')?.innerHTML ?? null,
      ],
      toc: [...document.querySelectorAll('aside.ox-rail [data-ox-editor-rail-toc], dialog#toc-panel [data-ox-toc-panel="1"]')].map((el) => el.innerHTML),
    })`);
    assert.deepEqual(readerAfter, readerSnapshot, `${label} must not mutate reader prose, title, breadcrumb, or TOC`);
  }
  await cdp.eval(`(() => {
    window.__restoreFetch();
    delete window.__restoreFetch;
    delete window.__badDraftBodies;
    delete window.__badPublishBodies;
    const input = document.querySelector('.ox-edit-title');
    input.value = 'Diagram Page Retry Ack';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  await cdp.waitFor(status('Draft saved'), 'subsequent autosave succeeded with intact concurrency tokens');
  await clickText('Cancel');

  // Round 18 P3: publishing an untouched empty block document must stay a no-op
  // and not increment revision_count.
  phase = 'empty block document no-op publish';
  await navigate(fixture.empty_page, visible('#prose'));
  const emptyBefore = await cdp.eval(`fetch(${JSON.stringify(`${fixture.base}/ajax/pages/${fixture.empty_page_id}/doc`)}, { cache: 'no-store' }).then(r => r.json())`);
  await click('a[data-ox-edit-href]');
  await cdp.waitFor(visible('.tiptap'), 'empty page editor mounted');
  await clickText('Publish');
  await cdp.waitFor(visible('#prose'), 'empty page published');
  assert.equal(
    await cdp.eval("document.querySelector('dialog#toc-panel [data-ox-toc-panel=\"1\"] p.ox-muted')?.textContent ?? null"),
    'No headings on this page.',
    'publishing a page with no headings renders the mobile TOC empty state',
  );
  assert.equal(
    await cdp.eval("document.querySelector('dialog#toc-panel [data-ox-toc-panel=\"1\"] ul.ox-toc')"),
    null,
    'publishing a page with no headings removes any empty mobile TOC list',
  );
  assert.equal(
    await cdp.eval("Boolean(document.querySelector('[data-ox-editor-rail-toc]')?.hidden)"),
    true,
    'publishing a page with no headings hides the desktop rail TOC',
  );
  const emptyAfter = await cdp.eval(`fetch(${JSON.stringify(`${fixture.base}/ajax/pages/${fixture.empty_page_id}/doc`)}, { cache: 'no-store' }).then(r => r.json())`);
  assert.equal(emptyAfter.revision_count, emptyBefore.revision_count,
    'publishing an untouched empty block document must not increment revision_count');

  // Round 16 & 17 Findings: a >128 KiB marked paragraph with a 4-byte scalar
  // straddling byte 131,072 must (1) publish as a no-op without bumping
  // revision_count when untouched, and (2) split cleanly on a title-only save
  // preserving the bold mark and exact UTF-8 bytes.
  phase = 'long paragraph split and no-op publish';
  await navigate(fixture.long_page, visible('#prose'));
  const longBefore = await cdp.eval(`fetch(${JSON.stringify(`${fixture.base}/ajax/pages/${fixture.long_page_id}/doc`)}, { cache: 'no-store' }).then(r => r.json())`);
  await click('a[data-ox-edit-href]');
  await cdp.waitFor(visible('.tiptap'), 'long paragraph editor mounted');
  await clickText('Publish');
  await cdp.waitFor(visible('#prose'), 'untouched long paragraph published');
  const longAfterNoop = await cdp.eval(`fetch(${JSON.stringify(`${fixture.base}/ajax/pages/${fixture.long_page_id}/doc`)}, { cache: 'no-store' }).then(r => r.json())`);
  assert.equal(longAfterNoop.revision_count, longBefore.revision_count,
    'publishing an untouched >128 KiB paragraph must be a no-op and not increment revision_count');
  await click('a[data-ox-edit-href]');
  await cdp.waitFor(visible('.tiptap'), 'long paragraph editor reopened');
  await cdp.eval(`(() => {
    const input = document.querySelector('.ox-edit-title');
    input.value = 'Long Paragraph Renamed';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  await cdp.waitFor(status('Draft saved'), 'long paragraph title-only autosave succeeded without 422', 30000);
  const longSaved = await cdp.eval(`fetch(${JSON.stringify(`${fixture.base}/ajax/pages/${fixture.long_page_id}/doc`)}, { cache: 'no-store' }).then(r => r.json())`);
  const longChunks = longSaved.doc.content[0].content;
  const longJoined = longChunks.map((n) => n.text).join('');
  assert.equal(new TextEncoder().encode(longJoined).length, fixture.long_page_bytes,
    'split long UTF-8 paragraph preserved exact byte length');
  assert.equal(longChunks.length, 2, 'long paragraph serialized as 2 <=128 KiB text nodes');
  assert.ok(longChunks.every((n) => new TextEncoder().encode(n.text).length <= 128 * 1024),
    'every emitted text chunk fits within 128 KiB');
  assert.ok(longChunks.every((n) => n.marks?.length === 1 && n.marks[0].type === 'bold'),
    'bold mark preserved on every split chunk');
  assert.ok(longChunks[1].text.startsWith('😀'),
    '4-byte scalar straddling byte 131,072 stayed intact at the start of chunk 2');
  await clickText('Cancel');
  async function fill(selector, value) {
    await cdp.eval(`(() => {
      const field = document.querySelector(${JSON.stringify(selector)});
      field.value = ${JSON.stringify(value)};
      field.dispatchEvent(new Event('input', { bubbles: true }));
      field.dispatchEvent(new Event('change', { bubbles: true }));
    })()`);
  }

  async function confirmAction(action, accept = true) {
    const saved = cdp.listeners.get('Page.javascriptDialogOpening');
    let confirmed = false;
    cdp.listeners.set('Page.javascriptDialogOpening', [({ type }) => {
      confirmed = type === 'confirm';
      void cdp.send('Page.handleJavaScriptDialog', { accept: confirmed && accept });
    }]);
    try {
      await action();
      assert.ok(confirmed);
    } finally {
      cdp.listeners.set('Page.javascriptDialogOpening', saved);
    }
  }

  phase = 'unified direct edit, gallery, and attachments';
  await navigate(`${fixture.managed}/edit?editor=wysiwyg2024`, visible('.tiptap'));
  const requestStart = requests.length;
  await click('[data-ox-media-open="images"]');
  await cdp.waitFor(visible('[data-ox-field="image-upload"]'), 'images dialog visible');
  await cdp.eval(`(async () => {
    const png = await fetch(${JSON.stringify(fixture.base + '/logo.png')}).then(r => r.blob());
    const files = new DataTransfer();
    files.items.add(new File([png], 'integration.png', { type: 'image/png' }));
    const input = document.querySelector('[data-ox-field="image-upload"]');
    input.files = files.files;
    input.dispatchEvent(new Event('change', { bubbles: true }));
  })()`);
  await cdp.waitFor("document.querySelector('.ox-media-preview[alt=\"Temporary image preview\"]')?.naturalWidth > 0", 'signed image preview');
  const preview = responses.find(({ url }) => url.startsWith(`${fixture.base}/wire/preview/`));
  assert.ok(preview, 'received signed preview under the mount');
  const previewHeaders = Object.fromEntries(Object.entries(preview.headers).map(([k, v]) => [k.toLowerCase(), v]));
  assert.equal(previewHeaders['content-security-policy'], "sandbox; default-src 'none'");
  assert.equal(previewHeaders['x-content-type-options'], 'nosniff');
  assert.equal(previewHeaders['cache-control'], 'private, no-store');
  const foreignPreview = await fetch(preview.url, { headers: { cookie: `${fixture.cookie}=${fixture.reader}` } });
  assert.equal(foreignPreview.status, 403, 'preview URL cannot be used from another authenticated session');

  const mediaDialogSelector = '[data-ox-media-manager] > dialog.ox-media-dialog';
  assert.ok(requests.slice(requestStart).some(({ url, method }) => method === 'POST'
    && url.startsWith(`${fixture.base}/wire/upload?`) && new URL(url).searchParams.has('signature')), 'signed multipart request');
  const buttonBefore = await cdp.eval(`[...document.querySelectorAll(${JSON.stringify(mediaDialogSelector + ' button')})].find(x => x.textContent.trim() === 'Save image')?.outerHTML`);
  await clickText('Save image');
  try {
    await cdp.waitFor(visible('[data-ox-insert-image]'), 'gallery image persisted');
  } catch (error) {
    const info = await cdp.eval(`({dialog:document.querySelector(${JSON.stringify(mediaDialogSelector)})?.innerText,
      editing:document.querySelector('.ox-article')?.hasAttribute('data-ox-editing')})`);
    const recent = responses.slice(-10).map(({url, status}) => ({path: new URL(url).pathname, status}));
    throw new Error(`${error.message}: ${JSON.stringify({buttonBefore, info, errors, failed, recent})}`);
  }
  await click('[data-ox-insert-image]');
  await cdp.waitFor(visible('.tiptap img'), 'media inserted into the block editor');
  await click('[data-ox-media-open="attachments"]');
  await cdp.waitFor(visible('[data-ox-field="attachment-upload"]'), 'attachments tab');
  await cdp.eval(`(() => {
    const files = new DataTransfer();
    files.items.add(new File(['Reactive attachment'], 'integration.txt', { type: 'text/plain' }));
    const input = document.querySelector('[data-ox-field="attachment-upload"]');
    input.files = files.files;
    input.dispatchEvent(new Event('change', { bubbles: true }));
  })()`);
  await cdp.waitFor(`[...document.querySelectorAll(${JSON.stringify(mediaDialogSelector + ' button')})].some(b => b.textContent.trim() === 'Save attachment' && !b.disabled)`, 'attachment uploaded temporarily');
  await clickText('Save attachment');
  await cdp.waitFor(`document.querySelector('[aria-label="Attachments"] .ox-panel-list')?.textContent.includes('integration')`, 'attachment list updated');
  await confirmAction(() => click(`${mediaDialogSelector} [wire\\:click^="delete_attachment"]`));
  await cdp.waitFor(`!document.querySelector('[aria-label="Attachments"] .ox-panel-list')`, 'attachment removed without navigation');
  await click(`${mediaDialogSelector} button[aria-label="Close media manager"]`);
  await cdp.waitFor(status('Draft saved'), 'route-backed editor autosave');
  await clickText('Publish');
  await cdp.waitFor(`location.href === ${JSON.stringify(fixture.base + fixture.managed)} && ${visible('#prose img')}`, 'published route returns to reader');

  phase = 'prose headings colliding with media and comment IDs do not break dialog or labels';
  for (const headingId of [
    'ox-media-dialog', 'ox-media-title', 'ox-image-upload', 'ox-attachment-upload',
    'ox-attachment-name', 'ox-attachment-url', 'ox-media-search', 'ox-media-filter',
    'ox-image-name', 'ox-comment-body', 'discussion-heading',
  ]) {
    assert.equal(await cdp.eval(`document.getElementById(${JSON.stringify(headingId)})?.tagName`), 'H2', headingId);
  }
  assert.equal(await cdp.eval(`document.querySelector(${JSON.stringify(mediaDialogSelector)})?.getAttribute('aria-label')`), 'Media and attachments');
  assert.equal(await cdp.eval("document.querySelector('#comments')?.getAttribute('aria-label')"), 'Discussion');
  await click('a[data-ox-edit-href]');
  await cdp.waitFor(visible('.tiptap'), 'inline editor opens with colliding prose headings');
  assert.equal(await cdp.eval("document.querySelector('#ox-editor-topbar [data-ox-media-open=\"images\"]')?.checkVisibility()"), true);
  assert.equal(await cdp.eval("document.querySelector('#ox-editor-topbar [data-ox-media-open=\"attachments\"]')?.checkVisibility()"), true);
  await click('#ox-editor-topbar [data-ox-media-open="attachments"]');
  await cdp.waitFor(`${visible('[data-ox-field="attachment-upload"]')} && Boolean(document.querySelector(${JSON.stringify(mediaDialogSelector)})?.open)`, 'attachments tab opens from editor topbar despite colliding heading ID');
  for (const field of ['attachment-upload', 'attachment-name', 'attachment-url']) {
    assert.equal(await cdp.eval(`(() => {
      const input = document.querySelector(${JSON.stringify(`${mediaDialogSelector} [data-ox-field="${field}"]`)});
      const label = input?.closest('label');
      return Boolean(input && label && label.control === input);
    })()`), true, `attachment label.control for ${field}`);
  }
  await click(`${mediaDialogSelector} button[aria-label="Close media manager"]`);
  await cdp.waitFor(`!document.querySelector(${JSON.stringify(mediaDialogSelector)})?.open`, 'media dialog closes');
  const imagesBeforeInsert = await cdp.eval("document.querySelectorAll('.tiptap img').length");
  await replaceSelection('.tiptap p', 'Insert target paragraph');
  await click('#ox-editor-topbar [data-ox-media-open="images"]');
  await cdp.waitFor(`${visible('[data-ox-insert-image]')} && Boolean(document.querySelector(${JSON.stringify(mediaDialogSelector)})?.open)`, 'images tab opens from editor topbar despite colliding heading ID');
  for (const field of ['image-upload', 'media-search', 'media-filter']) {
    assert.equal(await cdp.eval(`(() => {
      const input = document.querySelector(${JSON.stringify(`${mediaDialogSelector} [data-ox-field="${field}"]`)});
      const label = input?.closest('label');
      return Boolean(input && label && label.control === input);
    })()`), true, `media label.control for ${field}`);
  }
  await click(`${mediaDialogSelector} [wire\\:click^="edit_image"]`);
  await cdp.waitFor(visible(`${mediaDialogSelector} [data-ox-field="image-name"]`), 'rename image form visible');
  assert.equal(await cdp.eval(`(() => {
    const input = document.querySelector(${JSON.stringify(`${mediaDialogSelector} [data-ox-field="image-name"]`)});
    const label = input?.closest('label');
    return Boolean(input && label && label.control === input);
  })()`), true, 'media label.control for image-name');
  await click(`${mediaDialogSelector} [wire\\:click="cancel_image_edit"]`);
  await cdp.waitFor(`!document.querySelector(${JSON.stringify(`${mediaDialogSelector} [data-ox-field="image-name"]`)})`, 'rename image form closed');
  await click('[data-ox-insert-image]');
  try {
    await cdp.waitFor(`document.querySelectorAll('.tiptap img').length === ${imagesBeforeInsert + 1} && !document.querySelector(${JSON.stringify(mediaDialogSelector)})?.open`, 'image inserts into editor despite colliding heading ID');
  } catch (error) {
    const diag = await cdp.eval(`({
      before: ${imagesBeforeInsert},
      after: document.querySelectorAll('.tiptap img').length,
      open: Boolean(document.querySelector(${JSON.stringify(mediaDialogSelector)})?.open),
      tiptap: document.querySelector('.tiptap')?.innerHTML?.slice(0, 400),
    })`);
    throw new Error(`${error.message}: ${JSON.stringify(diag)}`);
  }
  await confirmAction(() => clickText('Cancel'));
  await cdp.waitFor(visible('#prose'), 'return to prose after colliding heading media test');

  phase = 'page metadata and template insertion';
  await navigate(`${fixture.managed}/edit`, visible('.tiptap'));
  await click('.ox-edit-settings summary');
  await clickText('Add tag');
  await fill('[aria-label="Tag name"]', 'Team');
  await fill('[aria-label="Tag value"]', 'Docs');
  await fill('.ox-edit-settings label:has(input:not([type=checkbox])) input', 'Documented the browser example');
  await click('.ox-edit-settings input[type=checkbox]');
  const templatePicker = '[aria-label="Page template"]';
  const templateSearch = '[aria-label="Search templates"]';
  const selectTemplate = async (id) => {
    await cdp.waitFor(`Boolean(document.querySelector(${JSON.stringify(templatePicker + ' option[value="' + id + '"]')}))`, `template ${id} available`);
    await fill(templatePicker, String(id));
  };
  await fill(templateSearch, 'Browser template');
  await cdp.waitFor("document.querySelector('.ox-edit-template-controls output')?.textContent === '27 templates · Page 1'", 'first page of admin templates');
  await clickText('Next templates');
  await selectTemplate(fixture.template_id);
  await clickText('Insert template');
  await cdp.waitFor("document.querySelector('.tiptap')?.textContent.includes('Inserted from template')", 'published template inserted');
  await cdp.waitFor(status('Draft saved'), 'body autosaved without losing pending metadata');
  await clickText('Publish');
  await cdp.waitFor(`location.href === ${JSON.stringify(fixture.base + fixture.managed)} && document.querySelector('#prose')?.textContent.includes('Inserted from template')`, 'metadata publish');
  await navigate(`${fixture.managed}/edit`, visible('.tiptap'));
  await click('.ox-edit-settings summary');
  assert.equal(await cdp.eval(`document.querySelector('[aria-label="Tag name"]')?.value`), 'Team');
  assert.equal(await cdp.eval(`document.querySelector('[aria-label="Tag value"]')?.value`), 'Docs');
  assert.equal(await cdp.eval(`document.querySelector('.ox-edit-settings input[type=checkbox]')?.checked`), true);
  await navigate(`${fixture.managed}/revisions`, "document.querySelector('#main-content')?.textContent.includes('Documented the browser example')");
  phase = 'subpath breadcrumb siblings';
  const breadcrumb = '[option\\:dropdown-search\\:url*="entity_type=page"]';
  await click(`${breadcrumb} button`);
  await cdp.waitFor(`[...document.querySelectorAll(${JSON.stringify(breadcrumb + ' a.entity-list-item')})].some(a => a.checkVisibility() && a.textContent.includes('Breadcrumb sibling'))`, 'sibling dropdown initially populated');
  await fill(`${breadcrumb} input`, 'Breadcrumb sibling');
  const sibling = await cdp.eval(`[...document.querySelectorAll(${JSON.stringify(breadcrumb + ' a.entity-list-item')})].filter(a => a.checkVisibility()).map(a => a.href)`);
  assert.deepEqual(sibling, [fixture.base + fixture.sibling]);
  await click(`${breadcrumb} a.entity-list-item:not([hidden])`);
  await cdp.waitFor(`location.href === ${JSON.stringify(fixture.base + fixture.sibling)} && document.querySelector('#prose')?.textContent.includes('Sibling destination')`, 'follow mounted sibling link');
  await navigate(fixture.managed, visible('#prose'));

  phase = 'reactive discussion';
  await cdp.waitFor(`document.readyState === 'complete' && Boolean(document.querySelector('#comments')?.__livewire)`, 'discussion hydrated');
  assert.equal(await cdp.eval(`(() => {
    const field = document.querySelector('#comments [data-ox-field="comment-body"]');
    const label = document.querySelector('#comments [data-ox-comment-label]');
    return Boolean(field && label && label.control === field);
  })()`), true, 'comment label.control resolves to textarea despite colliding ox-comment-body heading');

  await fill('[data-ox-field="comment-body"]', 'Phase three root');
  await clickText('Save comment');
  try {
    await cdp.waitFor("document.querySelector('#comment-1')?.textContent.includes('Phase three root')", 'added root comment');
  } catch (error) {
    const info = await cdp.eval(`document.querySelector('#comments')?.innerText`);
    throw new Error(`${error.message}: ${JSON.stringify({info, errors, failed})}`);
  }

  await click('#comment-1 [wire\\:click^="reply"]');
  await cdp.waitFor("document.querySelector('[data-ox-comment-label]')?.textContent.includes('Reply to comment')", 'reply composer ready');
  await fill('[data-ox-field="comment-body"]', 'Phase three reply');
  await clickText('Save comment');
  await cdp.waitFor("[...document.querySelectorAll('#comments button')].some(b => b.textContent.trim() === 'Show replies')", 'reply expansion offered');
  await clickText('Show replies');
  await cdp.waitFor("document.querySelector('#comment-2')?.textContent.includes('Phase three reply')", 'threaded reply rendered');
  await click('#comment-2 [wire\\:click^="begin_edit"]');
  await cdp.waitFor("document.querySelector('[data-ox-comment-label]')?.textContent.includes('Edit comment')", 'edit composer ready');
  await fill('[data-ox-field="comment-body"]', '<p>Edited <strong>reply</strong></p>');
  await clickText('Save comment');
  await cdp.waitFor("document.querySelector('#comment-2 strong')?.textContent === 'reply'", 'purified HTML rendered after update');
  await confirmAction(() => click('#comment-2 [wire\\:click^="delete_comment"]'));
  await cdp.waitFor("!document.querySelector('#comment-2')", 'deleted reply');
  await clickText('Back');
  await cdp.waitFor(visible('#comment-1'), 'returned to thread listing');
  await clickText('Archive thread');
  await cdp.waitFor("!document.querySelector('#comment-1')", 'archived thread removed from active list');
  await clickText('Archived threads');
  await cdp.waitFor("document.querySelector('.ox-thread summary')?.textContent.includes('Archived thread')", 'archived thread');
  if (!await cdp.eval("document.querySelector('.ox-thread').open")) await click('.ox-thread summary');
  await clickText('Unarchive thread');
  await cdp.waitFor("!document.querySelector('#comment-1')", 'unarchived thread removed from archive list');
  await cdp.send('Network.setCookie', {
    name: fixture.cookie, value: fixture.reader, url: fixture.base, path: '/docs',
  });
  await navigate(fixture.managed, `document.querySelector('#comment-1') && !document.querySelector('[data-ox-field="comment-body"], [data-ox-media-manager]')`);
  await cdp.send('Network.setCookie', {
    name: fixture.cookie, value: fixture.session, url: fixture.base, path: '/docs',
  });

  phase = 'new draft editor and discard';
  await cdp.send('Page.navigate', { url: fixture.base + fixture.create + '?editor=markdown' });
  try {
    await cdp.waitFor(`${visible('[data-ox-markdown]')} && location.pathname.includes('/draft/')`, 'create opened Markdown draft');
  } catch (error) {
    const info = await cdp.eval(`({path:location.pathname, body:document.querySelector('main')?.innerText.slice(0,200),
      editor:document.querySelector('#ox-editor-host')?.dataset.initialMode})`);
    throw new Error(`${error.message}: ${JSON.stringify({info, errors, failed})}`);
  }
  await fill('.ox-edit-title', 'Phase 3 New Page');
  await cdp.waitFor(status('Draft saved'), 'new draft autosaved');
  await clickText('Publish');
  const published = `${fixture.book}/page/phase-3-new-page`;
  await cdp.waitFor(`location.href === ${JSON.stringify(fixture.base + published)} && ${visible('#prose')}`, 'new draft published to canonical page URL');
  await cdp.send('Page.navigate', { url: fixture.base + fixture.create });
  await cdp.waitFor(`${visible('.tiptap')} && location.pathname.includes('/draft/')`, 'create opened Blocks draft');
  await confirmAction(() => clickText('Discard draft'));
  await cdp.waitFor(`location.href === ${JSON.stringify(fixture.base + fixture.book)} && document.readyState === 'complete'`, 'unpublished draft discarded');

  phase = 'Basecoat form screens';
  for (const path of ['/settings/roles', `${fixture.managed}/permissions`, `${fixture.managed}/revisions`,
    '/settings/recycle-bin', '/my-account/profile', '/settings/customization', '/search?term=Phase']) {
    await navigate(path, "document.querySelector('link[href*=\"/dist/v2.css\"]') && document.querySelector('#main-content')");
    assert.deepEqual(await cdp.eval(`[...document.querySelectorAll('[style], [onclick]')].map(e => e.outerHTML.slice(0, 100))`), [], path);
    if (path.endsWith('/revisions')) {
      const revision = await cdp.eval(`[...document.querySelectorAll('#main-content a')].find(a => {
        const parts = a.pathname.split('/');
        return parts.at(-2) === 'revisions' && Number(parts.at(-1)) > 0;
      })?.href`);
      assert.ok(revision?.startsWith(fixture.base + fixture.managed + '/revisions/'));
      await navigate(revision.slice(fixture.base.length) + '/changes', "document.querySelector('.page-revision') && document.querySelector('link[href*=\"/dist/v2.css\"]')");
    }
  }
  phase = 'template toggle is not available to ordinary editors';
  await cdp.send('Network.setCookie', {
    name: fixture.cookie, value: fixture.editor, url: fixture.base, path: '/docs',
  });
  await navigate(`${fixture.managed}/edit`, visible('.tiptap'));
  await click('.ox-edit-settings summary');
  assert.equal(await cdp.eval(`document.querySelector('.ox-edit-settings input[type=checkbox]').checkVisibility()`), false);
  assert.equal(await cdp.eval(`document.querySelector('[aria-label="Page template"]').checkVisibility()`), true);
  await fill(templateSearch, 'Browser template');
  await cdp.waitFor("document.querySelector('.ox-edit-template-controls output')?.textContent === '26 templates · Page 1'", 'template count excludes hidden book');
  await clickText('Next templates');
  await selectTemplate(fixture.template_id);
  assert.deepEqual(await cdp.eval(`[...document.querySelectorAll(${JSON.stringify(templatePicker + ' option')})].map(node => node.textContent)`),
    ['Choose a template', 'Browser template 26']);

  phase = 'reader attachment pagination and file access';
  const useSession = (value) => cdp.send('Network.setCookie', { name: fixture.cookie, value, url: fixture.base, path: '/docs' });
  await useSession(fixture.reader);
  await navigate(fixture.reader_page, "document.querySelector('#ox-reader-attachments') && !document.querySelector('[data-ox-media-manager]')");
  const readerList = "#ox-reader-attachments .ox-panel-list";
  assert.equal(await cdp.eval(`document.querySelectorAll(${JSON.stringify(readerList + ' li')}).length`), 25);
  await click('#ox-reader-attachments [data-attachment-step="1"]');
  await cdp.waitFor(`document.querySelector(${JSON.stringify(readerList)})?.textContent.includes('Reader attachment 26.txt')`, 'read-only attachment second page');
  const pageTwoLinks = await cdp.eval(`[...document.querySelectorAll(${JSON.stringify(readerList + ' a')})].map(a => [a.textContent, a.getAttribute('href')])`);
  assert.deepEqual(pageTwoLinks, [
    ['Reader attachment 26.txt', `/docs/attachments/${fixture.reader_attachment}`],
    ['Reader http link', 'http://http.example.test/doc'],
    ['Reader https link', 'https://https.example.test/doc'],
    ['Reader mailto link', 'mailto:docs@example.test'],
    ['Reader tel link', 'tel:+3212345678'],
    ['Reader sftp link', 'sftp://sftp.example.test/file'],
    ['Reader ftp link', 'ftp://files.example.test/manual.pdf'],
    ['Reader nntp link', 'nntp://news.example.test/group'],
    ['Reader news link', 'news:comp.lang.rust'],
  ]);
  const download = pageTwoLinks[0][1];
  const downloaded = await fetch(new URL(download, fixture.base), { headers: { cookie: `${fixture.cookie}=${fixture.reader}` } });
  assert.equal(downloaded.status, 200);
  assert.equal(await downloaded.text(), 'Reader attachment download');
  // Verify client rejects Unicode control characters before trimming (leading LF, trailing TAB, U+0085).
  await cdp.eval(`(() => {
    const prevFetch = window.fetch;
    window.__badAttachmentUrls = [
      '\\nhttps://example.test/leading-lf',
      'https://example.test/trailing-tab\\t',
      'https://example.test/\\u0085nel-control',
    ];
    window.__restoreAttachmentFetch = () => { window.fetch = prevFetch; };
    window.fetch = async (...args) => {
      const url = typeof args[0] === 'string' ? args[0] : args[0]?.href || args[0]?.url || '';
      if (url.includes('/attachments?page=') && window.__badAttachmentUrls.length) {
        const badUrl = window.__badAttachmentUrls.shift();
        const page = Number(new URL(url, location.href).searchParams.get('page'));
        return new Response(JSON.stringify({
          page, has_more: false, attachments: [{ name: 'Malformed', url: badUrl }],
        }), { status: 200, headers: { 'Content-Type': 'application/json' } });
      }
      return prevFetch(...args);
    };
  })()`);
  for (const remaining of [2, 1, 0]) {
    await click('#ox-reader-attachments [data-attachment-step="-1"]');
    await cdp.waitFor(
      `window.__badAttachmentUrls.length === ${remaining} && document.querySelector('#ox-reader-attachments output')?.textContent === 'Could not load attachments. Try again.'`,
      `attachment link control-char rejection (${remaining} remaining)`,
    );
    assert.equal(await cdp.eval(`document.querySelector(${JSON.stringify(readerList)})?.textContent.includes('Malformed')`), false);
  }
  await cdp.eval('window.__restoreAttachmentFetch(); delete window.__restoreAttachmentFetch; delete window.__badAttachmentUrls;');
  await click('#ox-reader-attachments [data-attachment-step="-1"]');
  await cdp.waitFor(`document.querySelectorAll(${JSON.stringify(readerList + ' li')}).length === 25`, 'read-only attachment previous page');

  phase = 'template conversion reports warnings and rejects without editing';
  await useSession(fixture.session);
  await navigate(fixture.managed, visible('#prose'));
  await click('a[data-ox-edit-href]');
  await cdp.waitFor(visible('.tiptap'), 'template target open');
  await click('.ox-edit-settings summary');
  await fill(templateSearch, 'Rejected HTML template');
  await selectTemplate(fixture.rejected_id);
  const untouched = await cdp.eval("document.querySelector('.tiptap').innerHTML");
  await clickText('Insert template');
  await cdp.waitFor("document.querySelector('.ox-edit-alerts')?.textContent.includes('Template source could not be converted')", 'explicit template conversion rejection');
  assert.equal(await cdp.eval("document.querySelector('.tiptap').innerHTML"), untouched);
  await fill(templateSearch, 'Lossy HTML template');
  await selectTemplate(fixture.lossy_id);
  await clickText('Insert template');
  await cdp.waitFor("document.querySelector('.tiptap')?.textContent.includes('Legacy template text') && document.querySelector('.ox-edit-alerts')?.textContent.includes('Some template formatting could not be preserved')", 'lossy blocks inserted with visible warnings');
  await confirmAction(() => clickText('Cancel'));

  const sharedUrl = `${fixture.base}/ajax/pages/${fixture.shared_id}/doc`;
  const editorJson = async (url, session, options = {}) => {
    const response = await fetch(url, { ...options, headers: { cookie: `${fixture.cookie}=${session}`, ...options.headers } });
    assert.equal(response.status, 200, await response.clone().text());
    return response.json();
  };
  phase = 'native template insertion in Markdown';
  await navigate(fixture.shared_page, visible('#prose'));
  const csrf = await cdp.eval("document.querySelector('meta[name=csrf-token]').content");
  await click('a[data-ox-edit-href]');
  await cdp.waitFor(markdownVisible, 'native Markdown target open');
  await click('.ox-edit-settings summary');
  // Select the word "Shared" inside "# Shared heading" and verify a 422 oversized Markdown
  // template leaves both the document text and the active CodeMirror selection intact.
  await cdp.eval(`(() => {
    const content = ${markdownContent};
    content.focus();
    const walker = document.createTreeWalker(content, NodeFilter.SHOW_TEXT);
    let node;
    while ((node = walker.nextNode())) {
      const idx = node.textContent.indexOf('Shared');
      if (idx !== -1) {
        const range = document.createRange();
        range.setStart(node, idx);
        range.setEnd(node, idx + 6);
        const sel = document.getSelection();
        sel.removeAllRanges();
        sel.addRange(range);
        return true;
      }
    }
    throw new Error('Could not locate Shared text node in CodeMirror');
  })()`);
  await fill(templateSearch, 'Rejected Markdown template');
  await selectTemplate(fixture.rejected_md_id);
  await clickText('Insert template');
  await cdp.waitFor("document.querySelector('.ox-edit-alerts')?.textContent.includes('Template source could not be converted')", 'oversized Markdown template rejected with 422');
  assert.equal(await cdp.eval(`${markdownContent}?.textContent`), '# Shared heading');
  await cdp.eval(`${markdownContent}.focus()`);
  await cdp.send('Input.insertText', { text: 'KeptSelection' });
  await cdp.waitFor(`${markdownContent}?.textContent === '# KeptSelection heading'`, 'CodeMirror selection preserved across 422 rejection');
  await fill(templateSearch, 'Native Markdown template');
  await selectTemplate(fixture.native_id);
  await cdp.eval(`${markdownContent}.focus()`);
  await keys('a', 'KeyA', 2);
  await clickText('Insert template');
  await cdp.waitFor(`${markdownContent}?.textContent.includes('Template Setext')`, 'native template source inserted');
  await clickText('Publish');
  await cdp.waitFor(visible('#prose'), 'native template published');
  assert.equal((await editorJson(sharedUrl, fixture.session)).raw_markdown, fixture.native_markdown);

  phase = 'coauthor metadata refresh and conflicts across modes';
  async function publishOtherAuthor(value, template, markdownOverride = null) {
    const state = await editorJson(sharedUrl, fixture.session);
    await editorJson(`${sharedUrl}-publish`, fixture.session, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf },
      body: JSON.stringify({
        expected_revision_count: state.revision_count,
        expected_draft_generation: state.draft_generation,
        markdown: markdownOverride ?? state.raw_markdown,
        tags: [{ name: 'Team', value }],
        template,
      }),
    });
  }
  await useSession(fixture.coauthor);
  await navigate(fixture.shared_page, visible('#prose'));
  await click('a[data-ox-edit-href]');
  await cdp.waitFor(markdownVisible, 'coauthor editor open');
  await publishOtherAuthor('Server choice', true);
  await clickText('Switch to Blocks');
  await cdp.waitFor(visible('.tiptap'), 'coauthor switches to Blocks');
  await click('.ox-edit-settings summary');
  assert.equal(await cdp.eval(`document.querySelector('[aria-label="Tag value"]').value`), 'Server choice');
  assert.equal(await cdp.eval("document.querySelector('.ox-edit-settings input[type=checkbox]').checked"), true);
  await replaceSelection('.tiptap p', 'Coauthor body edit');
  await clickText('Publish');
  await cdp.waitFor("document.querySelector('#prose')?.textContent.includes('Coauthor body edit') && document.querySelector('#prose').checkVisibility()", 'coauthor body published');
  let committed = await editorJson(sharedUrl, fixture.coauthor);
  assert.deepEqual(committed.tags, [{ name: 'Team', value: 'Server choice' }]);
  assert.equal(committed.template, true);

  await click('a[data-ox-edit-href]');
  await cdp.waitFor(visible('.tiptap'), 'coauthor reopens blocks');
  await click('.ox-edit-settings summary');
  await fill('[aria-label="Tag value"]', 'Local choice');
  await publishOtherAuthor('Second server choice', false);
  await clickText('Switch to Markdown');
  await cdp.waitFor(`${markdownVisible} && document.querySelector('.ox-edit-alerts')?.textContent.includes('Another author changed')`, 'locally dirty tags warn on server metadata change');
  assert.equal(await cdp.eval(`document.querySelector('[aria-label="Tag value"]').value`), 'Local choice');
  assert.equal(await cdp.eval("document.querySelector('.ox-edit-settings input[type=checkbox]').checked"), false);
  committed = await editorJson(sharedUrl, fixture.coauthor);
  assert.deepEqual(committed.tags, [{ name: 'Team', value: 'Second server choice' }]);
  await confirmAction(() => clickText('Cancel'));

  phase = 'stale draft recovery preserves local settings and conflict warning';
  const summaryInput = '.ox-edit-settings label:has(input:not([type=checkbox])) input';
  const coauthorCsrf = await cdp.eval("document.querySelector('meta[name=csrf-token]').content");
  await click('a[data-ox-edit-href]');
  await cdp.waitFor(visible('.tiptap'), 'coauthor opens for stale-draft recovery');
  await replaceSelection('.tiptap p', 'Local draft body before conflict');
  await cdp.waitFor(status('Draft saved'), 'coauthor private draft autosaved');
  await click('.ox-edit-settings summary');
  await fill('[aria-label="Tag value"]', 'Recovered local tag');
  await click('.ox-edit-settings input[type=checkbox]');
  await fill(summaryInput, 'Recovered summary');
  await publishOtherAuthor('Coauthor published tag', false, '# Coauthor published body');
  intentionalConflict.add(`${sharedUrl}-publish`);
  await clickText('Publish');
  await cdp.waitFor(status('Conflict'), 'coauthor publish hits stale revision conflict');
  await confirmAction(() => clickText('Reload latest published'));
  await cdp.waitFor(
    "document.querySelector('.ox-edit-alerts')?.textContent.includes('Discard the stale private draft') && document.querySelector('.ox-edit-alerts')?.textContent.includes('Another author changed') && Boolean(document.querySelector('[data-ox-discard-keep-settings]'))",
    'reload surfaces stale-draft recovery with preserved metadata conflict warning',
  );
  assert.equal(await cdp.eval("document.querySelector('#ox-editor-topbar button:last-child').disabled"), true);
  assert.equal(await cdp.eval(`document.querySelector('[aria-label="Tag value"]').value`), 'Recovered local tag');
  assert.equal(await cdp.eval("document.querySelector('.ox-edit-settings input[type=checkbox]').checked"), true);
  assert.equal(await cdp.eval(`document.querySelector(${JSON.stringify(summaryInput)}).value`), 'Recovered summary');
  await confirmAction(() => click('[data-ox-discard-keep-settings]'));
  await cdp.waitFor(
    "!document.querySelector('.ox-edit-alerts')?.textContent.includes('Discard the stale private draft') && document.querySelector('.ox-edit-alerts')?.textContent.includes('Another author changed') && !document.querySelector('#ox-editor-topbar button:last-child').disabled",
    'stale draft removed while keeping local settings and conflict warning',
  );
  assert.equal(await cdp.eval(`document.querySelector('[aria-label="Tag value"]').value`), 'Recovered local tag');
  assert.equal(await cdp.eval("document.querySelector('.ox-edit-settings input[type=checkbox]').checked"), true);
  assert.equal(await cdp.eval(`document.querySelector(${JSON.stringify(summaryInput)}).value`), 'Recovered summary');
  intentionalConflict.delete(`${sharedUrl}-publish`);
  await clickText('Publish');
  await cdp.waitFor("document.querySelector('#prose')?.textContent.includes('Coauthor published body') && document.querySelector('#prose').checkVisibility()", 'recovered metadata published cleanly');
  committed = await editorJson(sharedUrl, fixture.coauthor);
  assert.deepEqual(committed.tags, [{ name: 'Team', value: 'Recovered local tag' }]);
  assert.equal(committed.template, true);
  const revisionsResp = await fetch(`${fixture.base}${fixture.shared_page}/revisions`, {
    headers: { cookie: `${fixture.cookie}=${fixture.session}` },
  });
  assert.equal(revisionsResp.status, 200);
  assert.match(await revisionsResp.text(), /Recovered summary/u);

  phase = 'conflict reload clears stale discard generation while protecting newer concurrent drafts';
  await click('a[data-ox-edit-href]');
  await cdp.waitFor(markdownVisible, 'coauthor opens Markdown for discard-generation recovery');
  await publishOtherAuthor('Fresh server tag', false, '# Fresh server body');
  intentionalConflict.add(`${sharedUrl}-draft`);
  await cdp.eval(`${markdownContent}.focus()`);
  await cdp.send('Input.insertText', { text: ' stale edit' });
  await cdp.waitFor(status('Conflict'), 'autosave after coauthor publish triggers 409 conflict');
  await confirmAction(() => clickText('Reload latest published'));
  await cdp.waitFor(status('No private draft'), 'reload clears conflict cleanly when no private draft exists');
  await cdp.eval(`${markdownContent}.focus()`);
  await cdp.send('Input.insertText', { text: ' recovered edit' });
  await cdp.waitFor(status('Draft saved'), 'new draft autosaved after conflict recovery');
  intentionalConflict.delete(`${sharedUrl}-draft`);
  await confirmAction(() => clickText('Discard draft'));
  await cdp.waitFor(status('No private draft'), 'first discard after recovery and autosave succeeds without spurious 409');
  // Now verify a genuinely newer concurrent draft written by another tab is still protected.
  await cdp.eval(`${markdownContent}.focus()`);
  await cdp.send('Input.insertText', { text: ' tab one draft' });
  await cdp.waitFor(status('Draft saved'), 'tab one draft autosaved');
  const currentDraftState = await editorJson(sharedUrl, fixture.coauthor);
  await editorJson(`${sharedUrl}-draft`, fixture.coauthor, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': coauthorCsrf },
    body: JSON.stringify({
      expected_revision_count: currentDraftState.revision_count,
      expected_draft_generation: currentDraftState.draft_generation,
      markdown: '# Newer concurrent tab draft',
    }),
  });
  intentionalConflict.add(`${sharedUrl}-draft`);
  await confirmAction(() => clickText('Discard draft'));
  await cdp.waitFor(status('Conflict'), 'discard rejects deleting a genuinely newer concurrent draft with 409');
  assert.equal((await editorJson(sharedUrl, fixture.coauthor)).raw_markdown, '# Newer concurrent tab draft');
  intentionalConflict.delete(`${sharedUrl}-draft`);
  await confirmAction(() => clickText('Reload latest published'));
  await cdp.waitFor(status('Draft saved'), 'reload loads newer concurrent draft');
  // Deterministic check: if another tab autosaves between discard commit and post-discard read,
  // discard must derive status and conflict controls from result.page rather than reporting "No private draft".
  await cdp.eval(`(() => {
    const prevFetch = window.fetch;
    window.__discardMutations = [
      (data) => ({
        ...data,
        page: {
          ...data.page,
          has_private_draft: true,
          private_draft_stale: false,
          raw_markdown: '# Draft from another tab during discard',
        },
      }),
      (data) => ({
        ...data,
        page: {
          ...data.page,
          has_private_draft: true,
          private_draft_stale: true,
          raw_markdown: '# Stale draft from another tab during discard',
        },
      }),
    ];
    window.__restoreDiscardFetch = () => { window.fetch = prevFetch; };
    window.fetch = async (...args) => {
      const response = await prevFetch(...args);
      const url = typeof args[0] === 'string' ? args[0] : args[0]?.href || args[0]?.url || '';
      if (url.includes('/doc-draft') && args[1]?.method === 'DELETE' && response.ok && window.__discardMutations.length) {
        const mutated = window.__discardMutations.shift()(await response.json());
        return new Response(JSON.stringify(mutated), { status: response.status, headers: response.headers });
      }
      return response;
    };
  })()`);
  await confirmAction(() => clickText('Discard draft'));
  await cdp.waitFor(
    `${status('Draft saved')} && ${markdownContent}?.textContent.includes('Draft from another tab during discard') && !document.querySelector('#ox-editor-topbar button:last-child').disabled`,
    'post-discard newer non-stale draft reports Draft saved instead of No private draft',
  );
  await confirmAction(() => clickText('Discard draft'));
  await cdp.waitFor(
    `${status('Conflict')} && document.querySelector('.ox-edit-alerts')?.textContent.includes('Discard the stale private draft') && document.querySelector('#ox-editor-topbar button:last-child').disabled`,
    'post-discard newer stale draft reports Conflict and disables Publish',
  );
  await cdp.eval('window.__restoreDiscardFetch(); delete window.__restoreDiscardFetch; delete window.__discardMutations;');
  await confirmAction(() => clickText('Discard draft'));
  await cdp.waitFor(status('No private draft'), 'clean discard restores No private draft');

  phase = 'mode switch and Keep drawing report Conflict precedence on stale reload';
  await cdp.eval(`(() => {
    const prevFetch = window.fetch;
    window.__staleSwitchArmed = true;
    window.__restoreStaleSwitch = () => { window.fetch = prevFetch; };
    window.fetch = async (...args) => {
      const response = await prevFetch(...args);
      const url = typeof args[0] === 'string' ? args[0] : args[0]?.href || args[0]?.url || '';
      const method = (args[1]?.method || 'GET').toUpperCase();
      if (url.endsWith('/doc') && method === 'GET' && response.ok && window.__staleSwitchArmed) {
        window.__staleSwitchArmed = false;
        const data = await response.json();
        return new Response(JSON.stringify({
          ...data,
          has_private_draft: true,
          private_draft_stale: true,
        }), { status: response.status, headers: response.headers });
      }
      return response;
    };
  })()`);
  await clickText('Switch to Blocks');
  await cdp.waitFor(
    `${status('Conflict')} && document.querySelector('.ox-edit-alerts')?.textContent.includes('The published page changed since this draft was saved.') && Boolean([...document.querySelectorAll('.ox-edit-alerts button')].find(b => b.textContent.trim() === 'Discard draft')) && document.querySelector('#ox-editor-topbar button:last-child').disabled`,
    'mode switch stale reload sets Conflict status and disables Publish',
  );
  await cdp.eval('window.__restoreStaleSwitch(); delete window.__restoreStaleSwitch; delete window.__staleSwitchArmed;');
  const draftPostsAfterSwitch = requests.filter(({ url, method }) => url.endsWith('/doc-draft') && method === 'POST').length;
  await replaceSelection('.tiptap h1', 'Edited body during stale switch conflict');
  await new Promise((resolve) => setTimeout(resolve, 2300));
  assert.equal(await cdp.eval(status('Conflict')), true, 'Conflict status persists after body edit on stale mode switch');
  assert.equal(await cdp.eval("document.querySelector('#ox-editor-topbar button:last-child').disabled"), true, 'Publish stays disabled after body edit on stale mode switch');
  assert.equal(
    requests.filter(({ url, method }) => url.endsWith('/doc-draft') && method === 'POST').length,
    draftPostsAfterSwitch,
    'no autosave fires after body edit during stale mode switch conflict',
  );
  await confirmAction(() => clickText('Cancel'), true);
  await cdp.waitFor(visible('#prose'), 'return to prose after stale mode switch');

  await click('a[data-ox-edit-href]');
  await cdp.waitFor(markdownVisible, 'reopen Markdown for stale Keep drawing check');
  intentionalConflict.add(`${sharedUrl}-draft`);
  await cdp.eval(`(() => {
    const prevFetch = window.fetch;
    window.__keepDrawingStage = 'draft';
    window.__restoreKeepDrawing = () => { window.fetch = prevFetch; };
    window.fetch = async (...args) => {
      const url = typeof args[0] === 'string' ? args[0] : args[0]?.href || args[0]?.url || '';
      const method = (args[1]?.method || 'GET').toUpperCase();
      if (url.includes('/doc-draft') && method === 'POST' && window.__keepDrawingStage === 'draft') {
        window.__keepDrawingStage = 'reload';
        return new Response(JSON.stringify({
          code: 'conversion_loss_confirmation_required',
          warnings: ['Saving Markdown source will discard embedded drawing scene data.'],
        }), { status: 409, headers: { 'Content-Type': 'application/json' } });
      }
      const response = await prevFetch(...args);
      if (url.endsWith('/doc') && method === 'GET' && response.ok && window.__keepDrawingStage === 'reload') {
        window.__keepDrawingStage = 'done';
        const data = await response.json();
        return new Response(JSON.stringify({
          ...data,
          has_private_draft: true,
          private_draft_stale: true,
        }), { status: response.status, headers: response.headers });
      }
      return response;
    };
  })()`);
  await fill('.ox-edit-title', 'Pending title before Keep drawing');
  await cdp.waitFor("Boolean([...document.querySelectorAll('.ox-edit-dialog button')].find(b => b.textContent.trim() === 'Keep drawing'))", 'Keep drawing dialog opened');
  await clickText('Keep drawing');
  await cdp.waitFor(
    `${status('Conflict')} && document.querySelector('.ox-edit-alerts')?.textContent.includes('Discard the stale private draft to continue editing.') && Boolean([...document.querySelectorAll('.ox-edit-alerts button')].find(b => b.textContent.trim() === 'Discard draft')) && document.querySelector('#ox-editor-topbar button:last-child').disabled`,
    'Keep drawing stale reload sets Conflict status even with pending title and disables Publish',
  );
  await cdp.eval('window.__restoreKeepDrawing(); delete window.__restoreKeepDrawing; delete window.__keepDrawingStage;');
  intentionalConflict.delete(`${sharedUrl}-draft`);
  assert.equal(await cdp.eval("document.querySelector('.ox-edit-title').value"), 'Pending title before Keep drawing');
  // Retained pending title must remain dirty so Cancel prompts and declining keeps title and conflict controls.
  await confirmAction(() => clickText('Cancel'), false);
  assert.equal(await cdp.eval(visible('.tiptap')), true, 'declining Cancel keeps Keep drawing editor open');
  assert.equal(await cdp.eval("document.querySelector('.ox-edit-title').value"), 'Pending title before Keep drawing');
  assert.equal(await cdp.eval(status('Conflict')), true, 'declining Cancel preserves Conflict status');
  assert.equal(
    await cdp.eval("Boolean([...document.querySelectorAll('.ox-edit-alerts button')].find(b => b.textContent.trim() === 'Discard draft')) && document.querySelector('#ox-editor-topbar button:last-child').disabled"),
    true,
    'declining Cancel preserves conflict controls and disabled Publish',
  );
  const draftPostsAfterKeepDrawing = requests.filter(({ url, method }) => url.endsWith('/doc-draft') && method === 'POST').length;
  await fill('.ox-edit-title', 'Pending title edited under conflict');
  await new Promise((resolve) => setTimeout(resolve, 2300));
  assert.equal(await cdp.eval(status('Conflict')), true, 'Conflict status persists after title edit on stale Keep drawing reload');
  assert.equal(await cdp.eval("document.querySelector('#ox-editor-topbar button:last-child').disabled"), true, 'Publish stays disabled after title edit on stale Keep drawing reload');
  assert.equal(
    requests.filter(({ url, method }) => url.endsWith('/doc-draft') && method === 'POST').length,
    draftPostsAfterKeepDrawing,
    'no autosave fires after title edit during stale Keep drawing conflict',
  );
  // Failed recovery actions (Reload latest published and Discard draft) must keep Conflict status,
  // display the error banner, retain conflict controls, and keep Publish disabled.
  await cdp.eval(`(() => {
    const prevFetch = window.fetch;
    window.__failRecovery = true;
    window.__restoreFailRecovery = () => { window.fetch = prevFetch; };
    window.fetch = async (...args) => {
      const url = typeof args[0] === 'string' ? args[0] : args[0]?.href || args[0]?.url || '';
      const method = (args[1]?.method || 'GET').toUpperCase();
      if (window.__failRecovery && url.endsWith('/doc') && method === 'GET') {
        return new Response(JSON.stringify({ error: 'Simulated reload outage' }), {
          status: 503,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (window.__failRecovery && url.includes('/doc-draft') && method === 'DELETE') {
        return new Response(JSON.stringify({ error: 'Simulated discard outage' }), {
          status: 503,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      return prevFetch(...args);
    };
  })()`);
  const clickAlertButton = async (label) => {
    const clicked = await cdp.eval(`(() => {
      const btn = [...document.querySelectorAll('.ox-edit-alerts button')].find(b => b.textContent.trim() === ${JSON.stringify(label)} && b.checkVisibility());
      if (!btn) return false;
      btn.click();
      return true;
    })()`);
    assert.equal(clicked, true, `clicked visible alert button: ${label}`);
  };
  const recoveryStateVisible = (errorText) => `(() => {
    const statusEl = document.querySelector('#ox-editor-topbar .ox-edit-status');
    const alerts = [...document.querySelectorAll('.ox-edit-alerts [role="alert"]')];
    const errEl = alerts.find(el => el.textContent.includes(${JSON.stringify(errorText)}));
    const reloadBtn = [...document.querySelectorAll('.ox-edit-alerts button')].find(b => b.textContent.trim() === 'Reload latest published');
    const discardBtn = [...document.querySelectorAll('.ox-edit-alerts button')].find(b => b.textContent.trim() === 'Discard draft');
    const publishBtn = document.querySelector('#ox-editor-topbar button:last-child');
    return Boolean(
      statusEl?.textContent.trim() === 'Conflict' && statusEl.checkVisibility()
      && errEl?.checkVisibility()
      && reloadBtn?.checkVisibility()
      && discardBtn?.checkVisibility()
      && publishBtn?.checkVisibility() && publishBtn.disabled
    );
  })()`;
  await confirmAction(() => clickAlertButton('Reload latest published'), true);
  await cdp.waitFor(
    recoveryStateVisible('Simulated reload outage'),
    'failed Reload latest published keeps visible Conflict status, visible error banner, visible conflict controls, and visible disabled Publish',
  );
  await confirmAction(() => clickAlertButton('Discard draft'), true);
  await cdp.waitFor(
    recoveryStateVisible('Simulated discard outage'),
    'failed Discard draft keeps visible Conflict status, visible error banner, visible conflict controls, and visible disabled Publish',
  );
  await cdp.eval('window.__restoreFailRecovery(); delete window.__restoreFailRecovery; delete window.__failRecovery;');
  await confirmAction(() => clickText('Cancel'), true);
  await cdp.waitFor(visible('#prose'), 'return to prose view');

  phase = 'inline publish refreshes tag badges and search links';
  await useSession(fixture.session);
  await navigate(fixture.reader_page, visible('#prose'));
  const tagLinks = () => cdp.eval(`[...document.querySelectorAll('header.ox-head [data-ox-reader-tag] a, header.ox-head a[data-ox-reader-tag]')]
    .map(a => [a.textContent, a.getAttribute('href')])`);
  for (const [action, value] of [['add', 'Docs'], ['edit', 'Guides'], ['remove', '']]) {
    await click('a[data-ox-edit-href]');
    await cdp.waitFor(visible('.tiptap'), `inline tag ${action} editor open`);
    await click('.ox-edit-settings summary');
    if (action === 'add') {
      await clickText('Add tag');
      await fill('[aria-label="Tag name"]', 'Topic');
    }
    if (action === 'remove') await clickText('Remove tag');
    else await fill('[aria-label="Tag value"]', value);
    await clickText('Publish');
    await cdp.waitFor(visible('#prose'), `inline tag ${action} published`);
    assert.deepEqual(await tagLinks(), action === 'remove' ? [] : [
      ['Topic', '/docs/search?term=%5BTopic%5D'],
      [value, `/docs/search?term=%5BTopic%3D${value}%5D`],
    ]);
    if (action === 'remove') assert.equal(await cdp.eval("document.querySelector('header.ox-head [data-ox-reader-tag]')"), null);
  }

  phase = 'Astra audit editor UI regressions (64-bit drawing paste, scoped return link, Escape)';
  // A2-12: Pasting drawing HTML without rawScene preserves exact 64-bit integer 9007199254740993.
  await click('a[data-ox-edit-href]');
  await cdp.waitFor(visible('.tiptap'), 'open Blocks page for A2-12');
  const readerDocUrl = requests.findLast(({ url }) => url.endsWith('/doc'))?.url || '';
  assert.ok(readerDocUrl.endsWith('/doc'), `expected captured Blocks /doc URL, got ${readerDocUrl}`);
  await cdp.eval(`(() => {
    const root = document.querySelector('.tiptap');
    const payload = '{"kind":"excalidraw","src":"/docs/logo.png","alt":"BigInt","scene":{"elements":[{"id":"big-int-el"}],"seed":9007199254740993}}';
    const escaped = payload.replaceAll('&', '&amp;').replaceAll('"', '&quot;');
    const html = '<div class="ox-edit-drawing" data-ox-drawing="' + escaped + '"></div>';
    const dt = new DataTransfer();
    dt.setData('text/html', html);
    root.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
  })()`);
  await cdp.waitFor("document.querySelectorAll('.tiptap .ox-edit-drawing').length >= 1",
    'pasted drawing node rendered in Blocks mode');
  await clickText('Publish');
  await cdp.waitFor(visible('#prose'), 'published pasted 64-bit drawing scene');
  const rawDocAfterBigInt = await cdp.eval(`fetch(${JSON.stringify(readerDocUrl)}, { cache: 'no-store' }).then((r) => r.text())`);
  assert.ok(
    rawDocAfterBigInt.includes('9007199254740993'),
    `A2-12 pasted drawing scene must preserve 64-bit integer 9007199254740993 verbatim: ${rawDocAfterBigInt.slice(0, 400)}`,
  );

  // A2-13 & A2-22: Full-page edit route respects scoped header return link and navigates to it on Escape.
  const editHref = await cdp.eval(`document.querySelector('a[data-ox-edit-href]')?.getAttribute('href') || ''`);
  assert.ok(editHref.endsWith('/edit'), `expected /edit link, got ${editHref}`);
  await cdp.send('Page.navigate', { url: new URL(editHref, fixture.base).toString() });
  await cdp.waitFor(visible('.tiptap'), 'full-page edit route mounted');
  const returnLinkHref = await cdp.eval(`document.querySelector('header.ox-top a#ox-editor-return[href]')?.getAttribute('href') ?? ''`);
  assert.ok(returnLinkHref.length > 0 && !returnLinkHref.endsWith('/edit'), `A2-13 scoped return link present: ${returnLinkHref}`);
  const expectedReturnUrl = new URL(returnLinkHref, fixture.base).toString();
  await keys('Escape', 'Escape');
  await cdp.waitFor(
    `location.href === ${JSON.stringify(expectedReturnUrl)} && Boolean(document.querySelector('#prose')?.checkVisibility())`,
    'A2-22 Escape in full-page edit cleanly navigates to the scoped return link and renders prose view',
  );

  phase = 'P1-3 & P2-4 stale drawing recovery uses wire serialization and atomic rebase without DELETE';
  await useSession(fixture.coauthor);
  await navigate(fixture.shared_page, visible('#prose'));
  await click('a[data-ox-edit-href]');
  await cdp.waitFor(`(${visible('.tiptap')}) || (${markdownVisible})`, 'coauthor opens editor for stale drawing recovery');
  if (await cdp.eval(markdownVisible)) {
    await clickText('Switch to Blocks');
    await cdp.waitFor(visible('.tiptap'), 'coauthor switches to Blocks editor for stale drawing recovery');
  }
  await cdp.eval(`(() => {
    const root = document.querySelector('.tiptap');
    const payload = '{"kind":"excalidraw","src":"/docs/logo.png","alt":"StaleBigInt","scene":{"elements":[{"id":"stale-big-int"}],"seed":9007199254740993}}';
    const escaped = payload.replaceAll('&', '&amp;').replaceAll('"', '&quot;');
    const html = '<div class="ox-edit-drawing" data-ox-drawing="' + escaped + '"></div>';
    const dt = new DataTransfer();
    dt.setData('text/html', html);
    root.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
  })()`);
  await cdp.waitFor(status('Draft saved'), 'stale drawing private draft autosaved');
  await publishOtherAuthor('Rebase competing tag', false, '# Competing publish before rebase');
  await navigate(fixture.shared_page, visible('#prose'));
  await click('a[data-ox-edit-href]');
  await cdp.waitFor(
    "document.querySelector('[data-ox-recover-stale]')?.checkVisibility()",
    'reopening page with stale drawing draft shows View / recover stale draft action',
  );
  await click('[data-ox-recover-stale]');
  await cdp.waitFor(
    "Boolean(document.querySelector('dialog[open] .ox-recovery-preview')?.checkVisibility())",
    'stale draft recovery modal opened with preview',
  );
  const recoveryPreview = await cdp.eval(`document.querySelector('dialog[open] .ox-recovery-preview')?.textContent ?? ''`);
  assert.ok(
    recoveryPreview.includes('9007199254740993'),
    `P2-4 stale draft recovery preview must preserve exact 64-bit integer 9007199254740993: ${recoveryPreview.slice(0, 400)}`,
  );
  assert.ok(
    !recoveryPreview.includes('rawScene'),
    `P2-4 stale draft recovery preview must not leak internal rawScene attribute: ${recoveryPreview.slice(0, 400)}`,
  );
  const deletesBeforeRebase = requests.filter(({ url, method }) => url.endsWith('/doc-draft') && method === 'DELETE').length;
  const rebasesBefore = requests.filter(({ url, method }) => url.endsWith('/doc-draft-rebase') && method === 'POST').length;
  await confirmAction(() => cdp.eval(`(() => {
    const btn = [...document.querySelectorAll('dialog[open] button')].find((b) => b.textContent.trim() === 'Restore into editor');
    if (!btn) throw new Error('missing Restore into editor button');
    btn.click();
  })()`), true);
  await cdp.waitFor(status('Draft saved'), 'P1-3 atomic rebase clears conflict and leaves draft durably saved');
  assert.equal(
    requests.filter(({ url, method }) => url.endsWith('/doc-draft-rebase') && method === 'POST').length,
    rebasesBefore + 1,
    'P1-3 Restore into editor must invoke atomic POST /doc-draft-rebase',
  );
  assert.equal(
    requests.filter(({ url, method }) => url.endsWith('/doc-draft') && method === 'DELETE').length,
    deletesBeforeRebase,
    'P1-3 Restore into editor must NOT delete the durable draft via DELETE /doc-draft',
  );
  await clickText('Publish');
  await cdp.waitFor(visible('#prose'), 'rebased stale drawing draft published cleanly');
  const rawAfterRebasePublish = await cdp.eval(`fetch(${JSON.stringify(sharedUrl)}, { cache: 'no-store' }).then((r) => r.text())`);
  assert.ok(
    rawAfterRebasePublish.includes('9007199254740993'),
    `P1-3 rebased drawing draft must preserve exact 64-bit integer 9007199254740993 after publish: ${rawAfterRebasePublish.slice(0, 400)}`,
  );

  await cdp.send('Network.deleteCookies', { name: fixture.cookie, url: fixture.base, path: '/docs' });
  await navigate('/login', "document.querySelector('link[href*=\"/dist/v2.css\"]') && document.querySelector('input[type=password]')");
  phase = 'email confirmation form auto-submits once';
  const confirmPostsBefore = requests.filter(({ url, method }) => url.endsWith('/register/confirm/accept') && method === 'POST').length;
  await cdp.send('Page.navigate', { url: `${fixture.base}/register/confirm/demo-confirm-token` });
  await cdp.waitFor(
    `location.href === ${JSON.stringify(`${fixture.base}/register/confirm`)} && document.readyState === 'complete'`,
    'email confirmation auto-submits and redirects to /register/confirm',
  );
  const confirmPosts = requests.filter(({ url, method }) => url.endsWith('/register/confirm/accept') && method === 'POST');
  assert.equal(
    confirmPosts.length,
    confirmPostsBefore + 1,
    'email confirmation form auto-submits its CSRF-protected POST exactly once',
  );
  assert.match(confirmPosts.at(-1).postData || '', /(?:^|&)_token=[^&]+/u, 'auto-submitted confirmation includes CSRF token');
  assert.match(confirmPosts.at(-1).postData || '', /(?:^|&)token=demo-confirm-token(?:&|$)/u, 'auto-submitted confirmation includes confirmation token');
  const retired = /\/libs\/tinymce\/|\/dist\/(?:app\.js|styles\.css|wysiwyg\.js|markdown\.js|code\.js|legacy-modes\.js)(?:[?#]|$)/u;
  assert.deepEqual(requests.map(({ url }) => url).filter((url) => retired.test(url)), [], 'no retired assets requested');
  assert.equal(violations.length, 0, [...diagnostics].join('\n'));
  assert.deepEqual(errors, [], 'browser console errors');
  assert.deepEqual(failed, [], 'failed requests (except the expected HTTP 409)');
  gracefulClose = true;
  await cdp.send('Browser.close').catch(() => {});
  ws.close();
  console.log(`Wave 3 Chromium ${fixture.strict ? 'nonce-only styles' : 'default CSP'}: editor, collaboration, and Basecoat scenarios passed, 0 CSP/console errors, 0 unexpected failed requests.`);
}

try {
  await run();
} finally {
  if (!gracefulClose) chrome.kill();
  if (chrome.exitCode === null && chrome.signalCode === null) await once(chrome, 'exit');
  await rm(userDataDir, { recursive: true, force: true, maxRetries: 15, retryDelay: 100 });
}
