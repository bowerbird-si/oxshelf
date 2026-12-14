import { Editor, getSchema } from '@tiptap/core';
import { keymap, EditorView, drawSelection } from '@codemirror/view';
import { EditorState, Text } from '@codemirror/state';
import { defaultKeymap, history, historyKeymap } from '@codemirror/commands';
import { markdown } from '@codemirror/lang-markdown';
import {
  parseLosslessJson, safeUrl, schemaExtensions, stringifyLosslessJson, toEditor, toWire,
} from './editor-schema.js';

function element(tag, props = {}, text) {
  const node = Object.assign(document.createElement(tag), props);
  if (text !== undefined) node.textContent = text;
  return node;
}

const paragraph = { type: 'paragraph' };
const wrap = (type, child = paragraph, attrs) => ({ type, attrs, content: [child] });
const titleCase = (s) => s[0].toUpperCase() + s.slice(1);
const conflicts = new Set(['revision_conflict', 'draft_generation_conflict', 'stale_draft_conflict']);
const labels = ['bold', 'italic', 'underline', 'strike', 'code'];

function button(text, fn, variant = 'outline') {
  const node = element('button', { type: 'button', className: 'btn' }, text);
  if (variant && variant !== 'primary') node.dataset.variant = variant;
  node.dataset.size = 'sm';
  node.addEventListener('click', fn);
  return node;
}

const validCounter = (value) => Number.isSafeInteger(value) && value >= 0;

function validDocNode(node, depth = 0) {
  if (depth > 34 || !node || typeof node !== 'object' || Array.isArray(node)) return false;
  if (typeof node.type !== 'string' || !node.type) return false;
  if (node.attrs !== undefined && (!node.attrs || typeof node.attrs !== 'object' || Array.isArray(node.attrs))) return false;
  if (node.text !== undefined && typeof node.text !== 'string') return false;
  if (node.marks !== undefined && (!Array.isArray(node.marks)
    || !node.marks.every((m) => m && typeof m === 'object' && !Array.isArray(m) && typeof m.type === 'string'))) return false;
  if (node.content !== undefined && (!Array.isArray(node.content)
    || !node.content.every((child) => validDocNode(child, depth + 1)))) return false;
  return true;
}

function validStaleDraft(stale) {
  if (stale == null) return true;
  if (typeof stale !== 'object' || Array.isArray(stale)) return false;
  if (typeof stale.title !== 'string') return false;
  if (!validDocNode(stale.doc) || stale.doc.type !== 'doc') return false;
  if (stale.base_revision_count != null && !validCounter(stale.base_revision_count)) return false;
  if (!validCounter(stale.draft_generation)) return false;
  if (typeof stale.lossless !== 'boolean') return false;
  if (!Array.isArray(stale.conversion_warnings)
    || !stale.conversion_warnings.every((w) => typeof w === 'string')) return false;
  if (stale.raw_markdown != null && typeof stale.raw_markdown !== 'string') return false;
  if (stale.raw_html != null && typeof stale.raw_html !== 'string') return false;
  return true;
}

function validPageState(page, effectiveMode) {
  if (!page || typeof page !== 'object' || Array.isArray(page)) return false;
  if (typeof page.name !== 'string' || typeof page.editor !== 'string') return false;
  if (!validCounter(page.revision_count) || !validCounter(page.draft_generation)) return false;
  if (!validSameOriginPageUrl(page.page_url)) return false;
  if (typeof page.lossless !== 'boolean') return false;
  if (!Array.isArray(page.conversion_warnings)
    || !page.conversion_warnings.every((w) => typeof w === 'string')) return false;
  if (!validDocNode(page.doc) || page.doc.type !== 'doc') return false;
  if (page.draft_mode !== undefined && page.draft_mode !== 'blocks' && page.draft_mode !== 'markdown') return false;
  const requiresMarkdown = page.editor === 'markdown' || effectiveMode === 'markdown';
  if (requiresMarkdown && typeof page.raw_markdown !== 'string') return false;
  if (!validStaleDraft(page.stale_draft)) return false;
  return true;
}

function validSameOriginPageUrl(raw) {
  if (typeof raw !== 'string') return false;
  const trimmed = raw.trim();
  if (!trimmed) return false;
  try {
    const url = new URL(trimmed, window.location.href);
    return (url.protocol === 'http:' || url.protocol === 'https:')
      && url.origin === window.location.origin
      && !url.username
      && !url.password
      && url.pathname.startsWith('/')
      && !url.pathname.startsWith('//');
  } catch {
    return false;
  }
}

function validSafeAvatarUrl(raw) {
  if (typeof raw !== 'string') return false;
  if (!raw) return true;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.startsWith('//') || trimmed.includes('\\') || /[\x00-\x1f\x7f]/u.test(trimmed)) {
    return false;
  }
  try {
    const url = new URL(trimmed, window.location.href);
    return url.protocol === 'http:' || url.protocol === 'https:';
  } catch {
    return false;
  }
}

const validBacklinkKinds = new Set(['page', 'book', 'chapter', 'shelf']);

function validBacklink(bl) {
  return Boolean(bl) && typeof bl === 'object' && !Array.isArray(bl)
    && validCounter(bl.id)
    && typeof bl.kind === 'string' && validBacklinkKinds.has(bl.kind)
    && typeof bl.name === 'string'
    && typeof bl.book_name === 'string'
    && validSameOriginPageUrl(bl.url);
}

function validPublishResponse(result) {
  if (!result || typeof result !== 'object' || Array.isArray(result)) return false;
  if (typeof result.html !== 'string'
    || typeof result.name !== 'string'
    || typeof result.updated_relative !== 'string'
    || !validSameOriginPageUrl(result.page_url)
    || !Array.isArray(result.headings)
    || !Array.isArray(result.backlinks)
    || typeof result.author_name !== 'string'
    || typeof result.author_initials !== 'string'
    || typeof result.author_hue !== 'string'
    || !/^(?:ox-avatar-hue-[0-5])?$/u.test(result.author_hue)
    || !validSafeAvatarUrl(result.author_avatar)) return false;
  return result.headings.every((h) => h && typeof h === 'object' && typeof h.id === 'string' && typeof h.text === 'string')
    && result.backlinks.every(validBacklink)
    && Array.isArray(result.tags) && result.tags.every((tag) => tag && typeof tag.name === 'string'
      && typeof tag.value === 'string' && validSameOriginPageUrl(tag.url) && validSameOriginPageUrl(tag.name_url));
}

function validIncludeTarget(input) {
  if (!input || input.length + 5 > 512) return false;
  const hash = input.indexOf('#');
  const page = hash === -1 ? input : input.slice(0, hash);
  const section = hash === -1 ? null : input.slice(hash + 1);
  if (!/^\d+$/u.test(page)) return false;
  const id = BigInt(page);
  if (id < 1n || id > 18446744073709551615n) return false;
  if (section !== null && !/^[A-Za-z][A-Za-z0-9_.:-]{0,254}$/u.test(section)) return false;
  return true;
}

function statusTone(text) {
  if (text === 'Draft saved') return 'ok';
  if (text === 'Unsaved') return 'warn';
  if (text === 'Saving…' || text === 'Publishing…') return 'info';
  if (text === 'Conflict' || text === 'Confirmation required') return 'bad';
  return 'draft';
}

