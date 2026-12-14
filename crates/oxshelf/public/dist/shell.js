/* OxShelf v2 shell controller. Basecoat owns sidebar, command-dialog, dropdown,
   tabs, drawer/sheet, and toaster primitives; this script adds keyboard
   shortcuts, server-persisted dark mode, wide mode, TOC scroll-spy, non-privileged
   UI preference persistence, code copy buttons, and Oxwire toast bridging. */
(() => {
  if (window.__oxShelfShellReady) return;
  window.__oxShelfShellReady = true;

  const PAGE_NONCE = document.currentScript?.nonce || '';
  const SHELL_URL = document.currentScript?.src;
  const root = document.documentElement;
  const UI_STORAGE_KEY = 'oxshelf:ui:v1';
  const PHONE_QUERY = '(max-width: 767.98px)';
  const $ = (sel, scope = document) => scope.querySelector(sel);
  const $$ = (sel, scope = document) => Array.from(scope.querySelectorAll(sel));
  const isPhone = () => window.matchMedia(PHONE_QUERY).matches;

  let lastPaletteTrigger = null;
  let scrollCleanup = null;
  let libraryObserver = null;
  let libraryCursorIndex = -1;
  let activeNavigateSeq = 0;
  let pendingNavigate = null;
  let lastDocumentId = window.history.state?.alpine?.documentId ?? null;
  let allowRevalidatedPopState = false;
  const inFlightNavFetches = new Map();
  const supersededRetryKeys = new Map();

  const COPY_BOUND = Symbol.for('oxshelf.codeCopy.bound');
  const FOCUS_BOUND = Symbol.for('oxshelf.dialogFocus.bound');
  const FLASH_SHOWN = Symbol.for('oxshelf.flash.shown');

  const origFetch = window.fetch.bind(window);
  function isNavigateFetch(input, init) {
    const headers = init?.headers ?? (input instanceof Request ? input.headers : null);
    if (!headers) return false;
    if (headers instanceof Headers) {
      return headers.get('X-Livewire-Navigate') === '1';
    }
    if (Array.isArray(headers)) {
      return headers.some(
        ([k, v]) => typeof k === 'string' && k.toLowerCase() === 'x-livewire-navigate' && String(v) === '1',
      );
    }
    return headers['X-Livewire-Navigate'] === '1' || headers['x-livewire-navigate'] === '1';
  }

  function resolveHref(input) {
    const raw = typeof input === 'string' ? input : input instanceof URL ? input.href : input?.url;
    if (!raw) return '';
    try {
      return new URL(raw, window.location.href).href;
    } catch (_) {
      return '';
    }
  }

  function withoutHash(href) {
    const idx = href.indexOf('#');
    return idx === -1 ? href : href.slice(0, idx);
  }

  function markSupersededRetry(key) {
    if (!key) return;
    const prev = supersededRetryKeys.get(key);
    if (prev) clearTimeout(prev);
    // Livewire's Be[n].whenFailed -> mp() retry runs synchronously in the
    // rejection microtask; clearing on the next macrotask catches that retry
    // without blocking any later user navigation to the same URL.
    const tid = setTimeout(() => supersededRetryKeys.delete(key), 0);
    supersededRetryKeys.set(key, tid);
  }

  function clearSupersededRetry(key) {
    if (!key) return;
    const prev = supersededRetryKeys.get(key);
    if (prev) {
      clearTimeout(prev);
      supersededRetryKeys.delete(key);
    }
  }

  function registerInFlight(entry) {
    let bucket = inFlightNavFetches.get(entry.key);
    if (!bucket) {
      bucket = new Set();
      inFlightNavFetches.set(entry.key, bucket);
    }
    bucket.add(entry);
  }

  function unregisterInFlight(entry) {
    const bucket = inFlightNavFetches.get(entry.key);
    if (!bucket) return;
    bucket.delete(entry);
    if (bucket.size === 0) {
      inFlightNavFetches.delete(entry.key);
    }
  }

  function clearRetryForNavTarget(event) {
    const target = event.target instanceof Element ? event.target : null;
    const link = target?.closest('a[href][wire\\:navigate]');
    if (!link) return;
    const href = resolveHref(link.getAttribute('href'));
    if (href) {
      clearSupersededRetry(withoutHash(href));
    }
  }

  document.addEventListener('mousedown', clearRetryForNavTarget, true);
  document.addEventListener('click', clearRetryForNavTarget, true);
  document.addEventListener('keydown', (event) => {
    if (event.key === 'Enter') {
      clearRetryForNavTarget(event);
    }
  }, true);

  function safeReplaceLocation(candidate, fallbackHref) {
    const raw = candidate || fallbackHref || window.location.href;
    try {
      const parsed = new URL(raw, window.location.href);
      if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
        window.location.replace(parsed.href);
        return;
      }
    } catch (_) {
      /* Fall through to reload. */
    }
    window.location.reload();
  }

  window.addEventListener('popstate', (event) => {
    if (allowRevalidatedPopState) {
      allowRevalidatedPopState = false;
      return;
    }
    const alpine = event.state?.alpine;
    if (!alpine || !alpine.snapshotIdx) {
      return;
    }
    // Same-document history (hash jumps or #[url(history)] query changes) keeps
    // Livewire's documentId and never restores a cached HTML document snapshot.
    if (alpine.documentId != null && lastDocumentId != null && alpine.documentId === lastDocumentId) {
      activeNavigateSeq += 1;
      pendingNavigate = null;
      return;
    }
    const targetHref = resolveHref(alpine.url || window.location.href);
    if (!targetHref) {
      return;
    }
    // Cross-page Livewire history restore: pause before Livewire restores cached
    // HTML and revalidate the session & CSP fingerprint against the server.
    event.stopImmediatePropagation();
    activeNavigateSeq += 1;
    const mySeq = activeNavigateSeq;
    const targetSnapshotIdx = alpine.snapshotIdx;
    pendingNavigate = null;
    const currentPolicy = shellMeta('ox-shell-policy');
    origFetch(targetHref, {
      method: 'HEAD',
      credentials: 'same-origin',
      cache: 'no-store',
    })
      .then((res) => {
        if (mySeq !== activeNavigateSeq) return;
        if (window.history.state?.alpine?.snapshotIdx !== targetSnapshotIdx) return;
        const destPolicy = res.headers.get('X-OxShelf-Shell-Policy') || '';
        const finalHref = resolveHref(res.url || targetHref);
        const redirected =
          Boolean(res.redirected) || (Boolean(finalHref) && withoutHash(finalHref) !== withoutHash(targetHref));
        if (!res.ok || redirected || !currentPolicy || !destPolicy || destPolicy !== currentPolicy) {
          safeReplaceLocation(res.url, targetHref);
          return;
        }
        allowRevalidatedPopState = true;
        window.dispatchEvent(new PopStateEvent('popstate', { state: event.state }));
      })
      .catch(() => {
        if (mySeq !== activeNavigateSeq) return;
        if (window.history.state?.alpine?.snapshotIdx !== targetSnapshotIdx) return;
        safeReplaceLocation(targetHref, window.location.href);
      });
  }, true);

  window.fetch = async function oxShelfPolicyFetch(input, init) {
    const navFetch = isNavigateFetch(input, init);
    if (!navFetch) {
      return origFetch(input, init);
    }
    const signal = init?.signal ?? (input instanceof Request ? input.signal : null);
    const reqHref = resolveHref(input);
    const reqKey = withoutHash(reqHref);
    const entry = {
      href: reqHref,
      key: reqKey,
      boundSeq: null,
      requestedHref: reqHref,
    };
    if (pendingNavigate && (!reqKey || pendingNavigate.key === reqKey)) {
      entry.boundSeq = pendingNavigate.seq;
      entry.requestedHref = pendingNavigate.href;
      pendingNavigate = null;
      clearSupersededRetry(reqKey);
    } else if (supersededRetryKeys.has(reqKey)) {
      // Suppress Livewire's Be[n].whenFailed -> mp() retry for a superseded prefetch.
      clearSupersededRetry(reqKey);
      throw new DOMException('Superseded OxShelf navigation retry suppressed.', 'AbortError');
    }
    const isSuperseded = () =>
      Boolean(signal?.aborted) || (entry.boundSeq !== null && entry.boundSeq !== activeNavigateSeq);
    registerInFlight(entry);
    try {
      const response = await origFetch(input, init);
      if (isSuperseded()) {
        markSupersededRetry(entry.key);
        throw new DOMException('Superseded OxShelf navigation ignored.', 'AbortError');
      }
      const currentPolicy = shellMeta('ox-shell-policy');
      const destPolicy = response.headers.get('X-OxShelf-Shell-Policy') || '';
      if (!currentPolicy || !destPolicy || destPolicy !== currentPolicy) {
        if (entry.boundSeq !== null) {
          const candidate = response.url || entry.requestedHref || window.location.href;
          try {
            const parsed = new URL(candidate, window.location.href);
            const requested = new URL(entry.requestedHref || candidate, window.location.href);
            if (
              !parsed.hash &&
              requested.hash &&
              parsed.pathname === requested.pathname &&
              parsed.search === requested.search
            ) {
              parsed.hash = requested.hash;
            }
            if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
              window.location.assign(parsed.href);
            }
          } catch (_) {
            window.location.reload();
          }
        }
        markSupersededRetry(entry.key);
        throw new DOMException('OxShelf shell policy changed; full document reload required.', 'AbortError');
      }
      // Keep the sequence check active throughout body streaming so a slow body
      // cannot overtake a newer navigation that completed before the body finished.
      const bodyText = await response.text();
      if (isSuperseded()) {
        markSupersededRetry(entry.key);
        throw new DOMException('Superseded OxShelf navigation body ignored.', 'AbortError');
      }
      return {
        ok: response.ok,
        status: response.status,
        statusText: response.statusText,
        headers: response.headers,
        url: response.url,
        redirected: response.redirected,
        type: response.type,
        text: () => Promise.resolve(bodyText),
      };
    } catch (err) {
      if (inlineEditor && entry.boundSeq !== null && inlineEditor.navSeq === entry.boundSeq) {
        inlineEditor.navigating = false;
        inlineEditor.navSeq = null;
        inlineEditor.editor?.setNavigating?.(false);
      }
      if (isSuperseded()) {
        markSupersededRetry(entry.key);
        throw new DOMException('Superseded OxShelf navigation failed and ignored.', 'AbortError');
      }
      throw err;
    } finally {
      unregisterInFlight(entry);
      if (inlineEditor && entry.boundSeq !== null && inlineEditor.navSeq === entry.boundSeq) {
        const bound = entry.boundSeq;
        setTimeout(() => {
          if (inlineEditor && inlineEditor.navSeq === bound && inFlightNavFetches.size === 0) {
            inlineEditor.navigating = false;
            inlineEditor.navSeq = null;
            inlineEditor.editor?.setNavigating?.(false);
          }
        }, 0);
      }
    }
  };

  function readUiPrefs() {
    try {
      const raw = window.sessionStorage.getItem(UI_STORAGE_KEY);
      if (!raw) return {};
      const parsed = JSON.parse(raw);
      return parsed && typeof parsed === 'object' ? parsed : {};
    } catch (_) {
      return {};
    }
  }

  function writeUiPrefs(patch) {
    try {
      const next = Object.assign(readUiPrefs(), patch);
      window.sessionStorage.setItem(UI_STORAGE_KEY, JSON.stringify(next));
    } catch (_) {
      /* Ignore restricted storage contexts. */
    }
  }

  function shellMeta(name) {
    const el = document.querySelector(`meta[name="${name}"]`);
    return el ? el.getAttribute('content') || '' : '';
  }

  function toast(title, description = '', category = 'success') {
    const toaster = $('body > #toaster');
    if (toaster && typeof toaster.toast === 'function') {
      toaster.toast({ title, description, category, duration: 2800 });
    }
  }

  function setWide(enabled) {
    if (!$('article.ox-article > #prose')) {
      root.removeAttribute('data-wide');
      return;
    }
    root.toggleAttribute('data-wide', Boolean(enabled));
    $$('[data-ox="wide"][aria-pressed]').forEach((btn) => {
      btn.setAttribute('aria-pressed', String(Boolean(enabled)));
    });
    writeUiPrefs({ wide: Boolean(enabled) });
  }

  async function toggleDarkMode() {
    const nextDark = !root.classList.contains('dark');
    root.classList.toggle('dark', nextDark);
    const endpoint = shellMeta('ox-dark-toggle');
    const csrf = shellMeta('csrf-token') || shellMeta('token');
    if (!endpoint || !csrf) return;
    try {
      const res = await fetch(endpoint, {
        method: 'PATCH',
        credentials: 'same-origin',
        headers: {
          'Accept': 'application/json',
          'X-CSRF-TOKEN': csrf,
        },
      });
      if (res.ok) {
        const data = await res.json();
        if (typeof data?.dark === 'boolean') {
          root.classList.toggle('dark', data.dark);
        }
      }
    } catch (_) {
      /* Keep client state if offline; next navigation reconciles. */
    }
  }

  function openPalette(prefill) {
    const dialog = $('dialog#ox-cmdk-dialog');
    if (!(dialog instanceof HTMLDialogElement)) return;
    if (dialog.open) {
      dialog.close();
      return;
    }
    if (document.activeElement instanceof HTMLElement) {
      lastPaletteTrigger = document.activeElement;
    }
    dialog.showModal();
    const input = dialog.querySelector('input[data-ox-cmdk-input="1"]');
    if (input instanceof HTMLInputElement) {
      if (typeof prefill === 'string') {
        input.value = prefill;
        input.dispatchEvent(new Event('input', { bubbles: true }));
      }
      input.focus();
      input.select();
    }
  }

  function selectDrawerTab(tabsRoot, tab, focus = false) {
    const tablist = tabsRoot?.querySelector('[role="tablist"]');
    if (!tablist || !(tab instanceof HTMLElement)) return;
    const tabs = [...tablist.querySelectorAll('[role="tab"]')];
    if (!tabs.includes(tab)) return;
    const targetId = tab.getAttribute('aria-controls') || '';
    for (const candidate of tabs) {
      const selected = candidate === tab;
      candidate.setAttribute('aria-selected', String(selected));
      candidate.tabIndex = selected ? 0 : -1;
      const controls = candidate.getAttribute('aria-controls');
      if (controls) {
        const panelEl = tabsRoot.querySelector(`[role="tabpanel"][id="${CSS.escape(controls)}"]`);
        if (panelEl) panelEl.hidden = controls !== targetId;
      }
    }
    if (focus) tab.focus();
  }

  function findProseHeading(targetId) {
    if (!targetId) return null;
    const prose = $('article.ox-article > #prose');
    if (!prose) return null;
    return prose.querySelector(`:is(h1,h2,h3,h4,h5,h6)[id="${CSS.escape(targetId)}"]`);
  }

  function ensureUniqueDrawerTabIds(drawer, prose) {
    if (!drawer || !prose) return;
    const t1 = drawer.querySelector('[data-ox-toc-tab="1"]');
    const t2 = drawer.querySelector('[data-ox-toc-tab="2"]');
    const p1 = drawer.querySelector('[data-ox-toc-panel="1"]');
    const p2 = drawer.querySelector('[data-ox-toc-panel="2"]');
    const current = [t1, t2, p1, p2].map((n) => n?.id).filter(Boolean);
    const proseIds = new Set();
    for (const el of prose.querySelectorAll('[id]')) {
      if (el.id) proseIds.add(el.id);
    }
    const collides = (ids) => ids.some((id) => proseIds.has(id));
    if (!collides(current)) return;
    let suffix = 2;
    let prefix = `ox-toc-drawer-${suffix}`;
    while (collides([`${prefix}-tab-1`, `${prefix}-tab-2`, `${prefix}-panel-1`, `${prefix}-panel-2`])) {
      suffix += 1;
      prefix = `ox-toc-drawer-${suffix}`;
    }
    if (t1) { t1.id = `${prefix}-tab-1`; t1.setAttribute('aria-controls', `${prefix}-panel-1`); }
    if (t2) { t2.id = `${prefix}-tab-2`; t2.setAttribute('aria-controls', `${prefix}-panel-2`); }
    if (p1) { p1.id = `${prefix}-panel-1`; p1.setAttribute('aria-labelledby', `${prefix}-tab-1`); }
    if (p2) { p2.id = `${prefix}-panel-2`; p2.setAttribute('aria-labelledby', `${prefix}-tab-2`); }
  }

  function openToc(tabIndex = 1) {
    const panel = $('dialog#toc-panel');
    if (!(panel instanceof HTMLDialogElement) || panel.open) return;
    const phone = isPhone();
    panel.className = phone ? 'drawer' : 'sheet';
    panel.dataset.side = phone ? 'bottom' : 'right';
    const tabsRoot = panel.querySelector('#toc-tabs');
    const tab = tabsRoot?.querySelector(`[data-ox-toc-tab="${tabIndex}"]`);
    if (tab instanceof HTMLElement) {
      selectDrawerTab(tabsRoot, tab);
    }
    panel.showModal();
  }

  function saveSidebarUi() {
    const sidebar = $('aside#sidebar');
    const scroller = sidebar?.querySelector('nav > section');
    if (!sidebar) return;
    const patch = {};
    if (!isPhone()) {
      patch.sidebarCollapsed = sidebar.getAttribute('aria-hidden') === 'true';
    }
    if (scroller) {
      patch.sidebarScrollTop = scroller.scrollTop;
    }
    writeUiPrefs(patch);
  }

  function restoreSidebarUi() {
    const prefs = readUiPrefs();
    const sidebar = $('aside#sidebar');
    if (sidebar && !isPhone() && typeof prefs.sidebarCollapsed === 'boolean') {
      sidebar.dataset.initialOpen = prefs.sidebarCollapsed ? 'false' : 'true';
      if (prefs.sidebarCollapsed && typeof sidebar.close === 'function') {
        sidebar.close();
      } else if (!prefs.sidebarCollapsed && typeof sidebar.open === 'function') {
        sidebar.open();
      } else {
        sidebar.setAttribute('aria-hidden', prefs.sidebarCollapsed ? 'true' : 'false');
      }
    }
    const scroller = sidebar?.querySelector('nav > section');
    if (scroller && typeof prefs.sidebarScrollTop === 'number' && prefs.sidebarScrollTop > 0) {
      scroller.scrollTop = prefs.sidebarScrollTop;
    }
  }

  function bindScrollSpy() {
    if (scrollCleanup) {
      scrollCleanup();
      scrollCleanup = null;
    }
    const prose = $('article.ox-article > #prose');
    if (!prose) return;
    const heads = $$('h1[id], h2[id], h3[id], h4[id]', prose);
    const onScroll = () => {
      const max = root.scrollHeight - window.innerHeight;
      const progress = $('.ox-progress');
      if (progress) {
        progress.value = max > 0 ? Math.min(1, window.scrollY / max) : 0;
      }
      if (!heads.length) return;
      let current = heads[0];
      for (const heading of heads) {
        if (heading.getBoundingClientRect().top < 120) {
          current = heading;
        }
      }
      if (window.scrollY < 40) {
        current = null;
      }
      $$('.ox-toc a').forEach((link) => {
        const match = Boolean(current) && link.getAttribute('href') === `#${current.id}`;
        if (match) {
          link.setAttribute('aria-current', 'true');
        } else {
          link.removeAttribute('aria-current');
        }
      });
    };
    window.addEventListener('scroll', onScroll, { passive: true });
    onScroll();
    scrollCleanup = () => window.removeEventListener('scroll', onScroll);
  }

  function enhanceCodeBlocks() {
    const prose = $('article.ox-article > #prose');
    if (!prose) return;
    $$('pre', prose).forEach((pre) => {
      if (pre.closest('.code-block, .ox-mermaid')) return;
      const code = pre.querySelector('code');
      if (!code) return;
      let btn = pre.querySelector(':scope > button.ox-code-copy');
      if (!(btn instanceof HTMLButtonElement)) {
        btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'btn ox-code-copy';
        btn.dataset.variant = 'outline';
        btn.dataset.size = 'xs';
        btn.textContent = 'Copy';
        btn.setAttribute('aria-label', 'Copy code');
        pre.appendChild(btn);
      }
      if (btn[COPY_BOUND]) return;
      btn[COPY_BOUND] = true;
      btn.addEventListener('click', async () => {
        try {
          await navigator.clipboard.writeText(code.textContent || '');
          btn.textContent = 'Copied';
          toast('Copied code');
          setTimeout(() => { btn.textContent = 'Copy'; }, 1600);
        } catch (_) {
          toast('Copy failed', 'Clipboard access was blocked by the browser.', 'error');
        }
      });
    });
  }

  function bindDialogFocusRestore() {
    const dialog = $('dialog#ox-cmdk-dialog');
    if (!dialog || dialog[FOCUS_BOUND]) return;
    dialog[FOCUS_BOUND] = true;
    dialog.addEventListener('close', () => {
      if (lastPaletteTrigger && lastPaletteTrigger.isConnected) {
        lastPaletteTrigger.focus({ preventScroll: true });
      }
      lastPaletteTrigger = null;
    });
  }

  function showServerFlash() {
    const flash = $('body > #ox-flash');
    if (!flash || flash[FLASH_SHOWN] || flash.dataset.oxShown === '1') return;
    flash[FLASH_SHOWN] = true;
    flash.dataset.oxShown = '1';
    const message = flash.dataset.message || '';
    const category = flash.dataset.category || 'success';
    if (message) {
      toast(message, '', category);
    }
  }

  function getLibraryRows() {
    return $$('#lib-rows tr[data-book-id]');
  }

  function setLibraryCursor(index) {
    const rows = getLibraryRows();
    rows.forEach((row) => row.removeAttribute('data-cursor'));
    if (!rows.length) {
      libraryCursorIndex = -1;
      return;
    }
    libraryCursorIndex = Math.max(0, Math.min(index, rows.length - 1));
    const active = rows[libraryCursorIndex];
    active.setAttribute('data-cursor', 'true');
    active.scrollIntoView({ block: 'nearest', behavior: 'instant' });
  }

  function applyLibraryHeader(payload) {
    if (!payload || typeof payload !== 'object') return;
    if (typeof payload.breadcrumb === 'string' && payload.breadcrumb) {
      const crumb = $('header.ox-top #crumb-title');
      if (crumb) crumb.textContent = payload.breadcrumb;
    }
    if (typeof payload.title === 'string' && payload.title) {
      document.title = payload.title;
    }
    const newUrl = typeof payload.new_url === 'string' ? payload.new_url : '';
    const newLabel = typeof payload.new_label === 'string' ? payload.new_label : '';
    $$('a[data-ox-new-href]').forEach((link) => {
      if (!(link instanceof HTMLAnchorElement)) return;
      if (!newUrl) {
        const fallbackHref = link.getAttribute('data-ox-fallback-href') || '';
        const fallbackLabel = link.getAttribute('data-ox-fallback-label') || 'Create';
        if (fallbackHref) {
          link.hidden = false;
          link.setAttribute('href', fallbackHref);
          if (link.hasAttribute('aria-label')) link.setAttribute('aria-label', fallbackLabel);
          if (link.hasAttribute('data-tooltip')) link.setAttribute('data-tooltip', fallbackLabel);
        } else {
          link.hidden = true;
        }
        return;
      }
      link.hidden = false;
      link.setAttribute('href', newUrl);
      if (newLabel) {
        if (link.hasAttribute('aria-label')) link.setAttribute('aria-label', newLabel);
        if (link.hasAttribute('data-tooltip')) link.setAttribute('data-tooltip', newLabel);
        const labelSpan = link.querySelector('[data-ox-new-label]');
        if (labelSpan) labelSpan.textContent = newLabel;
      }
    });
  }

  function syncLibraryHeaderFromDom() {
    const lib = document.querySelector('[data-ox-component="library"]');
    if (!(lib instanceof HTMLElement)) return;
    if (!lib.hasAttribute('data-ox-lib-crumb')) return;
    applyLibraryHeader({
      breadcrumb: lib.getAttribute('data-ox-lib-crumb') || '',
      title: lib.getAttribute('data-ox-lib-title') || '',
      new_url: lib.getAttribute('data-ox-lib-new-url') || '',
      new_label: lib.getAttribute('data-ox-lib-new-label') || '',
    });
  }

  function bindLibraryHeaderSync() {
    if (libraryObserver) {
      libraryObserver.disconnect();
      libraryObserver = null;
    }
    const lib = document.querySelector('[data-ox-component="library"]');
    if (!(lib instanceof HTMLElement)) return;
    syncLibraryHeaderFromDom();
    libraryObserver = new MutationObserver(() => syncLibraryHeaderFromDom());
    libraryObserver.observe(lib, {
      attributes: true,
      attributeFilter: [
        'data-ox-lib-crumb',
        'data-ox-lib-title',
        'data-ox-lib-new-url',
        'data-ox-lib-new-label',
      ],
    });
  }

  let inlineEditor;
  function loadMermaid() {
    return import(new URL('./mermaid.js', SHELL_URL));
  }

  function enhanceMermaid() {
    const diagrams = $$('#prose pre.ox-mermaid:not([data-ox-diagram])');
    for (const diagram of diagrams) {
      // Retain the source as a readable fallback.
      const code = diagram.querySelector('code')?.textContent ?? diagram.textContent;
      diagram.dataset.oxDiagram = 'pending';
      loadMermaid().then(({ renderMermaid }) => renderMermaid(code)).then((svg) => {
        if (!diagram.isConnected) return;
        const output = document.createElement('div');
        output.className = 'ox-mermaid-output';
        output.append(svg);
        diagram.after(output);
        diagram.hidden = true;
        diagram.dataset.oxDiagram = 'rendered';
      }).catch(() => { diagram.dataset.oxDiagram = 'failed'; });
    }
  }

  function stopInlineEditor(force = false) {
    const active = inlineEditor;
    if (!active) return true;
    if (!force && active.editor?.dirty() && !window.confirm('Leave without saving your latest changes?')) return false;
    inlineEditor = null;
    active.controller.abort();
    active.host.hidden = true;
    active.topbar.hidden = true;
    active.link.hidden = false;
    active.link.removeAttribute('aria-busy');
    active.prose.hidden = false;
    active.title.hidden = false;
    delete root.dataset.mode;
    document.querySelector('.ox-article')?.removeAttribute('data-ox-editing');
    if (!force) active.link.focus();
    return true;
  }

  function publishTagUrl(raw) {
    if (typeof raw !== 'string' || !raw.trim()) throw new Error('Incomplete publish response.');
    const url = new URL(raw, location.href);
    if (!['http:', 'https:'].includes(url.protocol) || url.origin !== location.origin
      || url.username || url.password || url.pathname.startsWith('//')) {
      throw new Error('Invalid publish tag URL.');
    }
    return raw.trim();
  }

  function tagLink(text, href) {
    const link = document.createElement('a');
    link.textContent = text;
    link.href = href;
    return link;
  }

  function updateReaderTags(meta, tags) {
    if (!meta) return;
    $$('[data-ox-reader-tag]', meta).forEach((badge) => badge.remove());
    if (!tags.length) return;
    const divider = document.createElement('span');
    divider.className = 'ox-vr';
    divider.dataset.oxReaderTag = '';
    meta.append(divider);
    for (const tag of tags) {
      const badge = tag.value ? document.createElement('span') : tagLink(tag.name, tag.url);
      badge.className = 'badge';
      badge.dataset.variant = 'secondary';
      badge.dataset.oxReaderTag = '';
      if (tag.value) badge.append(tagLink(tag.name, tag.nameUrl), ': ', tagLink(tag.value, tag.url));
      meta.append(badge);
    }
  }

  function updatePublishedPage(result) {
    const active = inlineEditor;
    if (!active) return;
    // Validate and parse before mutating the reader DOM so a malformed
    // acknowledgement can never leave a half-updated page.
    if (!result || typeof result.html !== 'string' || typeof result.name !== 'string'
      || typeof result.updated_relative !== 'string' || typeof result.page_url !== 'string'
      || !result.page_url.trim()
      || !Array.isArray(result.headings)
      || !result.headings.every((h) => h && typeof h.id === 'string' && typeof h.text === 'string')
      || !Array.isArray(result.backlinks) || !Array.isArray(result.tags)) {
      throw new Error('Incomplete publish response.');
    }
    const tags = result.tags.map((tag) => {
      if (!tag || typeof tag.name !== 'string' || typeof tag.value !== 'string') {
        throw new Error('Incomplete publish response.');
      }
      return { name: tag.name, value: tag.value, url: publishTagUrl(tag.url), nameUrl: publishTagUrl(tag.name_url) };
    });
    const backlinkKinds = new Set(['page', 'book', 'chapter', 'shelf']);
    const validatedBacklinks = [];
    for (const bl of result.backlinks) {
      if (!bl || typeof bl !== 'object' || Array.isArray(bl)
        || !Number.isSafeInteger(bl.id) || bl.id < 0
        || typeof bl.kind !== 'string' || !backlinkKinds.has(bl.kind)
        || typeof bl.name !== 'string'
        || typeof bl.book_name !== 'string'
        || typeof bl.url !== 'string' || !bl.url.trim()) {
        throw new Error('Incomplete publish response.');
      }
      const blUrl = new URL(bl.url.trim(), location.href);
      if ((blUrl.protocol !== 'http:' && blUrl.protocol !== 'https:')
        || blUrl.origin !== location.origin
        || blUrl.username
        || blUrl.password
        || !blUrl.pathname.startsWith('/')
        || blUrl.pathname.startsWith('//')) {
        throw new Error('Invalid publish backlink URL.');
      }
      validatedBacklinks.push({
        id: bl.id, kind: bl.kind, name: bl.name, book_name: bl.book_name, url: blUrl.href,
      });
    }
    const canonical = new URL(result.page_url.trim(), location.href);
    if ((canonical.protocol !== 'http:' && canonical.protocol !== 'https:')
      || canonical.origin !== location.origin
      || canonical.username
      || canonical.password
      || !canonical.pathname.startsWith('/')
      || canonical.pathname.startsWith('//')) {
      throw new Error('Invalid publish page URL.');
    }
    let safeAvatar = '';
    if (typeof result.author_name !== 'string'
      || typeof result.author_initials !== 'string'
      || typeof result.author_hue !== 'string'
      || typeof result.author_avatar !== 'string'
      || !/^(?:ox-avatar-hue-[0-5])?$/u.test(result.author_hue)) {
      throw new Error('Incomplete publish response.');
    }
    if (result.author_avatar) {
      const trimmed = result.author_avatar.trim();
      if (!trimmed || trimmed.startsWith('//') || trimmed.includes('\\') || /[\x00-\x1f\x7f]/u.test(trimmed)) {
        throw new Error('Invalid publish author avatar URL.');
      }
      const avatarUrl = new URL(trimmed, location.href);
      if (avatarUrl.protocol !== 'http:' && avatarUrl.protocol !== 'https:') {
        throw new Error('Invalid publish author avatar URL.');
      }
      safeAvatar = trimmed;
    }
    // This field is the server-rendered, purified viewer HTML. All other
    // API fields, including heading text, enter the DOM as plain text.
    const parsed = new DOMParser().parseFromString(result.html, 'text/html');
    active.prose.replaceChildren(...parsed.body.childNodes);
    const previousTitle = active.title.textContent;
    active.title.textContent = result.name;
    const head = active.title.closest('header.ox-head');
    const updated = head?.querySelector('#meta-edited') ?? null;
    if (updated) updated.textContent = `Updated ${result.updated_relative}`;
    const meta = updated?.parentElement ?? head?.querySelector('.ox-meta') ?? null;
    meta?.querySelector('.ox-who')?.remove();
    if (meta && result.author_name) {
      const who = document.createElement('span');
      who.className = 'ox-who';
      const avatar = document.createElement('span');
      avatar.className = result.author_hue ? `avatar ${result.author_hue}` : 'avatar';
      avatar.dataset.size = 'xs';
      avatar.setAttribute('data-hue', '');
      if (safeAvatar) {
        const img = document.createElement('img');
        img.setAttribute('src', safeAvatar);
        img.alt = '';
        img.className = 'ox-avatar-img';
        avatar.append(img);
      } else {
        const initials = document.createElement('span');
        initials.textContent = result.author_initials;
        avatar.append(initials);
      }
      who.append(avatar, ' ', result.author_name);
      if (updated && updated.parentElement === meta) meta.insertBefore(who, updated);
      else meta.prepend(who);
    }
    updateReaderTags(meta, tags);
    const crumb = $('header.ox-top #crumb-title');
    if (crumb) crumb.textContent = result.name;
    const rail = $('.ox-doc > aside.ox-rail');
    const drawer = $('dialog#toc-panel');
    ensureUniqueDrawerTabIds(drawer, active.prose);
    const tocContainers = [
      rail?.querySelector('[data-ox-editor-rail-toc]'),
      drawer?.querySelector('[data-ox-toc-panel="1"]'),
    ].filter(Boolean);
    for (const container of tocContainers) {
      const isRail = container.hasAttribute('data-ox-editor-rail-toc');
      container.querySelector('.ox-toc, .ox-muted')?.remove();
      if (!result.headings.length && !isRail) {
        const empty = document.createElement('p');
        empty.className = 'ox-muted';
        empty.textContent = 'No headings on this page.';
        container.append(empty);
      } else {
        const list = document.createElement('ul');
        list.className = 'ox-toc';
        for (const heading of result.headings) {
          const item = document.createElement('li');
          const link = document.createElement('a');
          link.setAttribute('href', `#${heading.id}`);
          link.textContent = heading.text;
          item.append(link);
          list.append(item);
        }
        container.append(list);
      }
      if (isRail) container.hidden = !result.headings.length;
    }
    const railBacklinks = rail?.querySelector('[data-ox-rail-backlinks]') ?? null;
    const canNavBacklinks = railBacklinks?.dataset.oxCanNavigate === '1';
    const buildBacklinksNode = () => {
      if (!validatedBacklinks.length) {
        const empty = document.createElement('p');
        empty.className = 'ox-muted';
        empty.textContent = 'No pages link here yet.';
        return empty;
      }
      const list = document.createElement('ul');
      list.className = 'ox-backlinks';
      for (const bl of validatedBacklinks) {
        const li = document.createElement('li');
        const link = document.createElement('a');
        link.href = bl.url;
        link.dataset.oxPreviewKind = bl.kind;
        link.dataset.oxPreviewId = String(bl.id);
        if (canNavBacklinks) link.setAttribute('wire:navigate', '');
        const titleEl = document.createElement('b');
        titleEl.textContent = bl.name;
        link.append(titleEl);
        if (bl.book_name) {
          const bookEl = document.createElement('span');
          bookEl.textContent = bl.book_name;
          link.append(bookEl);
        }
        li.append(link);
        list.append(li);
      }
      return list;
    };
    const basePath = canonical.pathname.replace(/\/+$/u, '');
    const refUrl = new URL(canonical.href);
    refUrl.pathname = `${basePath}/references`;
    refUrl.search = '';
    refUrl.hash = '';
    if (railBacklinks) {
      const countEl = railBacklinks.querySelector('h2 .ox-count');
      if (countEl) countEl.textContent = String(validatedBacklinks.length);
      railBacklinks.querySelector('.ox-backlinks, .ox-muted')?.remove();
      const anchorBefore = railBacklinks.querySelector('details.ox-local-graph, .ox-raillink');
      if (anchorBefore) railBacklinks.insertBefore(buildBacklinksNode(), anchorBefore);
      else railBacklinks.append(buildBacklinksNode());
      const refLink = railBacklinks.querySelector('.ox-raillink');
      if (refLink instanceof HTMLAnchorElement) {
        if (validatedBacklinks.length > 0) refLink.href = refUrl.href;
        else refLink.removeAttribute('href');
        const refCount = refLink.querySelector('[data-ox-ref-count]');
        if (refCount) refCount.textContent = String(validatedBacklinks.length);
        refLink.hidden = validatedBacklinks.length === 0;
      }
    }
    const mobileBacklinksTab = drawer?.querySelector('[data-ox-toc-tab="2"]') ?? null;
    if (mobileBacklinksTab) mobileBacklinksTab.textContent = `Backlinks · ${validatedBacklinks.length}`;
    const mobileBacklinksPanel = drawer?.querySelector('[data-ox-toc-panel="2"]') ?? null;
    if (mobileBacklinksPanel) {
      mobileBacklinksPanel.querySelector('.ox-backlinks, .ox-muted')?.remove();
      const graphEl = mobileBacklinksPanel.querySelector('details.ox-local-graph');
      if (graphEl) mobileBacklinksPanel.insertBefore(buildBacklinksNode(), graphEl);
      else mobileBacklinksPanel.append(buildBacklinksNode());
    }
    if (canonical.origin === location.origin && canonical.pathname !== location.pathname) {
      history.replaceState(history.state, '', canonical);
      const editUrl = new URL(canonical.href);
      editUrl.pathname = `${basePath}/edit`;
      editUrl.search = '';
      editUrl.hash = '';
      active.link.href = editUrl.href;
    }
    document.title = document.title.startsWith(previousTitle)
      ? result.name + document.title.slice(previousTitle.length) : result.name;
    stopInlineEditor(true);
    for (const target of $$('[data-ox-component="cmd-palette"], [data-ox-component="page-menu"], [data-ox-component="nav-tree"]')) {
      if (!target.closest('#prose')) target.dispatchEvent(new CustomEvent('oxshelf:page-published'));
    }
    window.dispatchEvent(new CustomEvent('oxshelf:page-published'));
    active.link.focus();
    bindScrollSpy();
    enhanceCodeBlocks();
    enhanceMermaid();
  }

  async function beginInlineEditor(link) {
    const host = $('article.ox-article > #ox-editor-host');
    const topbar = $('header.ox-top #ox-editor-topbar');
    const title = $('article.ox-article > header.ox-head > #title');
    const prose = $('article.ox-article > #prose');
    if (!host || !topbar || !SHELL_URL || !title || !prose || !/^\d+$/.test(host.dataset.pageId)) {
      location.assign(link.href);
      return;
    }
    if (inlineEditor) return;
    const fullPage = host.hasAttribute('data-auto-open');
    const finish = () => { if (stopInlineEditor() && fullPage) location.assign(link.href); };
    const active = { controller: new AbortController(), link, host, topbar, title, prose, finish, navigating: false, navSeq: null };
    inlineEditor = active;
    link.setAttribute('aria-busy', 'true');
    try {
      const { mountEditor } = await import(new URL('./editor.js', SHELL_URL));
      if (active.controller.signal.aborted) return;
      topbar.textContent = 'Loading editor…';
      host.hidden = topbar.hidden = false;
      link.hidden = title.hidden = prose.hidden = true;
      root.dataset.mode = 'edit';
      document.querySelector('.ox-article')?.setAttribute('data-ox-editing', '');
      active.editor = await mountEditor({
        host, topbar, nonce: PAGE_NONCE, signal: active.controller.signal, initialMode: host.dataset.initialMode, editorVariant: host.dataset.editorVariant,
        csrf: $('meta[name="csrf-token"]')?.content ?? '',
        endpoint: new URL(`../ajax/pages/${host.dataset.pageId}/doc`, SHELL_URL).href,
        pickers: new URL('../ajax/editor', SHELL_URL).href,
        loadMermaid,
        onFinish: finish,
        onPublish: fullPage ? (result) => {
          stopInlineEditor(true);
          location.assign(result.page_url);
        } : updatePublishedPage,
        onDiscardPage: fullPage ? () => {
          stopInlineEditor(true);
          location.assign(link.href);
        } : undefined,
      });
      if (active.navigating && inlineEditor === active) {
        active.editor.setNavigating?.(true);
      }
    } catch (error) {
      if (active.controller.signal.aborted) return;
      stopInlineEditor(true);
      toast('Could not open inline editor', error.message || 'Use Shift-click to open the full-page editor.', 'error');
      link.focus();
    }
  }

  window.addEventListener('beforeunload', (event) => {
    if (!inlineEditor?.editor?.dirty()) return;
    event.preventDefault();
    event.returnValue = '';
  });
  document.addEventListener('livewire:navigate', (event) => {
    if (inlineEditor?.editor?.dirty() && !window.confirm('Leave without saving your latest changes?')) {
      event.preventDefault();
    }
  });
  document.addEventListener('livewire:navigating', () => stopInlineEditor(true));

  function removeUnusedNavigationStyle() {
    // Oxwire eagerly installs NProgress CSS even when disabled by the shell.
    // Leaving it in the document would put a nonced style in history snapshots.
    if (!document.body?.hasAttribute('data-no-progress-bar')) return;
    for (const style of $$('head > style')) {
      if (style.hasAttribute('data-livewire-style')
          || (style.textContent.startsWith('/* Make clicks pass-through */')
            && style.textContent.includes('#nprogress .bar'))) style.remove();
    }
  }

  function bootPage() {
    removeUnusedNavigationStyle();
    libraryCursorIndex = -1;
    const prefs = readUiPrefs();
    setWide(Boolean(prefs.wide));
    restoreSidebarUi();
    bindScrollSpy();
    enhanceCodeBlocks();
    enhanceMermaid();
    bindDialogFocusRestore();
    bindLibraryHeaderSync();
    showServerFlash();
    const returnLink = $('header.ox-top a#ox-editor-return[href]');
    const autoHost = $('article.ox-article > #ox-editor-host[data-auto-open]');
    if (returnLink && autoHost && !inlineEditor) void beginInlineEditor(returnLink);
    const create = $('#ox-create-draft[data-auto-start]');
    if (create && !create.dataset.submitted) {
      create.dataset.submitted = 'true';
      create.requestSubmit(create.querySelector('[name="save_draft"]'));
    }
  }

  const actions = {
    sidebar: () => {
      const sidebar = $('aside#sidebar');
      if (sidebar && typeof sidebar.toggle === 'function') {
        sidebar.toggle();
      } else if (sidebar) {
        const hidden = sidebar.getAttribute('aria-hidden') === 'true';
        sidebar.setAttribute('aria-hidden', hidden ? 'false' : 'true');
      }
      setTimeout(saveSidebarUi, 0);
    },
    palette: () => openPalette(),
    theme: () => { toggleDarkMode(); },
    wide: () => setWide(!root.hasAttribute('data-wide')),
    toc: () => openToc(1),
    goto: (trigger) => {
      const targetId = trigger?.dataset?.target;
      const dialog = $('dialog#ox-cmdk-dialog');
      if (dialog instanceof HTMLDialogElement && dialog.open) dialog.close();
      if (!targetId) return;
      const heading = findProseHeading(targetId);
      if (heading) {
        heading.scrollIntoView({ behavior: 'instant', block: 'start' });
      }
    },
    copylink: async () => {
      const url = window.location.href;
      try {
        await navigator.clipboard.writeText(url);
        toast('Link copied', url);
      } catch (_) {
        toast('Copy failed', 'Clipboard access was blocked by the browser.', 'error');
      }
    },
    edit: () => {
      const editLink = document.querySelector('a[data-ox-edit-href]');
      if (editLink instanceof HTMLAnchorElement) {
        void beginInlineEditor(editLink);
      }
    },
    new: () => {
      const newLink = document.querySelector('a[data-ox-new-href]:not([hidden])');
      if (newLink instanceof HTMLAnchorElement) {
        window.location.assign(newLink.href);
      }
    },
  };

  async function paginateReaderAttachments(link, section) {
    if (section.getAttribute('aria-busy') === 'true') return;
    const list = $('.ox-panel-list', section);
    const status = $('output', section);
    const target = new URL(link.href);
    const page = Number(target.searchParams.get('attachments_page'));
    section.setAttribute('aria-busy', 'true');
    status.textContent = 'Loading attachments…';
    try {
      const endpoint = new URL(section.dataset.endpoint, location.href);
      endpoint.searchParams.set('page', String(page));
      const response = await fetch(endpoint, { cache: 'no-store', headers: { Accept: 'application/json' } });
      if (!response.ok) throw new Error('Attachment list unavailable.');
      const result = await response.json();
      if (!section.isConnected) return;
      if (result.page !== page || typeof result.has_more !== 'boolean'
        || !Array.isArray(result.attachments) || result.attachments.length > 25) {
        throw new Error('Invalid attachment list.');
      }
      const allowedAttachmentProtocols = new Set([
        'http:', 'https:', 'mailto:', 'tel:', 'sftp:', 'ftp:', 'nntp:', 'news:',
      ]);
      const rows = result.attachments.map(({ name, url }) => {
        if (typeof name !== 'string' || typeof url !== 'string') throw new Error('Invalid attachment.');
        if (/\p{Cc}/u.test(url)) throw new Error('Invalid attachment link.');
        const cleanUrl = url.trim();
        if (!cleanUrl || cleanUrl.startsWith('//') || cleanUrl.includes('\\')) {
          throw new Error('Invalid attachment link.');
        }
        const href = new URL(cleanUrl, location.href);
        if (!allowedAttachmentProtocols.has(href.protocol) || href.username || href.password) {
          throw new Error('Invalid attachment link.');
        }
        const item = document.createElement('li');
        const anchor = tagLink('', cleanUrl);
        anchor.rel = 'noopener';
        const label = document.createElement('b');
        label.textContent = name;
        anchor.append(label);
        item.append(anchor);
        return item;
      });
      list.replaceChildren(...rows);
      for (const step of $$('[data-attachment-step]', section)) {
        const previous = step.dataset.attachmentStep === '-1';
        const show = previous ? page > 1 : result.has_more;
        step.hidden = !show;
        if (show) {
          const href = new URL(target);
          href.searchParams.set('attachments_page', String(page + (previous ? -1 : 1)));
          step.href = href.href;
        } else step.removeAttribute('href');
      }
      status.textContent = rows.length ? `Attachment page ${page}` : 'No attachments on this page';
      if (link.hidden) $('a[data-attachment-step]:not([hidden])', section)?.focus();
      const current = new URL(location.href);
      current.searchParams.set('attachments_page', String(page));
      history.replaceState(history.state, '', current);
    } catch (error) {
      status.textContent = 'Could not load attachments. Try again.';
    } finally {
      section.removeAttribute('aria-busy');
    }
  }

  document.addEventListener('click', (event) => {
    const target = event.target instanceof Element ? event.target : null;
    if (!target) return;

    const attachmentPage = target.closest('a[data-attachment-step][href]');
    const readerAttachments = $('article.ox-article > section#ox-reader-attachments[data-endpoint]');
    if (attachmentPage && readerAttachments?.contains(attachmentPage) && event.button === 0
      && !event.defaultPrevented && !event.ctrlKey && !event.metaKey && !event.shiftKey && !event.altKey) {
      event.preventDefault();
      void paginateReaderAttachments(attachmentPage, readerAttachments);
      return;
    }

    const media = target.closest('[data-ox-media-open]');
    const dialog = $('[data-ox-media-manager] > dialog.ox-media-dialog');
    if (media && dialog instanceof HTMLDialogElement && !dialog.closest('#prose') && !media.closest('#prose')) {
      if (!dialog.open) dialog.showModal();
      const tabs = dialog.querySelectorAll('button[aria-pressed]');
      tabs[media.dataset.oxMediaOpen === 'attachments' ? 1 : 0]?.click();
      return;
    }
    const image = target.closest('[data-ox-insert-image]');
    if (image && dialog instanceof HTMLDialogElement && !dialog.closest('#prose') && dialog.contains(image)) {
      dialog.close();
      window.dispatchEvent(new CustomEvent('oxshelf:insert-image', {
        detail: { src: image.dataset.oxInsertImage, alt: image.dataset.alt },
      }));
      return;
    }
    const drawerTab = target.closest('dialog#toc-panel #toc-tabs [role="tab"]');
    if (drawerTab instanceof HTMLElement) {
      selectDrawerTab(drawerTab.closest('#toc-tabs'), drawerTab);
      return;
    }

    const edit = target.closest('a[data-ox-edit-href]');
    if (edit && $('article.ox-article > #ox-editor-host') && event.button === 0 && !event.shiftKey && !event.altKey && !event.metaKey && !event.ctrlKey) {
      event.preventDefault();
      void beginInlineEditor(edit);
      return;
    }

    const tocLink = target.closest('dialog#toc-panel .ox-toc a, dialog#toc-panel .ox-backlinks a');
    if (tocLink) {
      const panel = tocLink.closest('dialog#toc-panel');
      if (panel instanceof HTMLDialogElement && panel.open) panel.close();
      const href = tocLink.getAttribute('href') || '';
      if (href.startsWith('#')) {
        const heading = findProseHeading(href.slice(1));
        if (heading) {
          event.preventDefault();
          heading.scrollIntoView({ behavior: 'instant', block: 'start' });
        }
      }
      return;
    }

    const railToc = target.closest('.ox-rail .ox-toc a');
    if (railToc) {
      const href = railToc.getAttribute('href') || '';
      if (href.startsWith('#')) {
        const heading = findProseHeading(href.slice(1));
        if (heading) {
          event.preventDefault();
          heading.scrollIntoView({ behavior: 'instant', block: 'start' });
        }
      }
      return;
    }

    const actionEl = target.closest('[data-ox]');
    if (actionEl) {
      const name = actionEl.dataset.ox;
      if (name && Object.prototype.hasOwnProperty.call(actions, name)) {
        if (actionEl.tagName !== 'A') {
          event.preventDefault();
        }
        actions[name](actionEl);
      }
    }
  });

  document.addEventListener('keydown', (event) => {
    const activeDrawerTab = event.target instanceof Element
      ? event.target.closest('dialog#toc-panel #toc-tabs [role="tab"]')
      : null;
    if (activeDrawerTab instanceof HTMLElement) {
      const tabsRoot = activeDrawerTab.closest('#toc-tabs');
      const tabs = tabsRoot ? [...tabsRoot.querySelectorAll('[role="tablist"] [role="tab"]')] : [];
      const index = tabs.indexOf(activeDrawerTab);
      if (index !== -1) {
        let next = null;
        if (event.key === 'ArrowRight') next = tabs[(index + 1) % tabs.length];
        else if (event.key === 'ArrowLeft') next = tabs[(index - 1 + tabs.length) % tabs.length];
        else if (event.key === 'Home') next = tabs[0];
        else if (event.key === 'End') next = tabs[tabs.length - 1];
        if (next) {
          event.preventDefault();
          selectDrawerTab(tabsRoot, next, true);
          return;
        }
      }
    }

    const mod = event.metaKey || event.ctrlKey;
    const key = event.key.toLowerCase();

    if (inlineEditor && !document.querySelector('dialog[open]')) {
      if (key === 'escape' && !event.defaultPrevented) {
        event.preventDefault();
        inlineEditor.finish();
        return;
      }
      if (mod && key === 'enter' && !event.defaultPrevented && !event.isComposing && inlineEditor.editor) {
        event.preventDefault();
        void inlineEditor.editor.publish();
        return;
      }
    }

    if (mod && key === 'k' && !document.querySelector('.ox-edit-dialog[open]')) {
      event.preventDefault();
      openPalette();
      return;
    }

    if (mod || event.altKey) return;
    const origin = event.composedPath()[0];
    const target = origin instanceof Element ? origin : null;
    if (target && target.closest('input, textarea, select, [contenteditable="true"], dialog[open]')) {
      return;
    }

    if (key === '/') {
      event.preventDefault();
      openPalette();
      return;
    }
    if (key === '[') {
      event.preventDefault();
      actions.sidebar();
      return;
    }
    if (key === 'd') {
      event.preventDefault();
      actions.theme();
      return;
    }
    if (key === 'w' && $('article.ox-article > #prose')) {
      event.preventDefault();
      actions.wide();
      return;
    }
    if (key === 'e' && document.querySelector('a[data-ox-edit-href]')) {
      event.preventDefault();
      actions.edit();
      return;
    }
    if (key === 'c' && document.querySelector('a[data-ox-new-href]:not([hidden])')) {
      event.preventDefault();
      actions.new();
      return;
    }
    if (key === 'f') {
      const filterInput = document.getElementById('lib-q');
      if (filterInput instanceof HTMLInputElement) {
        event.preventDefault();
        filterInput.focus();
        filterInput.select();
      }
      return;
    }
    if (key === 'g') {
      const altView = document.querySelector('[data-ox-lib-view][aria-pressed="false"]');
      if (altView instanceof HTMLButtonElement) {
        event.preventDefault();
        altView.click();
      }
      return;
    }

    const rows = getLibraryRows();
    if (rows.length) {
      if (key === 'j') {
        event.preventDefault();
        setLibraryCursor(libraryCursorIndex < 0 ? 0 : libraryCursorIndex + 1);
        return;
      }
      if (key === 'k') {
        event.preventDefault();
        setLibraryCursor(libraryCursorIndex <= 0 ? 0 : libraryCursorIndex - 1);
        return;
      }
      if (key === 'x' && libraryCursorIndex >= 0 && rows[libraryCursorIndex]) {
        event.preventDefault();
        const checkbox = rows[libraryCursorIndex].querySelector('input[type="checkbox"]');
        if (checkbox instanceof HTMLInputElement) {
          checkbox.click();
        }
        return;
      }
      if (event.key === 'Enter' && libraryCursorIndex >= 0 && rows[libraryCursorIndex]) {
        const link = rows[libraryCursorIndex].querySelector('a[href]');
        if (link instanceof HTMLAnchorElement) {
          event.preventDefault();
          link.click();
        }
      }
    }
  });

  window.addEventListener('toast', (event) => {
    const raw = event.detail;
    const payload = Array.isArray(raw) ? raw[0] : raw;
    if (!payload || typeof payload !== 'object') return;
    const title = typeof payload.title === 'string' ? payload.title : '';
    const description = typeof payload.description === 'string' ? payload.description : '';
    const category = typeof payload.category === 'string' ? payload.category : 'success';
    if (title) {
      toast(title, description, category);
    }
  });

  window.addEventListener('ox-library-tab', (event) => {
    const raw = event.detail;
    const payload = Array.isArray(raw) ? raw[0] : raw;
    applyLibraryHeader(payload);
  });

  document.addEventListener('livewire:navigate', (event) => {
    if (event.defaultPrevented) return;
    removeUnusedNavigationStyle();
    saveSidebarUi();
    activeNavigateSeq += 1;
    if (inlineEditor) {
      inlineEditor.navigating = true;
      inlineEditor.navSeq = activeNavigateSeq;
      inlineEditor.editor?.setNavigating?.(true);
    }
    if (!event.detail?.cached && event.detail?.url?.href) {
      const href = event.detail.url.href;
      const key = withoutHash(href);
      clearSupersededRetry(key);
      const existing = inFlightNavFetches.get(key);
      if (existing && existing.size > 0) {
        existing.forEach((entry) => {
          entry.boundSeq = activeNavigateSeq;
          entry.requestedHref = href;
        });
        pendingNavigate = null;
      } else {
        pendingNavigate = { seq: activeNavigateSeq, href, key };
      }
    } else {
      pendingNavigate = null;
    }
  });
  document.addEventListener('livewire:navigated', () => {
    pendingNavigate = null;
    lastDocumentId = window.history.state?.alpine?.documentId ?? null;
    bootPage();
  });
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', bootPage);
  } else {
    bootPage();
  }
})();

