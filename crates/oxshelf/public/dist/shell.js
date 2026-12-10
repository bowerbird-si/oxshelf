/* OxShelf v2 shell controller. Basecoat owns sidebar, command-dialog, dropdown,
   tabs, drawer/sheet, and toaster primitives; this script adds keyboard
   shortcuts, server-persisted dark mode, wide mode, TOC scroll-spy, non-privileged
   UI preference persistence, code copy buttons, and Oxwire toast bridging. */
(() => {
  if (window.__oxShelfShellReady) return;
  window.__oxShelfShellReady = true;

  const root = document.documentElement;
  const UI_STORAGE_KEY = 'oxshelf:ui:v1';
  const PHONE_QUERY = '(max-width: 767.98px)';
  const $ = (sel, scope = document) => scope.querySelector(sel);
  const $$ = (sel, scope = document) => Array.from(scope.querySelectorAll(sel));
  const isPhone = () => window.matchMedia(PHONE_QUERY).matches;

  let lastPaletteTrigger = null;
  let scrollCleanup = null;
  let libraryCursorIndex = -1;
  let activeNavigateSeq = 0;
  let pendingNavigate = null;
  const inFlightNavFetches = new Map();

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
    }
    registerInFlight(entry);
    let response;
    try {
      response = await origFetch(input, init);
    } finally {
      unregisterInFlight(entry);
    }
    const superseded =
      Boolean(signal?.aborted) || (entry.boundSeq !== null && entry.boundSeq !== activeNavigateSeq);
    if (superseded) {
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
      throw new DOMException('OxShelf shell policy changed; full document reload required.', 'AbortError');
    }
    return response;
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
    const toaster = document.getElementById('toaster');
    if (toaster && typeof toaster.toast === 'function') {
      toaster.toast({ title, description, category, duration: 2800 });
    }
  }

  function setWide(enabled) {
    if (!$('#prose')) {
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
    const csrf = shellMeta('csrf-token');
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
    const dialog = document.getElementById('ox-cmdk-dialog');
    if (!dialog) return;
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

  function openToc(tabIndex = 1) {
    const panel = document.getElementById('toc-panel');
    if (!panel || panel.open) return;
    const phone = isPhone();
    panel.className = phone ? 'drawer' : 'sheet';
    panel.dataset.side = phone ? 'bottom' : 'right';
    const tab = document.getElementById(`toc-tabs-tab-${tabIndex}`);
    if (tab instanceof HTMLElement) {
      tab.click();
    }
    panel.showModal();
  }

  function saveSidebarUi() {
    const sidebar = document.getElementById('sidebar');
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
    const sidebar = document.getElementById('sidebar');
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
    const prose = document.getElementById('prose');
    if (!prose) return;
    const heads = $$('h1[id], h2[id], h3[id], h4[id]', prose);
    const onScroll = () => {
      const max = root.scrollHeight - window.innerHeight;
      const progress = $('.ox-progress');
      if (progress) {
        progress.style.setProperty('--p', max > 0 ? String(Math.min(1, window.scrollY / max)) : '0');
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
    const prose = document.getElementById('prose');
    if (!prose) return;
    $$('pre', prose).forEach((pre) => {
      if (pre.closest('.code-block')) return;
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
    const dialog = document.getElementById('ox-cmdk-dialog');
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
    const flash = document.getElementById('ox-flash');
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

  function bootPage() {
    libraryCursorIndex = -1;
    const prefs = readUiPrefs();
    setWide(Boolean(prefs.wide));
    restoreSidebarUi();
    bindScrollSpy();
    enhanceCodeBlocks();
    bindDialogFocusRestore();
    showServerFlash();
  }

  const actions = {
    sidebar: () => {
      const sidebar = document.getElementById('sidebar');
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
      const dialog = document.getElementById('ox-cmdk-dialog');
      if (dialog?.open) dialog.close();
      if (!targetId) return;
      const heading = document.getElementById(targetId);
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
        window.location.assign(editLink.href);
      }
    },
    new: () => {
      const newLink = document.querySelector('a[data-ox-new-href]');
      if (newLink instanceof HTMLAnchorElement) {
        window.location.assign(newLink.href);
      }
    },
  };

  document.addEventListener('click', (event) => {
    const target = event.target instanceof Element ? event.target : null;
    if (!target) return;

    const tocLink = target.closest('#toc-panel .ox-toc a, #toc-panel .ox-backlinks a');
    if (tocLink) {
      const panel = document.getElementById('toc-panel');
      if (panel?.open) panel.close();
      const href = tocLink.getAttribute('href') || '';
      if (href.startsWith('#')) {
        const heading = document.getElementById(href.slice(1));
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
        const heading = document.getElementById(href.slice(1));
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
    const mod = event.metaKey || event.ctrlKey;
    const key = event.key.toLowerCase();

    if (mod && key === 'k') {
      event.preventDefault();
      openPalette();
      return;
    }

    if (mod || event.altKey) return;
    const target = event.target instanceof Element ? event.target : null;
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
    if (key === 'w' && document.getElementById('prose')) {
      event.preventDefault();
      actions.wide();
      return;
    }
    if (key === 'e' && document.querySelector('a[data-ox-edit-href]')) {
      event.preventDefault();
      actions.edit();
      return;
    }
    if (key === 'c' && document.querySelector('a[data-ox-new-href]')) {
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

  document.addEventListener('livewire:navigate', (event) => {
    saveSidebarUi();
    activeNavigateSeq += 1;
    if (!event.detail?.cached && event.detail?.url?.href) {
      const href = event.detail.url.href;
      const key = withoutHash(href);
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
    bootPage();
  });
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', bootPage);
  } else {
    bootPage();
  }
})();