export async function mountEditor(options) {
  const { host, topbar, endpoint, pickers, csrf, nonce, signal, initialMode, editorVariant, onDiscardPage, onFinish, onPublish } = options;
  async function request(url, method = 'GET', body) {
    const response = await fetch(url, {
      method, signal, cache: 'no-store',
      ...(body && {
        headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf },
        body: stringifyLosslessJson(body),
      }),
    });
    let text = '';
    try {
      text = await response.text();
    } catch (cause) {
      if (response.ok) throw Object.assign(new Error('Failed to read editor response.'), { cause });
    }
    let data = null;
    if (text) {
      try {
        data = parseLosslessJson(text);
      } catch (cause) {
        if (response.ok) throw Object.assign(new Error('Invalid JSON response from editor endpoint.'), { cause });
      }
    }
    if (!response.ok) {
      throw Object.assign(new Error(data?.error || data?.message || 'Editor request failed.'), { data: data ?? {} });
    }
    if (!data || typeof data !== 'object') {
      throw new Error('Unexpected empty editor response.');
    }
    return data;
  }

  function withVariant(path) {
    const url = new URL(path);
    if (editorVariant) url.searchParams.set('editor', editorVariant);
    return url.href;
  }
  const stateUrl = withVariant(endpoint);
  let state = await request(stateUrl);
  signal.throwIfAborted();
  const sourceEnabled = (page) => page.editor === 'markdown' || initialMode === 'markdown';
  const defaultMode = (page) => initialMode || (page.editor === 'markdown' ? page.draft_mode ?? 'markdown' : 'blocks');
  let mode = defaultMode(state);
  if (!validPageState(state, mode)) throw new Error('Invalid editor page state.');
  const draftUrl = `${endpoint}-draft`;
  const publishUrl = `${endpoint}-publish`;
  const lossySourceSwitch = () => mode === 'markdown' && state.editor !== 'markdown' && !state.lossless;
  let blocks;
  let source;
  let timer;
  let flight;
  let version = 0;
  let saved = 0;
  let blockBodyDirty = false;
  let markdownBodyDirty = false;
  let busy = false;
  let navigating = false;
  let failed = false;
  let conflict;
  let tagsDirty = false;
  let templateDirty = false;
  let summaryDirty = false;
  const metadataConflicts = new Set();
  let templateNotice;
  let insertingTemplate = false;
  let suggestions;
  let suggestionTimer;
  let lastTrigger;
  let dialog;

  const region = element('div', { className: 'ox-editor-region' });
  const title = element('input', { className: 'input ox-edit-title', value: state.name, placeholder: 'Untitled page' });
  title.setAttribute('aria-label', 'Page title');

  const statusWrap = element('span', { className: 'ox-save' });
  const statusDot = element('span', { className: 'ox-dot' });
  statusDot.setAttribute('aria-hidden', 'true');
  const status = element('output', { className: 'ox-edit-status' });
  status.setAttribute('aria-live', 'polite');
  statusWrap.append(statusDot, status);

  const alerts = element('div', { className: 'ox-edit-alerts' });
  const toolbar = element('div', { className: 'ox-edit-toolbar' });
  toolbar.setAttribute('role', 'toolbar');
  toolbar.setAttribute('aria-label', 'Formatting toolbar');
  const editing = element('div', { className: 'ox-edit-content' });
  const editorPane = element('div', { className: 'typeset ox-edit-pane' });
  const commands = element('div', { className: 'ox-edit-commands', hidden: true });
  const format = element('div', { className: 'ox-edit-format', hidden: true });
  const handle = button('⋮⋮', () => showBlockActions(), 'ghost');
  handle.setAttribute('aria-label', 'Block actions');
  handle.classList.add('ox-edit-handle');
  const cancel = button('Cancel', () => onFinish(), 'outline');
  const publish = button('Publish', () => void submit(), 'primary');
  const toggle = button('', () => void switchMode(), 'ghost');
  const discardButton = button('Discard draft', () => void discard(), 'ghost');
  discardButton.classList.add('ox-btn-danger-ghost');
  const media = button('Images', () => {}, 'ghost');
  media.dataset.oxMediaOpen = 'images';
  const attachments = button('Attachments', () => {}, 'ghost');
  attachments.dataset.oxMediaOpen = 'attachments';
  const mediaDialog = document.querySelector('[data-ox-media-manager] > dialog.ox-media-dialog');
  media.hidden = attachments.hidden = !(mediaDialog instanceof HTMLDialogElement) || Boolean(mediaDialog.closest('#prose'));

  const settings = element('details', { className: 'ox-edit-settings' });
  settings.append(element('summary', {}, 'Page settings'));
  const details = element('div', { className: 'ox-edit-settings-fields' });
  const metaSection = element('div', { className: 'ox-edit-settings-section' });
  const templateSection = element('div', { className: 'ox-edit-settings-section' });
  const tagList = element('div', { className: 'ox-edit-tags' });
  const summary = element('input', { className: 'input', placeholder: 'Describe your changes (optional)' });
  const template = element('input', { type: 'checkbox', className: 'input' });
  const addTag = button('Add tag', () => {
    tagsDirty = true;
    appendTag({ name: '', value: '' }).focus();
  });
  const templateLabel = element('label', { className: 'ox-edit-check' }, 'Page is a template');
  templateLabel.prepend(template);
  const templatePicker = element('select', { className: 'select' });
  templatePicker.setAttribute('aria-label', 'Page template');
  const insertTemplate = button('Insert template', () => void insertSelectedTemplate(), 'outline');
  const templateControls = element('div', { className: 'ox-edit-template-controls' });
  const templateSearch = element('input', { type: 'search', className: 'input', placeholder: 'Search templates', maxLength: 128 });
  templateSearch.setAttribute('aria-label', 'Search templates');
  const templatePrev = button('Previous templates', () => void loadTemplates(templatePage - 1));
  const templateNext = button('Next templates', () => void loadTemplates(templatePage + 1));
  const templateCount = element('output');
  templateCount.setAttribute('aria-live', 'polite');
  let templatePage = 1;
  let templateHasMore = false;
  let templateSequence = 0;
  let templatesRequested = false;
  let templatesLoading = false;
  let templateTimer;
  const metadataStatus = element('output');
  metadataStatus.setAttribute('aria-live', 'polite');
  const templateActions = element('div', { className: 'ox-action-row' });
  templateActions.append(templatePicker, insertTemplate);
  const templatePagination = element('div', { className: 'ox-action-row' });
  templatePagination.append(templatePrev, templateNext, templateCount);
  templateControls.append(templateSearch, templateActions, templatePagination);
  const summaryLabel = element('label', {}, 'Revision summary');
  summaryLabel.append(summary);
  metaSection.append(element('strong', {}, 'Tags'), tagList, addTag, summaryLabel, templateLabel, metadataStatus);
  templateSection.append(element('strong', {}, 'Templates'), templateControls);
  details.append(metaSection, templateSection);
  settings.append(details);

  function tbButton(label, ariaLabel, fn, attrs = {}) {
    const node = element('button', { type: 'button', className: 'ox-tb-btn', title: ariaLabel }, label);
    node.setAttribute('aria-label', ariaLabel);
    for (const [k, v] of Object.entries(attrs)) node.dataset[k] = v;
    node.addEventListener('mousedown', (event) => event.preventDefault());
    node.addEventListener('click', fn);
    return node;
  }

  function tbSep() {
    const sep = element('span', { className: 'ox-tb-sep' });
    sep.setAttribute('aria-hidden', 'true');
    return sep;
  }

  const toolbarButtons = [];
  function buildToolbar() {
    toolbar.replaceChildren();
    toolbarButtons.length = 0;
    const add = (label, aria, fn, activeCheck) => {
      const btn = tbButton(label, aria, fn);
      toolbarButtons.push([btn, activeCheck]);
      toolbar.append(btn);
    };
    add('H1', 'Heading 1', () => blocks?.chain().focus().toggleNode('heading', 'paragraph', { level: 1 }).run(), () => blocks?.isActive('heading', { level: 1 }));
    add('H2', 'Heading 2', () => blocks?.chain().focus().toggleNode('heading', 'paragraph', { level: 2 }).run(), () => blocks?.isActive('heading', { level: 2 }));
    add('H3', 'Heading 3', () => blocks?.chain().focus().toggleNode('heading', 'paragraph', { level: 3 }).run(), () => blocks?.isActive('heading', { level: 3 }));
    toolbar.append(tbSep());
    add('B', 'Toggle bold', () => blocks?.chain().focus().toggleMark('bold').run(), () => blocks?.isActive('bold'));
    add('I', 'Toggle italic', () => blocks?.chain().focus().toggleMark('italic').run(), () => blocks?.isActive('italic'));
    add('U', 'Toggle underline', () => blocks?.chain().focus().toggleMark('underline').run(), () => blocks?.isActive('underline'));
    add('S', 'Toggle strikethrough', () => blocks?.chain().focus().toggleMark('strike').run(), () => blocks?.isActive('strike'));
    add('<>', 'Toggle inline code', () => blocks?.chain().focus().toggleMark('code').run(), () => blocks?.isActive('code'));
    add('URL', 'Insert link', () => fieldModal('Link URL', 'https://example.com', (input) => {
      const href = safeUrl(input, true);
      if (!href) return false;
      blocks?.chain().focus().setMark('link', { href }).run();
      return true;
    }), () => blocks?.isActive('link'));
    toolbar.append(tbSep());
    add('•', 'Insert bulleted list', () => menuInsert(wrap('bulletList', wrap('listItem'))), () => blocks?.isActive('bulletList'));
    add('1.', 'Insert numbered list', () => menuInsert(wrap('orderedList', wrap('listItem'))), () => blocks?.isActive('orderedList'));
    add('☑', 'Insert task list', () => menuInsert(wrap('taskList', wrap('taskItem'))), () => blocks?.isActive('taskList'));
    add('Quote', 'Insert quote', () => menuInsert(wrap('blockquote')), () => blocks?.isActive('blockquote'));
    add('Code', 'Set code block', () => blocks?.chain().focus().setNode('codeBlock').run(), () => blocks?.isActive('codeBlock'));
    add('Grid', 'Insert table', () => menuInsert({
      type: 'table',
      content: ['tableHeader', 'tableCell'].map((cell) => ({ type: 'tableRow', content: [wrap(cell), wrap(cell)] })),
    }), () => blocks?.isActive('table'));
    add('Note', 'Insert callout', () => menuInsert(wrap('callout')), () => blocks?.isActive('callout'));
    add('—', 'Insert divider', () => menuInsert({ type: 'horizontalRule' }), () => false);
    const hint = element('span', { className: 'ox-tb-hint' });
    hint.append(element('kbd', { className: 'kbd' }, '/'), ' blocks');
    toolbar.append(hint);
  }
  buildToolbar();

  function syncToolbarState() {
    toolbar.hidden = mode !== 'blocks';
    if (!blocks) return;
    for (const [btn, activeCheck] of toolbarButtons) {
      btn.setAttribute('aria-pressed', String(Boolean(activeCheck())));
    }
    const doc = blocks.state.doc;
    const isEmpty = doc.childCount === 1
      && doc.firstChild?.type.name === 'paragraph'
      && doc.firstChild.content.size === 0;
    const tiptapEl = editorPane.querySelector('.tiptap');
    if (tiptapEl) tiptapEl.dataset.empty = isEmpty ? 'true' : 'false';
    positionHandle();
  }

  function positionHandle() {
    if (!blocks || handle.hidden) return;
    try {
      const { $from } = blocks.state.selection;
      const topPos = $from.depth ? $from.before(1) : 0;
      const domNode = blocks.view.nodeDOM(topPos);
      const anchorEl = domNode instanceof HTMLElement ? domNode : domNode?.parentElement;
      if (!anchorEl) return;
      const containerRect = editing.getBoundingClientRect();
      const blockRect = anchorEl.getBoundingClientRect();
      const top = Math.max(0, Math.round(blockRect.top - containerRect.top + 2));
      handle.style.top = `${top}px`;
    } catch {
      // Keep previous handle offset if ProseMirror view is mid-update.
    }
  }

  function positionPopover(panel, pos, preferAbove = false) {
    if (!blocks) return;
    try {
      const coords = blocks.view.coordsAtPos(pos);
      const containerRect = editing.getBoundingClientRect();
      const panelWidth = panel.offsetWidth || 280;
      const panelHeight = panel.offsetHeight || 220;
      const maxLeft = Math.max(0, containerRect.width - panelWidth);
      const left = Math.max(0, Math.min(Math.round(coords.left - containerRect.left), Math.round(maxLeft)));
      let top;
      if (preferAbove) {
        top = Math.round(coords.top - containerRect.top - panelHeight - 8);
        if (coords.top - panelHeight - 8 < 56) {
          top = Math.round(coords.bottom - containerRect.top + 8);
        }
      } else {
        top = Math.round(coords.bottom - containerRect.top + 6);
        if (coords.bottom + panelHeight + 12 > window.innerHeight && coords.top - panelHeight - 8 > 56) {
          top = Math.round(coords.top - containerRect.top - panelHeight - 6);
        }
      }
      panel.style.left = `${left}px`;
      panel.style.top = `${Math.max(-48, top)}px`;
    } catch {
      panel.style.left = '0px';
      panel.style.top = '0px';
    }
  }

  function tagValues() {
    return Array.from(tagList.children, (row) => {
      const [name, value] = row.querySelectorAll('input');
      return { name: name.value.trim(), value: value.value.trim() };
    }).filter(({ name }) => name);
  }

  function metadata() {
    return {
      ...(tagsDirty && { tags: tagValues() }),
      ...(state.can_manage_templates && templateDirty && { template: template.checked }),
      ...(summaryDirty && summary.value.trim() && { summary: summary.value.trim() }),
    };
  }

  function hasPendingSettings() {
    return tagsDirty || templateDirty || summaryDirty || metadataConflicts.size > 0;
  }

  function updateMetadataStatus() {
    addTag.disabled = tagList.childElementCount >= 50;
    metadataStatus.textContent = Object.keys(metadata()).length ? 'Page settings will be saved on publish.' : '';
    if (conflict && !state.draft && state.private_draft_stale && hasPendingSettings()
      && !alerts.querySelector('[data-ox-discard-keep-settings]')) {
      redrawAlerts();
    }
  }

  function appendTag(tag) {
    const row = element('div', { className: 'ox-edit-tag' });
    const name = element('input', { className: 'input', value: tag.name, placeholder: 'Name', maxLength: 191 });
    const value = element('input', { className: 'input', value: tag.value, placeholder: 'Value (optional)', maxLength: 191 });
    name.setAttribute('aria-label', 'Tag name');
    value.setAttribute('aria-label', 'Tag value');
    row.append(name, value, button('Remove tag', () => { tagsDirty = true; row.remove(); updateMetadataStatus(); }, 'ghost'));
    tagList.append(row);
    updateMetadataStatus();
    return name;
  }

  function syncMetadata() {
    if (!tagsDirty) {
      tagList.replaceChildren();
      for (const tag of state.tags ?? []) appendTag(tag);
    }
    if (!templateDirty) template.checked = Boolean(state.template);
    templateLabel.hidden = !state.can_manage_templates;
    updateMetadataStatus();
  }

  function resetMetadata() {
    tagsDirty = templateDirty = summaryDirty = false;
    metadataConflicts.clear();
    templateNotice = undefined;
    summary.value = '';
    syncMetadata();
  }

  function adoptState(next) {
    if (tagsDirty && JSON.stringify(next.tags) !== JSON.stringify(state.tags)) metadataConflicts.add('tags');
    if (templateDirty && next.template !== state.template) metadataConflicts.add('template status');
    state = next;
    syncMetadata();
  }

  function updateTemplateControls() {
    templatePrev.disabled = templatesLoading || templatePage <= 1;
    templateNext.disabled = templatesLoading || !templateHasMore;
    insertTemplate.disabled = templatesLoading || insertingTemplate || !templatePicker.value;
  }

  async function loadTemplates(page) {
    clearTimeout(templateTimer);
    const sequence = ++templateSequence;
    const search = templateSearch.value;
    templatesRequested = templatesLoading = true;
    templateCount.textContent = 'Loading templates…';
    updateTemplateControls();
    try {
      const result = await request(`${pickers}/templates?${new URLSearchParams({ search, page })}`);
      if (sequence !== templateSequence || signal.aborted) return;
      if (result.page !== page || !validCounter(result.total) || typeof result.has_more !== 'boolean'
        || !Array.isArray(result.templates) || result.templates.length > 25
        || !result.templates.every((item) => item && (validCounter(item.id) || typeof item.id === 'bigint')
          && typeof item.name === 'string')) throw new Error('Invalid template list.');
      templatePage = result.page;
      templateHasMore = result.has_more;
      templatePicker.replaceChildren(element('option', { value: '' }, 'Choose a template'));
      for (const item of result.templates) {
        templatePicker.append(element('option', { value: String(item.id) }, item.name));
      }
      templateCount.textContent = `${result.total} templates · Page ${result.page}`;
    } catch (error) {
      if (sequence === templateSequence && !signal.aborted) {
        templateCount.textContent = error.message;
        templateHasMore = false;
        templatePage = 1;
        templatePicker.replaceChildren(element('option', { value: '' }, 'Choose a template'));
      }
    } finally {
      if (sequence === templateSequence && !signal.aborted) {
        templatesLoading = false;
        updateTemplateControls();
      }
    }
  }

  async function insertSelectedTemplate() {
    const id = templatePicker.value;
    if (!id || busy || navigating || conflict || insertingTemplate) return;
    const targetMode = mode;
    const targetEditor = blocks ?? source;
    insertingTemplate = true;
    templateNotice = undefined;
    redrawAlerts();
    updateTemplateControls();
    try {
      const result = await request(`${pickers}/templates/${encodeURIComponent(id)}?mode=${targetMode}`);
      if (busy || navigating || conflict || signal.aborted || targetEditor !== (blocks ?? source)) return;
      if (typeof result.lossless !== 'boolean' || !Array.isArray(result.conversion_warnings)
        || !result.conversion_warnings.every((warning) => typeof warning === 'string')) {
        throw new Error('Invalid template conversion response.');
      }
      if (mode === 'blocks') {
        if (!validDocNode(result.doc) || result.doc.type !== 'doc') throw new Error('Invalid template document.');
        if (result.doc.content?.length) {
          blocks.chain().focus().insertContent(toEditor(result.doc).content, { errorOnInvalidContent: true }).run();
        }
      } else {
        if (typeof result.markdown !== 'string') throw new Error('Invalid template Markdown.');
        source.dispatch(source.state.replaceSelection(Text.of(result.markdown.split('\n'))));
        source.focus();
      }
      if (!result.lossless) {
        templateNotice = { text: 'Some template formatting could not be preserved.', warnings: result.conversion_warnings };
      }
    } catch (error) {
      if (!signal.aborted) templateNotice = {
        text: error.message,
        warnings: Array.isArray(error.data?.conversion_warnings) ? error.data.conversion_warnings : [],
      };
    } finally {
      insertingTemplate = false;
      if (!signal.aborted) {
        redrawAlerts();
        updateTemplateControls();
      }
    }
  }

  tagList.addEventListener('input', () => { tagsDirty = true; updateMetadataStatus(); });
  template.addEventListener('input', () => { templateDirty = true; updateMetadataStatus(); });
  summary.addEventListener('input', () => { summaryDirty = true; updateMetadataStatus(); });
  settings.addEventListener('toggle', () => {
    if (settings.open && !templatesRequested) void loadTemplates(1);
  });
  templateSearch.addEventListener('input', () => {
    clearTimeout(templateTimer);
    templateSequence++;
    templatesLoading = true;
    updateTemplateControls();
    templateTimer = setTimeout(() => { void loadTemplates(1); }, 200);
  });
  templatePicker.addEventListener('change', updateTemplateControls);
  updateTemplateControls();
  resetMetadata();
  editing.append(handle, editorPane, format, commands);
  region.append(alerts, title, toolbar, settings, editing);
  host.replaceChildren(region);
  topbar.replaceChildren(statusWrap, toggle, media, attachments, discardButton, cancel, publish);

  function setStatus(text) {
    status.textContent = text;
    statusDot.dataset.tone = statusTone(text);
  }

  function banner(text) {
    const node = element('div', { className: 'alert' });
    node.setAttribute('role', 'alert');
    node.append(element('strong', {}, text));
    alerts.append(node);
    return node;
  }

  function warningList(container, warnings) {
    const list = element('ul');
    for (const warning of (Array.isArray(warnings) ? warnings : [])) {
      if (typeof warning === 'string') list.append(element('li', {}, warning));
    }
    container.append(list);
  }

  function openStaleDraftRecovery() {
    const stale = state.stale_draft;
    if (!stale || dialog?.open) return;
    const previewText = stale.raw_markdown ?? stale.raw_html ?? stringifyLosslessJson(stale.doc);
    const baseLabel = stale.base_revision_count == null ? 'an earlier revision' : `revision ${stale.base_revision_count}`;
    modal('Recover stale private draft', (layout, modalEl) => {
      layout.append(element('p', {}, `Saved title: "${stale.title}" (based on ${baseLabel}; current published revision is ${state.revision_count}).`));
      if (!stale.lossless && stale.conversion_warnings?.length) {
        warningList(layout, stale.conversion_warnings);
      }
      const preview = element('pre', { className: 'ox-recovery-preview' }, previewText);
      const feedback = element('output', { className: 'ox-edit-status' });
      feedback.setAttribute('aria-live', 'polite');
      const actions = element('div', { className: 'ox-edit-dialog-actions' });
      actions.append(
        button('Copy content', async () => {
          try {
            await navigator.clipboard.writeText(previewText);
            feedback.textContent = 'Copied stale draft to clipboard.';
          } catch {
            feedback.textContent = 'Clipboard copy was blocked; use Download JSON instead.';
          }
        }, 'outline'),
        button('Download JSON', () => {
          const payload = stringifyLosslessJson({
            title: stale.title,
            base_revision_count: stale.base_revision_count,
            doc: stale.doc,
            ...(stale.raw_markdown != null && { raw_markdown: stale.raw_markdown }),
            ...(stale.raw_html != null && { raw_html: stale.raw_html }),
          });
          const blob = new Blob([payload], { type: 'application/json' });
          const url = URL.createObjectURL(blob);
          const link = element('a', { href: url, download: `oxshelf-stale-draft-rev-${stale.base_revision_count ?? 'unknown'}.json` });
          link.click();
          setTimeout(() => URL.revokeObjectURL(url), 1000);
          feedback.textContent = 'Downloaded stale draft backup.';
        }, 'outline'),
        button('Restore into editor', async () => {
          modalEl.close();
          await restoreStaleDraftIntoEditor(stale);
        }),
        button('Close', () => modalEl.close(), 'ghost'),
      );
      layout.append(preview, feedback, actions);
    });
  }

  async function restoreStaleDraftIntoEditor(stale) {
    if (busy || navigating) return;
    const confirmed = window.confirm('Discard the stale draft lock on the server and load this recovered content into the editor against the latest published revision?');
    if (!confirmed) return;
    busy = true;
    editing.inert = title.inert = settings.inert = toolbar.inert = true;
    setStatus('Saving…');
    try {
      if (flight) await flight;
      const result = await request(withVariant(draftUrl), 'DELETE', {
        expected_draft_generation: state.draft_generation,
      });
      signal.throwIfAborted();
      const targetMode = mode === 'markdown' && typeof stale.raw_markdown === 'string' ? 'markdown' : 'blocks';
      if (!validPageState(result.page, targetMode)) {
        throw new Error('Incomplete discard response.');
      }
      const recoveredState = {
        ...result.page,
        name: stale.title,
        doc: stale.doc,
        ...(typeof stale.raw_markdown === 'string' && { raw_markdown: stale.raw_markdown }),
      };
      renderEditor(recoveredState, targetMode);
      adoptState(result.page);
      mode = targetMode;
      title.value = stale.title;
      conflict = state.private_draft_stale ? 'Discard the stale private draft to continue editing.' : undefined;
      failed = false;
      blockBodyDirty = targetMode === 'blocks';
      markdownBodyDirty = targetMode === 'markdown';
      version += 1;
      setStatus(conflict ? 'Conflict' : 'Unsaved');
      if (!conflict) {
        clearTimeout(timer);
        timer = setTimeout(() => { void save(); }, 2000);
      }
    } catch (error) {
      if (!signal.aborted) captureConflict(error);
    } finally {
      editing.inert = title.inert = settings.inert = toolbar.inert = busy = false;
      if (!signal.aborted) {
        if (failed) refreshControls();
        else redrawAlerts();
      }
    }
  }

  function redrawAlerts() {
    alerts.replaceChildren();
    if (conflict) {
      const node = banner('Conflict: this page or its draft changed while you were editing.');
      node.append(element('p', {}, conflict));
      const actions = element('div', { className: 'alert-actions' });
      actions.append(button('Reload latest published', () => void reloadConflict()));
      if (state.stale_draft) {
        const recoverBtn = button('View / recover stale draft', () => openStaleDraftRecovery(), 'primary');
        recoverBtn.dataset.oxRecoverStale = '';
        actions.append(recoverBtn);
      }
      if (!state.draft && state.private_draft_stale && hasPendingSettings()) {
        const keep = button('Discard stale draft (keep settings)', () => void discard(true));
        keep.dataset.oxDiscardKeepSettings = '';
        actions.append(keep);
      }
      actions.append(button('Discard draft', () => void discard(false)));
      node.append(actions);
    }
    if (metadataConflicts.size) {
      banner(`Another author changed the page's ${[...metadataConflicts].join(' and ')}. Your local settings were kept and will replace those fields if you publish.`);
    }
    if (templateNotice) {
      const node = banner(templateNotice.text);
      if (templateNotice.warnings?.length) warningList(node, templateNotice.warnings);
    }
    if ((mode === 'blocks' && !state.lossless) || state.draft_has_conversion_loss || lossySourceSwitch()) {
      const node = banner(mode === 'blocks'
        ? 'Some legacy formatting cannot be represented in blocks.'
        : 'This draft was derived from a lossy block conversion; some legacy formatting may be lost.');
      warningList(node, state.conversion_warnings);
    }
    if (mode === 'markdown' && state.markdown_has_scene_loss) {
      banner('This page contains embedded drawing scene data stored only in blocks. Editing Markdown source will discard scene data on publish.');
    }
    refreshControls();
  }

  function refreshControls() {
    publish.disabled = busy || navigating || Boolean(conflict);
    toggle.disabled = busy || navigating || Boolean(conflict);
    toggle.hidden = !sourceEnabled(state);
    discardButton.hidden = !state.draft && !state.has_private_draft;
    discardButton.disabled = busy || navigating;
    toggle.textContent = mode === 'blocks' ? 'Switch to Markdown' : 'Switch to Blocks';
  }

  function recover(error) {
    const data = error.data;
    if (conflicts.has(data?.code)) {
      conflict = data.error || 'Load the published page or discard the private draft to continue.';
      setStatus('Conflict');
      redrawAlerts();
    } else {
      failed = true;
      setStatus(conflict ? 'Conflict' : 'Unsaved');
      redrawAlerts();
      banner(error.message);
    }
  }

  function changed() {
    if (navigating) return;
    version++;
    failed = false;
    if (conflict) {
      setStatus('Conflict');
      return;
    }
    setStatus('Unsaved');
    redrawAlerts();
    clearTimeout(timer);
    timer = setTimeout(() => { void save(); }, 2000);
  }

  function preserveHtmlDraft() {
    // An HTML-backed private draft (for example from a legacy HTML autosave)
    // must keep its private HTML intact through title-only saves and publishes.
    return Boolean(state.html_draft)
      && ((mode === 'blocks' && !blockBodyDirty) || (mode === 'markdown' && !markdownBodyDirty));
  }

  function currentMarkdown() {
    // Preserve exact line endings (such as CRLF) until the Markdown body is edited.
    return !markdownBodyDirty && state.raw_markdown != null
      ? state.raw_markdown
      : source.state.doc.toString();
  }

  function preserveSourceMarkdown() {
    // On a Markdown-sourced page, a title-only edit in Blocks mode must not
    // overwrite the private draft's Markdown (including warning-free Setext
    // headings or lossy HTML) with derived block output.
    return mode === 'blocks'
      && state.editor === 'markdown'
      && state.draft_mode === 'markdown'
      && !state.html_draft
      && !state.draft_has_conversion_loss
      && !blockBodyDirty
      && state.raw_markdown != null;
  }

  function currentBlockDoc() {
    // Empty schema-v1 documents have no children, while Tiptap mounts a
    // placeholder paragraph so the user can focus and type. Preserve the
    // childless document until the body is actually edited so untouched
    // publishes stay no-ops.
    if (!blockBodyDirty && (!state.doc.content || state.doc.content.length === 0)) {
      return { type: 'doc' };
    }
    return toWire(blocks.getJSON());
  }

  function draftPayload() {
    return {
      name: title.value,
      expected_revision_count: state.revision_count,
      expected_draft_generation: state.draft_generation,
      ...(preserveHtmlDraft()
        ? {}
        : preserveSourceMarkdown()
          ? { markdown: state.raw_markdown }
          : mode === 'blocks'
            ? { doc: currentBlockDoc() }
            : { markdown: currentMarkdown(), ...(state.editor !== 'markdown' && { switch_to_markdown: true }) }),
    };
  }

  function publishPayload() {
    return {
      ...metadata(),
      name: title.value,
      expected_revision_count: state.revision_count,
      expected_draft_generation: state.draft_generation,
      ...(preserveHtmlDraft()
        ? {}
        : preserveSourceMarkdown() && state.lossless
          ? { markdown: state.raw_markdown }
          : mode === 'blocks'
            ? { doc: currentBlockDoc() }
            : { markdown: currentMarkdown(), ...(state.editor !== 'markdown' && { switch_to_markdown: true }) }),
    };
  }

  async function save(force = false, confirmLoss = false) {
    clearTimeout(timer);
    if (flight) {
      await flight;
      if (failed || conflict || navigating || signal.aborted) return;
      if (!force) return; // the in-flight save schedules any newer buffered change
    }
    if (signal.aborted || navigating || conflict || version === saved || (busy && !force)) return;
    const sending = version;
    const data = confirmLoss ? { ...draftPayload(), confirm_conversion_loss: true } : draftPayload();
    const expectedRevision = data.expected_revision_count;
    const expectedGeneration = data.expected_draft_generation;
    setStatus('Saving…');
    flight = (async () => {
      try {
        const result = await request(withVariant(draftUrl), 'POST', data);
        signal.throwIfAborted();
        if (!validCounter(result.draft_generation) || !validCounter(result.revision_count)
          || result.revision_count !== expectedRevision
          || result.draft_generation <= expectedGeneration) {
          throw new Error('Incomplete autosave acknowledgement.');
        }
        state.draft_generation = result.draft_generation;
        state.revision_count = result.revision_count;
        if (typeof data.name === 'string') {
          state.name = data.name;
        }
        state.has_private_draft = true;
        if (Array.isArray(result.conversion_warnings)
          && result.conversion_warnings.every((w) => typeof w === 'string')) {
          state.conversion_warnings = result.conversion_warnings;
        }
        if (typeof result.lossless === 'boolean') {
          state.lossless = result.lossless;
        }
        if (typeof result.draft_has_conversion_loss === 'boolean') {
          state.draft_has_conversion_loss = result.draft_has_conversion_loss;
        }
        if (typeof result.markdown_has_scene_loss === 'boolean') {
          state.markdown_has_scene_loss = result.markdown_has_scene_loss;
        }
        if (typeof result.draft_has_block_only_scene === 'boolean') {
          state.draft_has_block_only_scene = result.draft_has_block_only_scene;
        }
        if (typeof result.html_draft === 'boolean') {
          state.html_draft = result.html_draft;
        }
        saved = sending;
        setStatus(saved === version ? 'Draft saved' : 'Unsaved');
        redrawAlerts();
      } catch (error) {
        if (signal.aborted) return;
        if (error.data?.code === 'conversion_loss_confirmation_required') {
          failed = true;
          setStatus('Confirmation required');
          const warnings = Array.isArray(error.data.warnings)
            && error.data.warnings.every((w) => typeof w === 'string')
            ? error.data.warnings
            : state.conversion_warnings;
          confirmDraftLoss(warnings);
        } else {
          captureConflict(error);
        }
      }
    })();
    await flight;
    flight = null;
    if (!signal.aborted && !busy && !navigating && !conflict && !failed && saved !== version) {
      clearTimeout(timer);
      timer = setTimeout(() => { void save(); }, 2000);
    }
  }

  async function reloadConflict() {
    if (busy || navigating || !window.confirm('Reload the latest editor content? Your local page settings will be kept.')) return;
    busy = true;
    editing.inert = title.inert = settings.inert = toolbar.inert = true;
    try {
      const next = await request(stateUrl);
      signal.throwIfAborted();
      const nextMode = defaultMode(next);
      if (!validPageState(next, nextMode)) throw new Error('Invalid editor page state.');
      renderEditor(next, nextMode);
      adoptState(next);
      mode = nextMode;
      title.value = state.name;
      conflict = state.private_draft_stale ? 'Discard the stale private draft to continue editing.' : undefined;
      failed = false;
      version = saved = 0;
      setStatus(conflict ? 'Conflict' : state.has_private_draft ? 'Draft saved' : 'No private draft');
    } catch (error) {
      if (!signal.aborted) captureConflict(error);
    } finally {
      editing.inert = title.inert = settings.inert = toolbar.inert = busy = false;
      if (!signal.aborted) {
        if (failed) refreshControls();
        else redrawAlerts();
      }
    }
  }

  async function discard(keepMetadata = false) {
    const confirmMessage = keepMetadata
      ? 'Discard your stale private draft? Your local page settings will be kept.'
      : 'Discard your draft and any unsaved changes?';
    if (busy || navigating || !window.confirm(confirmMessage)) return;
    busy = true;
    editing.inert = title.inert = settings.inert = toolbar.inert = true;
    setStatus('Saving…');
    try {
      if (flight) await flight;
      // Pin discard strictly to the generation actually loaded or saved by this
      // tab so a stale tab can never delete a newer draft it has not inspected.
      const expected = state.draft_generation;
      const result = await request(withVariant(draftUrl), 'DELETE', {
        expected_draft_generation: expected,
        ...(state.draft && { unpublished: true }),
      });
      signal.throwIfAborted();
      if (state.draft && result.discarded === true && onDiscardPage) {
        clearTimeout(timer);
        version = saved = 0;
        onDiscardPage();
        return;
      }
      const nextMode = defaultMode(result.page ?? {});
      if (!validPageState(result.page, nextMode)) {
        throw new Error('Incomplete discard response.');
      }
      renderEditor(result.page, nextMode);
      clearTimeout(timer);
      if (keepMetadata && !state.draft) {
        adoptState(result.page);
      } else {
        state = result.page;
        resetMetadata();
      }
      mode = nextMode;
      conflict = state.private_draft_stale ? 'Discard the stale private draft to continue editing.' : undefined;
      failed = false;
      version = saved = 0;
      title.value = state.name;
      setStatus(conflict ? 'Conflict' : state.has_private_draft ? 'Draft saved' : 'No private draft');
    } catch (error) {
      if (!signal.aborted) captureConflict(error);
    } finally {
      editing.inert = title.inert = settings.inert = toolbar.inert = busy = false;
      if (!signal.aborted) {
        if (failed) refreshControls();
        else redrawAlerts();
      }
    }
  }

  function captureConflict(error) {
    recover(error);
  }

  function modal(titleText, build, returnFocus = document.activeElement) {
    dialog?.close();
    const modal = element('dialog', { className: 'dialog ox-edit-dialog' });
    const layout = element('div');
    const heading = element('h2', {}, titleText);
    modal.setAttribute('aria-label', titleText);
    layout.append(heading);
    modal.append(layout);
    modal.addEventListener('close', () => {
      modal.remove();
      if (dialog === modal) dialog = null;
      if (returnFocus instanceof HTMLElement && returnFocus.isConnected) returnFocus.focus();
    }, { once: true });
    build(layout, modal);
    region.append(modal);
    dialog = modal;
    modal.showModal();
  }

  function confirmDraftLoss(warnings = state.conversion_warnings) {
    if (dialog?.open) return;
    modal('Discard embedded drawing scene?', (layout, modal) => {
      layout.append(element('p', {}, 'Saving Markdown source will overwrite your private block draft and discard its drawing scene:'));
      warningList(layout, warnings);
      const actions = element('div', { className: 'ox-edit-dialog-actions' });
      actions.append(button('Keep drawing', async () => {
        if (busy || navigating) return;
        const pendingTitle = title.value !== state.name ? title.value : null;
        modal.close();
        busy = true;
        editing.inert = title.inert = settings.inert = toolbar.inert = true;
        redrawAlerts();
        try {
          const next = await request(stateUrl);
          signal.throwIfAborted();
          if (!validPageState(next, 'blocks')) throw new Error('Invalid editor page state.');
          renderEditor(next, 'blocks');
          adoptState(next);
          mode = 'blocks';
          conflict = state.private_draft_stale ? 'Discard the stale private draft to continue editing.' : undefined;
          failed = false;
          if (conflict) {
            const hasPendingTitle = pendingTitle !== null && pendingTitle !== state.name;
            title.value = hasPendingTitle ? pendingTitle : state.name;
            version = hasPendingTitle ? 1 : 0;
            saved = 0;
            setStatus('Conflict');
          } else if (pendingTitle !== null && pendingTitle !== state.name) {
            title.value = pendingTitle;
            version += 1;
            setStatus('Unsaved');
            clearTimeout(timer);
            timer = setTimeout(() => { void save(); }, 2000);
          } else {
            title.value = state.name;
            version = saved = 0;
            setStatus(state.has_private_draft ? 'Draft saved' : 'No private draft');
          }
        } catch (error) {
          if (!signal.aborted) captureConflict(error);
        } finally {
          editing.inert = title.inert = settings.inert = toolbar.inert = busy = false;
          if (!signal.aborted) {
            if (failed) refreshControls();
            else redrawAlerts();
          }
        }
      }), button('Discard scene & save Markdown', () => {
        modal.close();
        failed = false;
        void save(true, true);
      }, 'primary'));
      layout.append(actions);
    });
  }

  function confirmConversion(warnings = state.conversion_warnings) {
    if (dialog?.open) return;
    modal('Publish with conversion losses?', (layout, modal) => {
      layout.append(element('p', {}, mode === 'blocks'
        ? 'Publishing blocks will replace legacy content. These features may be lost:'
        : 'Publishing this Markdown source may lose features from the page:'));
      warningList(layout, warnings);
      const actions = element('div', { className: 'ox-edit-dialog-actions' });
      actions.append(button('Go back', () => modal.close()), button('Publish anyway', () => {
        modal.close();
        void submit(true);
      }, 'primary'));
      layout.append(actions);
    });
  }

  async function submit(confirm = false) {
    if (busy || navigating || conflict || signal.aborted) return;
    const htmlPreserved = preserveHtmlDraft();
    const markdownDiscardsScene = !htmlPreserved
      && mode === 'markdown'
      && state.markdown_has_scene_loss
      && (state.draft_has_block_only_scene || currentMarkdown() !== (state.published_markdown ?? ''));
    const htmlDiscardsScene = htmlPreserved && Boolean(state.markdown_has_scene_loss);
    if (((!htmlPreserved && ((mode === 'blocks' && !state.lossless) || state.draft_has_conversion_loss || lossySourceSwitch()))
      || htmlDiscardsScene
      || markdownDiscardsScene) && !confirm) {
      const list = [...(state.conversion_warnings ?? [])];
      if ((markdownDiscardsScene || htmlDiscardsScene)
        && !list.includes('Publishing Markdown source will discard embedded drawing scene data.')) {
        list.push('Publishing Markdown source will discard embedded drawing scene data.');
      }
      if (list.length > 0) {
        confirmConversion(list);
        return;
      }
    }
    busy = true;
    editing.inert = title.inert = settings.inert = toolbar.inert = true;
    redrawAlerts();
    clearTimeout(timer);
    try {
      if (flight) await flight;
      signal.throwIfAborted();
      if (conflict || navigating) return;
      setStatus('Publishing…');
      const result = await request(publishUrl, 'POST', { ...publishPayload(), confirm_conversion_loss: confirm });
      signal.throwIfAborted();
      if (!validPublishResponse(result)) {
        throw new Error('Incomplete publish response.');
      }
      onPublish(result);
      version = saved = 0;
      resetMetadata();
    } catch (error) {
      if (signal.aborted) return;
      if (error.data?.code === 'conversion_loss_confirmation_required') {
        state.lossless = false;
        if (Array.isArray(error.data.warnings)
          && error.data.warnings.every((w) => typeof w === 'string')) {
          state.conversion_warnings = error.data.warnings;
        }
        setStatus('Confirmation required');
        confirmConversion();
      } else {
        captureConflict(error);
      }
    } finally {
      editing.inert = title.inert = settings.inert = toolbar.inert = busy = false;
      if (!signal.aborted) {
        if (failed) refreshControls();
        else redrawAlerts();
      }
    }
  }

  async function switchMode() {
    if (busy || navigating || conflict) return;
    busy = true;
    editing.inert = title.inert = settings.inert = toolbar.inert = true;
    redrawAlerts();
    try {
      failed = false;
      await save(true);
      if (conflict || failed || navigating || signal.aborted) return;
      const next = await request(stateUrl);
      signal.throwIfAborted();
      const nextMode = sourceEnabled(next) && mode === 'blocks' ? 'markdown' : 'blocks';
      if (!validPageState(next, nextMode)) throw new Error('Invalid editor page state.');
      renderEditor(next, nextMode);
      adoptState(next);
      mode = nextMode;
      title.value = state.name;
      if (state.private_draft_stale) {
        conflict = 'The published page changed since this draft was saved.';
        setStatus('Conflict');
      } else {
        setStatus(state.has_private_draft ? 'Draft saved' : 'No private draft');
      }
    } catch (error) {
      if (!signal.aborted) captureConflict(error);
    } finally {
      editing.inert = title.inert = settings.inert = toolbar.inert = busy = false;
      if (!signal.aborted) {
        if (failed) refreshControls();
        else redrawAlerts();
      }
    }
  }

  function dismiss() {
    lastTrigger = null;
    clearTimeout(suggestionTimer);
    suggestions?.abort();
    commands.hidden = true;
    commands.replaceChildren();
  }

  function offer(items, anchorPos) {
    commands.replaceChildren(...items.map(([name, action], index) => {
      const item = button(name, action, 'ghost');
      if (index === 0) item.dataset.active = 'true';
      item.addEventListener('mousedown', (event) => event.preventDefault());
      return item;
    }));
    commands.hidden = !items.length;
    if (items.length && typeof anchorPos === 'number') {
      positionPopover(commands, anchorPos, false);
    }
  }

  function getTrigger() {
    const { selection: { empty, $from } } = blocks.state;
    if (!empty || !$from.parent.isTextblock || $from.parent.type.spec.code) return null;
    const before = $from.parent.textBetween(0, $from.parentOffset, undefined, '\ufffc');
    const match = /(?:^|\s)(\/[^\s]{0,40}|\[\[[^\]\n]{0,100}|@[^@\n]{0,60})$/u.exec(before);
    if (!match) return null;
    const value = match[1];
    return { value, from: $from.pos - value.length, to: $from.pos };
  }

  function menuInsert(content, trigger) {
    const chain = blocks.chain().focus();
    if (trigger) chain.deleteRange({ from: trigger.from, to: trigger.to });
    chain.insertContent(content).run();
    dismiss();
  }

  function fieldModal(label, placeholder, action) {
    dismiss();
    modal(label, (layout, modal) => {
      const form = element('form');
      const field = element('input', { className: 'input', placeholder, required: true });
      field.setAttribute('aria-label', label);
      const add = button('Apply', () => {}, 'primary');
      add.type = 'submit';
      form.append(field, add);
      form.addEventListener('submit', (event) => {
        event.preventDefault();
        if (action(field.value.trim()) !== false) modal.close();
        else {
          field.setCustomValidity('Enter a valid value.');
          field.reportValidity();
        }
      });
      field.addEventListener('input', () => field.setCustomValidity(''));
      layout.append(form);
    });
  }

  function slash(trigger) {
    const query = trigger?.value.slice(1).toLowerCase() || '';
    const insert = (label, node) => [label, () => menuInsert(node, trigger)];
    const set = (type, attrs) => {
      const chain = blocks.chain().focus();
      if (trigger) chain.deleteRange({ from: trigger.from, to: trigger.to });
      chain.setNode(type, attrs).run();
      dismiss();
    };
    return [
      ['Paragraph', () => set('paragraph')],
      ...Array.from({ length: 6 }, (_, index) => [`Heading ${index + 1}`, () => set('heading', { level: index + 1 })]),
      insert('Bulleted list', wrap('bulletList', wrap('listItem'))),
      insert('Numbered list', wrap('orderedList', wrap('listItem'))),
      insert('Task list', wrap('taskList', wrap('taskItem'))),
      insert('Quote', wrap('blockquote')),
      ['Code block', () => set('codeBlock')],
      insert('Divider', { type: 'horizontalRule' }),
      insert('Table', { type: 'table', content: ['tableHeader', 'tableCell'].map((cell) => ({
        type: 'tableRow', content: [wrap(cell), wrap(cell)],
      })) }),
      ['Image', () => fieldModal('Image URL', '/uploads/image.png', (input) => {
        const src = safeUrl(input);
        if (!src) return false;
        menuInsert({ type: 'blockImage', attrs: { src } }, trigger);
        return true;
      })],
      ['Include page', () => fieldModal('Include target', 'Page ID or ID#heading', (input) => {
        if (!validIncludeTarget(input)) return false;
        menuInsert({ type: 'includeTag', attrs: { target: `{{@${input}}}` } }, trigger);
        return true;
      })],
      insert('Callout', wrap('callout')),
      insert('Details', wrap('details')),
      insert('Draw.io drawing', { type: 'drawing', attrs: { kind: 'drawio' } }),
      insert('Excalidraw drawing', { type: 'drawing', attrs: { kind: 'excalidraw' } }),
      insert('Mermaid diagram', { type: 'mermaid', attrs: { code: 'flowchart LR\n  A[Start] --> B[Finish]' } }),
    ].filter(([label]) => label.toLowerCase().includes(query));
  }

  function showBlockActions() {
    if (!blocks || navigating) return;
    if (!commands.hidden) { dismiss(); return; }
    const { selection } = blocks.state;
    const $from = selection.$from;
    const from = $from.depth ? $from.before(1) : selection.from;
    const node = blocks.state.doc.nodeAt(from);
    const remove = node ? [['Delete block', () => {
      blocks.chain().focus().deleteRange({ from, to: from + node.nodeSize }).run();
      dismiss();
    }]] : [];
    offer([...remove, ...slash()], selection.from);
  }

  function updateMenus() {
    if (!blocks || dialog?.open) return;
    syncToolbarState();
    const { empty, from, $from } = blocks.state.selection;
    format.hidden = empty || !$from.parent.isTextblock || Boolean($from.parent.type.spec.code);
    for (const mark of labels) format.querySelector(`[data-mark="${mark}"]`)?.setAttribute('aria-pressed', String(blocks.isActive(mark)));
    if (!format.hidden) {
      positionPopover(format, from, true);
    }
    const trigger = getTrigger();
    if (!trigger) { dismiss(); return; }
    const signature = JSON.stringify(trigger);
    if (signature === lastTrigger) return;
    dismiss();
    lastTrigger = signature;
    if (trigger.value.startsWith('/')) {
      offer(slash(trigger), trigger.to);
      return;
    }
    const wiki = trigger.value.startsWith('[[');
    const query = trigger.value.slice(wiki ? 2 : 1);
    suggestionTimer = setTimeout(async () => {
      const controller = new AbortController();
      suggestions = controller;
      try {
        const result = await fetch(`${pickers}/${wiki ? 'wikilinks' : 'mentions'}?q=${encodeURIComponent(query)}`, {
          signal: controller.signal, cache: 'no-store',
        });
        if (!result.ok) return;
        const { items } = await result.json();
        if (controller.signal.aborted || signal.aborted || lastTrigger !== signature) return;
        offer(items.map((row) => [
          wiki ? `${row.name} — ${row.book_name}` : row.name,
          () => menuInsert(wiki ? { type: 'wikilink', attrs: { target: row.target } }
            : { type: 'mention', attrs: { userId: row.id, label: row.name } }, trigger),
        ]), trigger.to);
      } catch {
        // Suggestions are optional. Never interrupt editing on a failed lookup.
      }
    }, 140);
  }

  for (const mark of labels) {
    const item = button(titleCase(mark), () => blocks?.chain().focus().toggleMark(mark).run(), 'ghost');
    item.dataset.mark = mark;
    item.addEventListener('mousedown', (event) => event.preventDefault());
    format.append(item);
  }
  const link = button('Link', () => fieldModal('Link URL', 'https://example.com', (input) => {
    const href = safeUrl(input, true);
    if (!href) return false;
    blocks.chain().focus().setMark('link', { href }).run();
    return true;
  }), 'ghost');
  link.addEventListener('mousedown', (event) => event.preventDefault());
  format.append(link);

  function renderEditor(targetState = state, targetMode = mode) {
    // Stage the replacement editor view before tearing down the live view so a
    // malformed document can never destroy the active editor or lose dirty work.
    if (targetMode === 'markdown' && typeof targetState.raw_markdown !== 'string') {
      throw new Error('Missing Markdown source in editor state.');
    }
    const staged = element('div');
    let nextBlocks = null;
    let nextSource = null;
    if (targetMode === 'blocks') {
      const extensions = schemaExtensions(async (code) => (await options.loadMermaid()).renderMermaid(code));
      const content = targetState.doc.content?.length ? toEditor(targetState.doc) : wrap('doc');
      // Validate strictly against the live ProseMirror schema before constructing
      // Tiptap, which otherwise silently falls back to an empty document.
      getSchema(extensions).nodeFromJSON(content).check();
      nextBlocks = new Editor({
        element: staged,
        extensions,
        content,
        injectCSS: false,
        editorProps: { attributes: { 'aria-label': 'Page body', spellcheck: 'true' } },
        onUpdate() { blockBodyDirty = true; changed(); updateMenus(); },
        onSelectionUpdate: updateMenus,
      });
    } else {
      // Scope CodeMirror's styles to the editor lifetime. A document-level
      // style-mod tag would outlive the view and enter Livewire's HTML history.
      const host = element('div');
      host.dataset.oxMarkdown = '';
      const root = host.attachShadow({ mode: 'open' });
      nextSource = new EditorView({
        root,
        parent: root,
        state: EditorState.create({
          doc: targetState.raw_markdown,
          extensions: [
            EditorView.cspNonce.of(nonce),
            EditorView.theme({
              '&': { minHeight: '22rem', color: 'var(--foreground)', backgroundColor: 'transparent', fontSize: '14px' },
              '&.cm-focused': { outline: 'none' },
              '.cm-content': { fontFamily: 'var(--font-mono)', lineHeight: '1.65', caretColor: 'var(--foreground)' },
              '.cm-cursor': { borderLeftColor: 'var(--foreground)' },
              '.cm-selectionBackground': { backgroundColor: 'color-mix(in oklab, var(--brand) 25%, transparent) !important' },
            }),
            EditorView.contentAttributes.of({ 'aria-label': 'Markdown source' }),
            markdown(), history(), drawSelection(), EditorView.lineWrapping,
            keymap.of([
              {
                key: 'Mod-Enter',
                run: (view) => {
                  if (view.composing || dialog?.open || document.querySelector('dialog[open]')) return false;
                  void submit();
                  return true;
                },
              },
              ...defaultKeymap,
              ...historyKeymap,
            ]),
            EditorView.updateListener.of((update) => {
              if (update.docChanged) {
                markdownBodyDirty = true;
                changed();
              }
            }),
          ],
        }),
      });
      staged.append(host);
    }
    dismiss();
    blockBodyDirty = false;
    markdownBodyDirty = false;
    format.hidden = true;
    blocks?.destroy();
    source?.destroy();
    blocks = nextBlocks;
    source = nextSource;
    editorPane.replaceChildren(...staged.childNodes);
    handle.hidden = targetMode !== 'blocks';
    toolbar.hidden = targetMode !== 'blocks';
    if (blocks) syncToolbarState();
  }

  region.addEventListener('keydown', (event) => {
    if (dialog?.open || document.querySelector('dialog[open]')) return;
    if ((event.metaKey || event.ctrlKey) && event.key === 'Enter' && !event.isComposing) {
      event.preventDefault();
      event.stopPropagation();
      void submit();
      return;
    }
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      if (!commands.hidden) dismiss();
      else onFinish();
    } else if (event.key === 'ArrowDown' && !commands.hidden && !commands.contains(event.target)) {
      event.preventDefault();
      commands.querySelector('button')?.focus();
    } else if (event.key === 'ArrowDown' && !commands.hidden && commands.contains(event.target)) {
      event.preventDefault();
      const buttons = [...commands.querySelectorAll('button')];
      const idx = buttons.indexOf(event.target);
      buttons[(idx + 1) % buttons.length]?.focus();
    } else if (event.key === 'ArrowUp' && !commands.hidden && commands.contains(event.target)) {
      event.preventDefault();
      const buttons = [...commands.querySelectorAll('button')];
      const idx = buttons.indexOf(event.target);
      buttons[(idx - 1 + buttons.length) % buttons.length]?.focus();
    } else if (event.key === 'Enter' && !commands.hidden && event.target.closest('.tiptap') && !event.ctrlKey && !event.metaKey) {
      event.preventDefault();
      commands.querySelector('button')?.click();
    }
  }, { capture: true });
  title.addEventListener('input', changed);
  if (state.private_draft_stale) {
    conflict = 'The published page changed since this draft was saved.';
  }
  redrawAlerts();
  setStatus(conflict ? 'Conflict' : state.has_private_draft ? 'Draft saved' : 'No private draft');
  renderEditor();
  if (blocks) blocks.commands.focus();
  else source.focus();

  function setNavigating(active) {
    navigating = Boolean(active);
    if (navigating) {
      clearTimeout(timer);
      editing.inert = title.inert = settings.inert = toolbar.inert = topbar.inert = true;
    } else {
      topbar.inert = false;
      if (!busy) editing.inert = title.inert = settings.inert = toolbar.inert = false;
    }
    refreshControls();
  }

  function destroy() {
    clearTimeout(timer);
    clearTimeout(templateTimer);
    dismiss();
    dialog?.close();
    blocks?.destroy();
    source?.destroy();
    host.replaceChildren();
    topbar.replaceChildren();
    topbar.inert = false;
  }
  window.addEventListener('oxshelf:insert-image', ({ detail }) => {
    if (busy || navigating || conflict || !detail?.src) return;
    const url = new URL(detail.src, location.href);
    if (!['http:', 'https:'].includes(url.protocol)) return;
    const alt = String(detail.alt ?? '');
    if (mode === 'blocks') {
      blocks.chain().focus().insertContent({ type: 'blockImage', attrs: { src: detail.src, alt } }).run();
    } else {
      const label = alt.replace(/[\[\]\\]/g, '\\$&').replace(/[\r\n]/g, ' ');
      const src = detail.src.replace(/[<>\s]/g, encodeURIComponent);
      source.dispatch(source.state.replaceSelection(`![${label}](<${src}>)`));
      source.focus();
    }
  }, { signal });
  signal.addEventListener('abort', destroy, { once: true });
  return {
    dirty: () => busy || Boolean(flight) || version !== saved || Object.keys(metadata()).length > 0,
    publish: submit,
    setNavigating,
  };
}