/* Permission-checked graph tools. API strings enter the document as text only. */
(() => {
  if (window.__oxGraphToolsReady) return;
  window.__oxGraphToolsReady = true;

  const selector = 'a[data-ox-preview-kind][data-ox-preview-id]';
  const kinds = new Set(['page', 'book', 'chapter', 'shelf']);
  const statuses = new Map([
    ['verified', 'Verified'], ['in_review', 'In review'], ['outdated', 'Outdated'], ['draft', 'Draft'],
  ]);
  const cache = new Map();
  const graphRequests = new Map();
  let active;
  let timer;
  let request;
  let popover;

  function element(tag, value) {
    const node = document.createElement(tag);
    if (typeof value === 'string') node.textContent = value;
    return node;
  }

  function dismiss() {
    clearTimeout(timer);
    request?.abort();
    request = null;
    if (popover) {
      const remaining = (active.getAttribute('aria-describedby') ?? '').split(/\s+/)
        .filter((id) => id && id !== popover.id);
      if (remaining.length) active.setAttribute('aria-describedby', remaining.join(' '));
      else active.removeAttribute('aria-describedby');
      popover.remove();
      popover = null;
    }
    active = null;
  }

  function previewRelativeTime(data) {
    const seconds = (Date.parse(data.updated_at) - Date.now()) / 1000;
    if (!Number.isFinite(seconds)) return data.updated_relative;
    try {
      const format = new Intl.RelativeTimeFormat(document.documentElement.lang || 'en', { numeric: 'auto' });
      const magnitude = Math.abs(seconds);
      const [unit, width] = [
        ['year', 31536000], ['month', 2592000], ['week', 604800],
        ['day', 86400], ['hour', 3600], ['minute', 60], ['second', 1],
      ].find(([, width]) => magnitude >= width) || ['second', 1];
      return format.format(Math.trunc(seconds / width), unit);
    } catch {
      return data.updated_relative;
    }
  }

  function showPreview(anchor, data) {
    if (!anchor.isConnected) return;
    const card = element('div');
    let previewId = 'ox-hover-preview';
    let suffix = 2;
    while (document.getElementById(previewId)) {
      previewId = `ox-hover-preview-${suffix}`;
      suffix += 1;
    }
    card.id = previewId;
    card.className = 'ox-hover-preview';
    card.setAttribute('role', 'tooltip');
    const crumbs = data.breadcrumbs.map((crumb) => crumb.label).join(' › ');
    if (crumbs) card.append(element('small', crumbs));
    card.append(element('strong', data.title));
    if (data.excerpt) card.append(element('p', data.excerpt));
    const status = statuses.get(data.status);
    const relative = previewRelativeTime(data);
    if (status || relative) {
      card.append(element('small', [status, relative].filter(Boolean).join(' · ')));
    }
    document.body.append(card);
    const rect = anchor.getBoundingClientRect();
    const left = Math.max(8, Math.min(rect.left, window.innerWidth - card.offsetWidth - 8));
    const top = rect.bottom + card.offsetHeight + 8 < window.innerHeight
      ? rect.bottom + 8 : Math.max(8, rect.top - card.offsetHeight - 8);
    card.style.left = `${left}px`;
    card.style.top = `${top}px`;
    const describedBy = anchor.getAttribute('aria-describedby');
    anchor.setAttribute('aria-describedby', [describedBy, card.id].filter(Boolean).join(' '));
    popover = card;
  }

  function schedule(anchor) {
    if (active === anchor) return;
    dismiss();
    const { oxPreviewKind: kind, oxPreviewId: id } = anchor.dataset;
    const base = document.querySelector('meta[name="ox-hover-preview"]')?.content;
    if (!base || !kinds.has(kind) || !/^\d+$/.test(id)) return;
    active = anchor;
    const key = `${base}${kind}/${id}`;
    timer = setTimeout(async () => {
      const controller = new AbortController();
      request = controller;
      const saved = cache.get(key);
      try {
        const response = await fetch(key, {
          cache: 'no-store', signal: controller.signal,
          headers: saved?.etag ? { 'If-None-Match': saved.etag } : {},
        });
        if (controller.signal.aborted) return;
        if (response.status === 304 && saved) {
          showPreview(anchor, saved.data);
        } else if (response.ok) {
          const data = await response.json();
          if (controller.signal.aborted) return;
          if (!cache.has(key) && cache.size >= 128) cache.delete(cache.keys().next().value);
          cache.set(key, { etag: response.headers.get('etag'), data });
          showPreview(anchor, data);
        } else {
          cache.delete(key);
          dismiss();
        }
      } catch {
        if (!controller.signal.aborted) {
          cache.delete(key);
          dismiss();
        }
      }
    }, 220);
  }

  function previewAnchor(event) {
    return event.target instanceof Element ? event.target.closest(selector) : null;
  }
  document.addEventListener('pointerover', (event) => {
    const anchor = previewAnchor(event);
    if (anchor && event.pointerType !== 'touch') schedule(anchor);
  });
  document.addEventListener('pointerout', (event) => {
    if (active && previewAnchor(event) === active && !active.contains(event.relatedTarget)
        && document.activeElement !== active) dismiss();
  });
  document.addEventListener('focusin', (event) => {
    const anchor = previewAnchor(event);
    if (anchor) schedule(anchor);
  });
  document.addEventListener('focusout', (event) => {
    if (active && previewAnchor(event) === active && !active.contains(event.relatedTarget)) dismiss();
  });
  document.addEventListener('keydown', (event) => { if (event.key === 'Escape') dismiss(); });
  window.addEventListener('resize', dismiss);
  window.addEventListener('scroll', dismiss, { capture: true, passive: true });

  function renderGraph(output, data) {
    const key = (kind, id) => `${kind}:${id}`;
    const nodes = new Map();
    const list = element('ul');
    for (const node of data.nodes) {
      // The endpoint emits mount-relative URLs. Validate again before assigning href.
      if (typeof node.url !== 'string' || !node.url.startsWith('/')) continue;
      const url = new URL(node.url, location.origin);
      if (url.origin !== location.origin) continue;
      nodes.set(key(node.kind, node.id), node);
      const li = element('li');
      const anchor = element('a', node.title);
      anchor.href = url.href;
      anchor.dataset.oxPreviewKind = node.kind;
      anchor.dataset.oxPreviewId = node.id;
      li.append(anchor);
      list.append(li);
    }
    const links = element('ul');
    for (const edge of data.edges) {
      const from = nodes.get(key(edge.from_kind, edge.from_id));
      const to = nodes.get(key(edge.to_kind, edge.to_id));
      if (from && to) links.append(element('li', `${from.title} → ${to.title}`));
    }
    const count = data.edges.length;
    output.replaceChildren(element('small', `${count} ${count === 1 ? 'link' : 'links'} within ${data.hops} steps`), list, links);
  }

  async function loadGraph(target) {
    graphRequests.get(target)?.abort();
    if (!target.open) {
      graphRequests.delete(target);
      return;
    }
    const output = target.querySelector('[data-ox-graph-result]');
    if (!output) return;
    output.textContent = 'Loading graph…';
    const controller = new AbortController();
    graphRequests.set(target, controller);
    try {
      const response = await fetch(target.dataset.oxGraph, { signal: controller.signal, cache: 'no-store' });
      if (!response.ok) throw new Error('Graph unavailable');
      const data = await response.json();
      if (!controller.signal.aborted && target.isConnected) renderGraph(output, data);
    } catch {
      if (!controller.signal.aborted) output.textContent = 'The local graph is unavailable.';
    } finally {
      if (graphRequests.get(target) === controller) graphRequests.delete(target);
    }
  }

  document.addEventListener('toggle', ({ target }) => {
    if (!(target instanceof HTMLDetailsElement) || !target.matches('[data-ox-graph]') || target.closest('#prose')) return;
    void loadGraph(target);
  }, true);

  window.addEventListener('oxshelf:page-published', () => {
    dismiss();
    cache.clear();
    for (const graph of document.querySelectorAll('details[data-ox-graph][open]')) {
      if (!graph.closest('#prose')) void loadGraph(graph);
    }
  });

  function reset() {
    dismiss();
    for (const pending of graphRequests.values()) pending.abort();
    graphRequests.clear();
  }
  document.addEventListener('livewire:navigate', reset);
  window.addEventListener('popstate', reset);
})();

/* Delegated, CSP-safe controls for server-rendered settings and account forms. */
(() => {
  const selector = (ref) => `[refs~="${ref}"]`;
  const ref = (root, name) => root?.querySelector(selector(name));
  const all = (root, query) => Array.from(root.querySelectorAll(query));
  const root = document.body;
  if (!root.classList.contains('ox-form-shell')) return;
  const mount = new URL('../', document.currentScript.src);
  const local = (path) => new URL(path.replace(/^\//, ''), mount);
  const formError = (inside, message) => {
    let output = inside.querySelector('[data-ox-form-error]');
    if (!output) {
      output = document.createElement('p');
      output.dataset.oxFormError = '';
      output.setAttribute('role', 'alert');
      output.className = 'text-neg';
      inside.append(output);
    }
    output.textContent = message;
  };
  const fragment = async (url, signal) => {
    const response = await fetch(url, { signal, redirect: 'error' });
    if (!response.ok) throw new Error('The requested options could not be loaded.');
    return new DOMParser().parseFromString(await response.text(), 'text/html').body;
  };

  function dropdown(toggle, open) {
    const menu = ref(toggle.parentElement.closest('[component=dropdown], [components~=dropdown]'), 'dropdown@menu');
    if (!menu) return;
    if (open === undefined) open = toggle.getAttribute('aria-expanded') !== 'true';
    toggle.setAttribute('aria-expanded', String(open));
    menu.toggleAttribute('data-open', open);
    if (open) {
      const search = ref(menu, 'dropdown-search@searchInput');
      if (search) { search.focus(); search.dispatchEvent(new Event('input', { bubbles: true })); }
    }
  }

  function tab(button) {
    const group = button.closest('[role=tablist]');
    if (!group) return;
    for (const other of all(group, '[role=tab]')) {
      other.setAttribute('aria-selected', String(other === button));
      const panel = document.getElementById(other.getAttribute('aria-controls'));
      if (panel) panel.hidden = other !== button;
    }
  }

  let rowSeq = 0;
  function addRow(group) {
    const model = ref(group, 'add-remove-rows@model');
    if (!model) return;
    const clone = model.cloneNode(true);
    clone.removeAttribute('refs');
    clone.removeAttribute('id');
    clone.classList.remove('hidden');
    const key = `new-${++rowSeq}`;
    for (const input of all(clone, 'input, select, textarea')) {
      input.name = input.name.replaceAll('randrowid', key);
      input.value = '';
      input.removeAttribute('id');
      input.disabled = false;
    }
    model.before(clone);
    clone.querySelector('input, select, textarea')?.focus();
  }

  function checkboxes(box, control) {
    let fields = all(box, 'input[type=checkbox]:not(:disabled)');
    if (control.matches(selector('permissions-table@toggle-row'))) {
      const row = control.closest('.item-list-row');
      if (row) fields = all(row, 'input[type=checkbox]:not(:disabled)');
    } else if (control.matches(selector('permissions-table@toggle-column'))) {
      const index = Array.prototype.indexOf.call(control.parentElement.children, control);
      fields = all(box, '.item-list-row').flatMap((row) =>
        row.children[index] ? all(row.children[index], 'input[type=checkbox]:not(:disabled)') : []);
    }
    const next = fields.some((input) => !input.checked);
    fields.forEach((input) => { input.checked = next; input.dispatchEvent(new Event('change', { bubbles: true })); });
  }

  function move(row, direction) {
    if (direction === 'up' && row.previousElementSibling) row.previousElementSibling.before(row);
    if (direction === 'down' && row.nextElementSibling) row.nextElementSibling.after(row);
  }

  function order(list, by) {
    const rows = all(list, ':scope > li[data-id]');
    const compare = (a, b) => {
      if (by === 'name') return a.dataset.name.localeCompare(b.dataset.name, undefined, { numeric: true });
      if (by === 'created' || by === 'updated') return Number(a.dataset[by]) - Number(b.dataset[by]);
      if (by === 'chaptersFirst' || by === 'chaptersLast') {
        return (Number(a.dataset.type === 'chapter') - Number(b.dataset.type === 'chapter'))
          * (by === 'chaptersFirst' ? -1 : 1);
      }
      return 0;
    };
    list.append(...rows.sort(compare));
  }

  function sortMove(row, action) {
    if (action === 'up' || action === 'down') { move(row, action); return; }
    const box = row.closest('.sort-box');
    const main = box.querySelector('.sortable-page-list');
    const chapter = row.parentElement.closest('li[data-type=chapter]');
    if (action === 'book_start') main.prepend(row);
    if (action === 'book_end') main.append(row);
    if (action === 'before_chapter') chapter?.before(row);
    if (action === 'after_chapter') chapter?.after(row);
    if (row.dataset.type === 'page' && (action === 'prev_chapter' || action === 'next_chapter')) {
      const hierarchy = all(main, ':scope > li');
      const from = hierarchy.indexOf(chapter ?? row);
      const toward = action === 'prev_chapter' ? hierarchy.slice(0, from).reverse() : hierarchy.slice(from + 1);
      toward.find((candidate) => candidate.dataset.type === 'chapter')?.querySelector('ul').append(row);
    }
    if (action === 'prev_book' || action === 'next_book') {
      const next = action === 'prev_book' ? box.previousElementSibling : box.nextElementSibling;
      next?.querySelector('.sortable-page-list')?.append(row);
    }
  }

  const typeahead = new WeakMap();
  function dropdownSearch(input) {
    const box = input.closest('[components~=dropdown-search]');
    const output = ref(box, 'dropdown-search@listContainer');
    const path = box?.getAttribute('option:dropdown-search:url');
    const localSelector = box?.getAttribute('option:dropdown-search:local-search-selector');
    if (!output || !path) return;
    const loading = ref(box, 'dropdown-search@loading');
    const filter = () => {
      const search = input.value.trim().toLocaleLowerCase();
      for (const row of all(output, localSelector)) {
        row.hidden = !row.textContent.toLocaleLowerCase().includes(search);
      }
    };
    const previous = typeahead.get(input);
    if (localSelector && previous?.loaded) { filter(); return; }
    if (localSelector && previous) return; // Filter the latest input when the first load arrives.
    previous?.controller.abort();
    const controller = new AbortController();
    const active = { controller, loaded: false };
    typeahead.set(input, active);
    const url = local(path);
    if (!localSelector) url.searchParams.set('search', input.value);
    if (loading) loading.hidden = false;
    setTimeout(async () => {
      if (controller.signal.aborted) return;
      try {
        const body = await fragment(url, controller.signal);
        if (controller.signal.aborted) return;
        output.replaceChildren(...all(body, localSelector || 'a.dropdown-search-item, a.entity-list-item'));
        active.loaded = true;
        if (localSelector) filter();
      } catch {
        if (!controller.signal.aborted) {
          output.textContent = 'Could not load matching items.';
          typeahead.delete(input);
        }
      } finally {
        if (loading && !controller.signal.aborted) loading.hidden = true;
      }
    }, 140);
  }

  function entitySearch(box, endpoint, kinds, permission, onSelect) {
    const input = ref(box, 'entity-selector@search');
    const output = ref(box, 'entity-selector@results');
    const busy = ref(box, 'entity-selector@loading');
    if (!input || !output) return;
    let active;
    const run = () => {
      active?.abort();
      const controller = new AbortController();
      active = controller;
      const url = local(endpoint || 'search/entity-selector');
      url.searchParams.set('types', kinds);
      url.searchParams.set('permission', permission);
      if (input.value.trim()) url.searchParams.set('term', input.value.trim());
      if (busy) busy.hidden = false;
      setTimeout(async () => {
        if (controller.signal.aborted) return;
        try {
          const body = await fragment(url, controller.signal);
          if (!controller.signal.aborted) output.replaceChildren(...body.children);
        } catch {
          if (!controller.signal.aborted) output.textContent = 'Could not load matching items.';
        } finally {
          if (busy && active === controller) busy.hidden = true;
        }
      }, 140);
    };
    input.addEventListener('input', run);
    output.addEventListener('click', (event) => {
      const row = event.target.closest('a[data-entity-type][data-entity-id]');
      if (!row) return;
      event.preventDefault();
      if (row.classList.contains('disabled')) return;
      all(output, '[aria-current=true]').forEach((el) => el.removeAttribute('aria-current'));
      row.setAttribute('aria-current', 'true');
      onSelect(row);
    });
    run();
  }

  async function addSortBook(row) {
    const sort = root.querySelector('[component=book-sort]');
    const container = ref(sort, 'book-sort@sortContainer');
    if (!container || all(container, '.sort-box').some((box) => box.dataset.id === row.dataset.entityId)) return;
    try {
      const target = new URL(row.href);
      if (target.origin !== mount.origin || !target.pathname.startsWith(mount.pathname)) return;
      target.pathname += '/sort-item';
      const body = await fragment(target);
      const box = body.querySelector('.sort-box');
      if (box && !all(container, '.sort-box').some((other) => other.dataset.id === box.dataset.id)) container.append(box);
    } catch { formError(sort, 'Could not load the selected book.'); }
  }

  for (const box of all(root, '[component=entity-selector]')) {
    if (box.closest('#entity-selector-wrap')) continue;
    const attr = (name) => box.getAttribute(`option:entity-selector:${name}`);
    entitySearch(box, attr('search-endpoint'), attr('entity-types'), attr('entity-permission'), (row) => {
      const input = ref(box, 'entity-selector@input');
      input.value = `${row.dataset.entityType}:${row.dataset.entityId}`;
      if (input.name === 'books_list') void addSortBook(row);
    });
  }

  function pagePicker(box, choose) {
    const value = ref(box, 'page-picker@input');
    const display = ref(box, 'page-picker@display');
    const placeholder = ref(box, 'page-picker@default-display');
    const reset = ref(box, 'page-picker@reset-button');
    const separator = ref(box, 'page-picker@button-seperator');
    if (!choose) {
      value.value = '';
      reset.hidden = separator.hidden = display.hidden = true;
      placeholder.hidden = false;
      return;
    }
    const picker = ref(root, 'entity-selector-popup@selector');
    if (!picker) return;
    const overlay = document.createElement('dialog');
    overlay.className = 'ox-media-dialog';
    overlay.setAttribute('aria-label', 'Select a page');
    const copy = picker.cloneNode(true);
    const close = document.createElement('button');
    close.className = 'button outline';
    close.textContent = 'Cancel';
    close.addEventListener('click', () => overlay.close());
    overlay.append(copy, close);
    root.append(overlay);
    overlay.addEventListener('close', () => overlay.remove(), { once: true });
    entitySearch(copy, box.getAttribute('option:page-picker:selector-endpoint'), 'page', 'view', (row) => {
      value.value = row.dataset.entityId;
      display.href = row.href;
      display.textContent = row.querySelector('h4')?.textContent.trim() || row.dataset.entityId;
      reset.hidden = separator.hidden = display.hidden = false;
      placeholder.hidden = true;
      overlay.close();
    });
    overlay.showModal();
  }

  root.addEventListener('click', (event) => {
    if (!(event.target instanceof Element)) return;
    const target = event.target;
    const dropdownToggle = target.closest(selector('dropdown@toggle'));
    for (const open of all(root, `${selector('dropdown@toggle')}[aria-expanded=true]`)) {
      if (open !== dropdownToggle && !open.parentElement.contains(target)) dropdown(open, false);
    }
    if (dropdownToggle) { event.preventDefault(); dropdown(dropdownToggle); return; }
    const trigger = target.closest('a, button, [role=tab]');
    if (!trigger) return;
    const mobile = trigger.matches(selector('header-mobile-toggle@toggle'));
    if (mobile) {
      const menu = ref(root, 'header-mobile-toggle@menu');
      trigger.setAttribute('aria-expanded', String(menu.toggleAttribute('data-open')));
    } else if (trigger.matches(selector('tri-layout@tab'))) {
      ref(root, 'tri-layout@container').dataset.pane = trigger.dataset.tab;
      all(root, selector('tri-layout@tab')).forEach((el) => el.setAttribute('aria-selected', String(el === trigger)));
    } else if (trigger.matches('[role=tab]')) {
      tab(trigger);
    } else if (trigger.matches(selector('collapsible@trigger'))) {
      trigger.setAttribute('aria-expanded', String(trigger.getAttribute('aria-expanded') !== 'true'));
    } else if (trigger.matches('.notification .dismiss')) {
      trigger.closest('.notification').hidden = true;
    } else if (trigger.matches(selector('add-remove-rows@add'))) {
      addRow(trigger.closest('[component=add-remove-rows], [components~=add-remove-rows]'));
    } else if (trigger.matches('button.text-neg')) {
      const group = trigger.closest('[component=add-remove-rows], [components~=add-remove-rows]');
      const row = group?.getAttribute('option:add-remove-rows:row-selector');
      if (row) trigger.closest(row)?.remove();
    }

    const permissions = trigger.closest('[component=permissions-table]');
    if (permissions && trigger.matches('[refs^="permissions-table@toggle-"]')) {
      event.preventDefault();
      checkboxes(permissions, trigger);
    }
    const roleForm = trigger.closest('[component=entity-permissions]');
    if (roleForm && trigger.dataset.roleId) {
      const option = new Option(trigger.dataset.roleName, trigger.dataset.roleId);
      ref(roleForm, 'entity-permissions@role-select')?.add(option);
      trigger.closest('.item-list-row')?.remove();
    }
    const person = trigger.closest('a.dropdown-search-item');
    if (person) {
      const box = person.closest('[components~=user-select]');
      const input = ref(box, 'user-select@input');
      if (!input) return;
      event.preventDefault();
      input.value = person.dataset.id;
      ref(box, 'user-select@user-info').textContent = person.textContent.trim();
      input.dispatchEvent(new Event('change', { bubbles: true }));
      dropdown(ref(box, 'dropdown@toggle'), false);
    }
    const picker = trigger.closest('[component=image-picker]');
    if (picker && trigger.matches('[refs$="-button"]')) {
      const remove = trigger.matches(selector('image-picker@remove-button'));
      const resetInput = ref(picker, 'image-picker@reset-input');
      const removeInput = ref(picker, 'image-picker@remove-input');
      const image = ref(picker, 'image-picker@image');
      ref(picker, 'image-picker@image-input').value = '';
      resetInput.disabled = remove;
      if (removeInput) removeInput.disabled = !remove;
      image.hidden = remove;
      if (!remove) image.src = picker.getAttribute('option:image-picker:default-image');
    }
    const listManager = trigger.closest('[component=shelf-sort], [component=sort-rule-manager]');
    if (listManager) {
      const shelf = listManager.getAttribute('component') === 'shelf-sort';
      const configured = ref(listManager, shelf ? 'shelf-sort@shelf-book-list' : 'sort-rule-manager@configured-operations-list');
      const available = ref(listManager, shelf ? 'shelf-sort@all-book-list' : 'sort-rule-manager@available-operations-list');
      const row = trigger.closest('li[data-id]');
      if (trigger.dataset.sort) order(configured, trigger.dataset.sort);
      if (row && trigger.dataset.action) {
        const action = trigger.dataset.action;
        if (action === 'add' && !all(configured, 'li[data-id]').some((li) => li.dataset.id === row.dataset.id)) configured.append(row);
        if (action === 'remove') {
          if (all(available, 'li[data-id]').some((li) => li.dataset.id === row.dataset.id)) row.remove();
          else available.append(row);
        }
        if (action.startsWith('move_')) move(row, action.slice(5));
      }
      ref(listManager, shelf ? 'shelf-sort@input' : 'sort-rule-manager@input').value =
        all(configured, ':scope > li[data-id]').map((li) => li.dataset.id).join(',');
    }
    const pagePick = trigger.closest('[component=page-picker]');
    if (pagePick && trigger.matches('[refs^="page-picker@"]') && trigger instanceof HTMLButtonElement) {
      pagePicker(pagePick, trigger.matches(selector('page-picker@select-button')));
    }
    const colors = trigger.closest('[component=setting-color-picker]');
    if (colors && trigger.matches('[refs^="setting-color-picker@"]')) {
      const key = trigger.matches(selector('setting-color-picker@default-button')) ? 'default' : 'current';
      const value = colors.getAttribute(`option:setting-color-picker:${key}`);
      if (/^#[0-9a-f]{6}$/i.test(value)) ref(colors, 'setting-color-picker@input').value = value;
    }
    if (trigger.matches(selector('back-to-top@button'))) window.scrollTo({ top: 0 });
    const layout = trigger.closest('[component=layout-editor]');
    if (layout && trigger.dataset.action) {
      const row = trigger.closest('[data-block-id]');
      const columns = all(layout, selector('layout-editor@column'));
      const enabled = columns.filter((col) => col.dataset.column !== 'unused');
      const index = enabled.indexOf(row.parentElement);
      const action = trigger.dataset.action;
      if (action === 'remove') columns.find(col => col.dataset.column === 'unused')?.append(row);
      if (action === 'add' && index === -1) enabled[0]?.append(row);
      if (action === 'move_left' && index > 0) enabled[index - 1].append(row);
      if (action === 'move_right' && index >= 0) enabled[index + 1]?.append(row);
      if (action === 'move_up') move(row, 'up');
      if (action === 'move_down') move(row, 'down');
      const toggle = ref(row, 'dropdown@toggle');
      if (toggle) dropdown(toggle, false);
    }
    const book = trigger.closest('.sort-box');
    if (book && trigger.dataset.sort) {
      all(book, '.sortable-page-list, .sortable-page-sublist').forEach((list) => order(list, trigger.dataset.sort));
    }
    if (book && trigger.dataset.move) sortMove(trigger.closest('li[data-id]'), trigger.dataset.move);
  });

  root.addEventListener('input', (event) => {
    const input = event.target;
    if (input.matches(selector('dropdown-search@searchInput'))) dropdownSearch(input);
    if (input.matches(selector('shelf-sort@book-search'))) {
      const list = ref(input.closest('[component=shelf-sort]'), 'shelf-sort@all-book-list');
      all(list, 'li[data-name]').forEach((row) => {
        row.hidden = !row.dataset.name.toLowerCase().includes(input.value.toLowerCase());
      });
    }
  });

  root.addEventListener('change', async (event) => {
    const input = event.target;
    if (input.matches(selector('api-nav@select')) && input.value.startsWith('#')) {
      document.getElementById(input.value.slice(1))?.scrollIntoView();
    }
    const toggle = input.closest('[components~=toggle-switch]');
    if (toggle && input.type === 'checkbox') {
      toggle.querySelector('input[type=hidden]').value = String(input.checked);
      const invite = toggle.closest('[component=new-user-password]');
      if (invite) ref(invite, 'new-user-password@input-container').hidden = input.checked;
    }
    if (input.matches('[name="entity-permissions-inherit"]')) {
      all(input.closest('.item-list-row'), 'input[name^="permissions["]').forEach((el) => { el.disabled = input.checked; });
    }
    if (input.matches('[name="events[all]"]')) {
      all(input.closest('[component=webhook-events]'), 'input[name^="events["]').forEach((el) => {
        if (el !== input) el.disabled = input.checked;
      });
    }
    if (input.matches(selector('setting-homepage-control@type-control'))) {
      ref(input.closest('[component=setting-homepage-control]'), 'setting-homepage-control@page-picker-container').hidden = input.value !== 'page';
    }
    if (input.matches(selector('entity-permissions@role-select')) && /^\d+$/.test(input.value)) {
      const form = input.closest('form');
      const kind = form.getAttribute('option:entity-permissions:entity-type');
      const option = input.selectedOptions[0];
      input.disabled = true;
      try {
        const body = await fragment(local(`permissions/form-row/${encodeURIComponent(kind)}/${option.value}`));
        const row = body.querySelector('[component=permissions-table]');
        if (!row) throw new Error('No permission row');
        ref(form, 'entity-permissions@role-container').append(row);
        option.remove();
      } catch {
        formError(form, 'Could not load permission controls for this role.');
      } finally {
        input.value = '';
        input.disabled = false;
      }
    }
  });

  root.addEventListener('keydown', (event) => {
    const toggle = event.target.closest(selector('dropdown@toggle'));
    if (toggle && !(toggle instanceof HTMLButtonElement) && ['Enter', ' '].includes(event.key)) {
      event.preventDefault();
      dropdown(toggle);
    }
    if (event.key === 'Escape') {
      for (const open of all(root, `${selector('dropdown@toggle')}[aria-expanded=true]`)) {
        const focused = open.parentElement.contains(document.activeElement);
        dropdown(open, false);
        if (focused) open.focus();
      }
    }
    const currentTab = event.target.closest('[role=tab]');
    if (currentTab && ['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) {
      const buttons = all(currentTab.closest('[role=tablist]'), '[role=tab]');
      const index = buttons.indexOf(currentTab);
      const next = event.key === 'Home' ? 0 : event.key === 'End' ? buttons.length - 1
        : (index + (event.key === 'ArrowLeft' ? -1 : 1) + buttons.length) % buttons.length;
      event.preventDefault();
      tab(buttons[next]);
      buttons[next].focus();
    }
  });

  root.addEventListener('submit', (event) => {
    if (!(event.target instanceof HTMLFormElement)) return;
    const form = event.target;
    if (form.matches('[component=layout-editor]')) {
      const layout = Object.fromEntries(all(form, selector('layout-editor@column')).map((column) =>
        [column.dataset.column, all(column, 'li[data-block-id]').map(row => row.dataset.blockId)]));
      ref(form, 'layout-editor@input').value = JSON.stringify(layout);
    }
    const bookSort = form.closest('[component=book-sort]');
    if (bookSort) {
      const tree = all(bookSort, '.sort-box').flatMap((book) =>
        all(book, '.sortable-page-list, .sortable-page-sublist').flatMap((list) =>
          all(list, ':scope > li[data-id]').map((row, sort) => ({
            type: row.dataset.type, id: row.dataset.id, sort,
            book: book.dataset.id, parentChapter: list.closest('li[data-type=chapter]')?.dataset.id,
          }))));
      ref(bookSort, 'book-sort@input').value = JSON.stringify(tree);
    }
    const message = form.dataset.confirm;
    if (message && !window.confirm(message)) event.preventDefault();
  });

  for (const notification of all(root, '.notification[option\\:notification\\:show="true"]')) {
    notification.hidden = false;
    if (notification.getAttribute('option:notification:auto-hide') === 'true') {
      setTimeout(() => { notification.hidden = true; }, 5000);
    }
  }

  const submittedForms = new WeakSet();
  function runAutoSubmit() {
    for (const form of all(root, 'form[component="auto-submit"]')) {
      if (!(form instanceof HTMLFormElement) || submittedForms.has(form) || form.closest('#prose')) continue;
      if (form.method.toLowerCase() !== 'post' || !form.querySelector('input[name="_token"]')) continue;
      const action = form.getAttribute('action');
      if (action) {
        try {
          if (new URL(action, location.href).origin !== location.origin) continue;
        } catch {
          continue;
        }
      }
      submittedForms.add(form);
      form.submit();
    }
  }
  runAutoSubmit();
  document.addEventListener('livewire:navigated', runAutoSubmit);
})();
