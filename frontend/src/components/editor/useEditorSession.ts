/**
 * The editing session of one page: loading, autosave, conflicts, publishing
 * and mode switches. It owns the save protocol of `/ajax/pages/{id}/doc*`
 * and keeps the invariants that protect an author's work:
 *
 * - an HTML-backed private draft survives title-only saves untouched;
 * - Markdown source is not replaced by derived block output unless the body
 *   was edited in the visual editor;
 * - an untouched empty document stays childless, so publishing is a no-op;
 * - a tab only ever discards the draft generation it has actually seen.
 */
import { computed, onBeforeUnmount, reactive, ref, shallowRef } from 'vue';
import { router } from '@inertiajs/vue3';
import { getSchema } from '@tiptap/core';
import type { Schema } from '@tiptap/pm/model';
import { schemaExtensions, toEditor, toWire } from '@/editor-schema.js';
import { invalidateNavBook } from '@/components/shell/navTree';
import { pushToast } from '@/composables/useToast';
import {
  editorRequest,
  errorCode,
  errorMessage,
  isCounter,
  stringList,
  validDocNode,
  validPageState,
  validSameOriginUrl,
  EditorRequestError,
  type EditorMode,
  type EditorPageState,
  type EditorScreen,
  type EditorTag,
  type WireNode,
} from './editorKit';

export type SaveStatus =
  | 'none'
  | 'saved'
  | 'unsaved'
  | 'saving'
  | 'publishing'
  | 'conflict'
  | 'confirm'
  | 'error';

export interface EditorNotice {
  text: string;
  warnings: string[];
}

export interface LossPrompt {
  /** `publish`: confirm lossy publish. `draft`: saving Markdown drops a drawing scene. */
  kind: 'publish' | 'draft';
  warnings: string[];
}

/** What the session needs from the mounted canvas. */
export interface EditorSurface {
  getJSON(): Record<string, unknown> | null;
  insertContent(content: unknown): boolean;
  /** Markdown mode: inserts a block at the caret (or the end) and reports success. */
  insertMarkdown?(text: string): boolean;
}

const CONFLICT_CODES = new Set(['revision_conflict', 'draft_generation_conflict', 'stale_draft_conflict']);
const AUTOSAVE_DELAY = 2000;
const SCENE_WARNING = 'Publishing Markdown source will discard embedded drawing scene data.';

let cachedSchema: Schema | null = null;
function validationSchema(): Schema {
  cachedSchema ??= getSchema(schemaExtensions());
  return cachedSchema;
}

export function useEditorSession(screen: EditorScreen, surface: () => EditorSurface | null) {
  const controller = new AbortController();
  const signal = controller.signal;

  const base = `/ajax/pages/${screen.id}/doc`;
  const withVariant = (path: string) =>
    screen.editor_variant ? `${path}?editor=${encodeURIComponent(screen.editor_variant)}` : path;
  const stateUrl = withVariant(base);
  const draftUrl = withVariant(`${base}-draft`);
  const rebaseUrl = withVariant(`${base}-draft-rebase`);
  const publishUrl = `${base}-publish`;

  // Every page opens in the visual editor unless Markdown was asked for.
  const requestedMode: EditorMode = screen.mode === 'markdown' ? 'markdown' : 'blocks';

  const phase = ref<'loading' | 'ready' | 'error'>('loading');
  const loadError = ref('');
  const state = shallowRef<EditorPageState | null>(null);
  const mode = ref<EditorMode>(requestedMode);
  const title = ref(screen.name);
  const markdown = ref('');
  const blockContent = shallowRef<unknown>(null);
  /** Bumped whenever the canvas must be rebuilt from `blockContent` / `markdown`. */
  const editorKey = ref(0);

  const status = ref<SaveStatus>('none');
  const busy = ref(false);
  const navigating = ref(false);
  const failed = ref(false);
  const conflict = ref<string | null>(null);
  const errorNotice = ref<string | null>(null);
  const templateNotice = ref<EditorNotice | null>(null);
  const lossPrompt = ref<LossPrompt | null>(null);
  const insertingTemplate = ref(false);

  const meta = reactive({
    tags: [] as EditorTag[],
    template: false,
    summary: '',
    tagsDirty: false,
    templateDirty: false,
    summaryDirty: false,
    conflicts: [] as string[],
  });

  let timer: ReturnType<typeof setTimeout> | undefined;
  let flight: Promise<void> | null = null;
  let version = 0;
  let saved = 0;
  let blockBodyDirty = false;
  let markdownBodyDirty = false;

  const current = (): EditorPageState => {
    if (!state.value) throw new Error('The editor is not ready.');
    return state.value;
  };
  const patchState = (patch: Partial<EditorPageState>) => {
    if (state.value) state.value = { ...state.value, ...patch };
  };

  /* ── Derived ── */

  const locked = computed(() => busy.value || navigating.value);
  const canSwitchMode = computed(() => {
    const page = state.value;
    if (!page) return false;
    return (
      page.editor === 'markdown' ||
      requestedMode === 'markdown' ||
      mode.value === 'markdown' ||
      screen.can_change_editor
    );
  });
  const canDiscard = computed(() => Boolean(state.value?.draft || state.value?.has_private_draft));
  const lossySourceSwitch = () =>
    mode.value === 'markdown' && current().editor !== 'markdown' && !current().lossless;
  const lossWarning = computed<EditorNotice | null>(() => {
    const page = state.value;
    if (!page) return null;
    const lossyBlocks = mode.value === 'blocks' && !page.lossless;
    if (!lossyBlocks && !page.draft_has_conversion_loss && !(mode.value === 'markdown' && page.editor !== 'markdown' && !page.lossless)) {
      return null;
    }
    return {
      text:
        mode.value === 'blocks'
          ? 'Some legacy formatting cannot be represented in blocks.'
          : 'This draft was derived from a lossy block conversion; some legacy formatting may be lost.',
      warnings: page.conversion_warnings,
    };
  });
  const sceneWarning = computed(() => mode.value === 'markdown' && Boolean(state.value?.markdown_has_scene_loss));
  const pendingSettings = computed(
    () => meta.tagsDirty || meta.templateDirty || meta.summaryDirty || meta.conflicts.length > 0,
  );
  const canKeepSettingsOnDiscard = computed(
    () => Boolean(conflict.value) && !state.value?.draft && Boolean(state.value?.private_draft_stale) && pendingSettings.value,
  );

  /* ── Metadata (saved on publish only) ── */

  function cleanTags(): EditorTag[] {
    return meta.tags
      .map((tag) => ({ name: tag.name.trim(), value: tag.value.trim() }))
      .filter((tag) => tag.name);
  }

  function metadata(): { tags?: EditorTag[]; template?: boolean; summary?: string } {
    const summary = meta.summary.trim();
    return {
      ...(meta.tagsDirty && { tags: cleanTags() }),
      ...(current().can_manage_templates && meta.templateDirty && { template: meta.template }),
      ...(meta.summaryDirty && summary && { summary }),
    };
  }

  const hasMetadataChanges = computed(() => {
    if (!state.value) return false;
    return Object.keys(metadata()).length > 0;
  });

  const normalizeTags = (tags: unknown): EditorTag[] =>
    Array.isArray(tags)
      ? tags.map((tag) => ({
          name: typeof tag?.name === 'string' ? tag.name : '',
          value: typeof tag?.value === 'string' ? tag.value : '',
        }))
      : [];

  function syncMetadata(): void {
    const page = current();
    if (!meta.tagsDirty) meta.tags = normalizeTags(page.tags);
    if (!meta.templateDirty) meta.template = Boolean(page.template);
  }

  function resetMetadata(): void {
    meta.tagsDirty = meta.templateDirty = meta.summaryDirty = false;
    meta.conflicts = [];
    meta.summary = '';
    templateNotice.value = null;
    syncMetadata();
  }

  /** Takes a fresh server state while keeping settings the author changed locally. */
  function adoptState(next: EditorPageState): void {
    const previous = state.value;
    if (previous) {
      const flag = (name: string) => {
        if (!meta.conflicts.includes(name)) meta.conflicts.push(name);
      };
      if (meta.tagsDirty && JSON.stringify(next.tags) !== JSON.stringify(previous.tags)) flag('tags');
      if (meta.templateDirty && next.template !== previous.template) flag('template status');
    }
    state.value = next;
    syncMetadata();
  }

  function setTags(tags: EditorTag[]): void {
    meta.tags = tags;
    meta.tagsDirty = true;
  }
  function setTemplate(value: boolean): void {
    meta.template = value;
    meta.templateDirty = true;
  }
  function setSummary(value: string): void {
    meta.summary = value;
    meta.summaryDirty = true;
  }

  /* ── Canvas content ── */

  /**
   * Validates the next document against the live schema before anything is
   * swapped, so a malformed response can never destroy the active editor.
   */
  function renderEditor(target: EditorPageState, targetMode: EditorMode): void {
    if (targetMode === 'markdown' && typeof target.raw_markdown !== 'string') {
      throw new Error('Missing Markdown source in editor state.');
    }
    let content: unknown = null;
    if (targetMode === 'blocks') {
      content = target.doc.content?.length
        ? toEditor(target.doc)
        : { type: 'doc', content: [{ type: 'paragraph' }] };
      validationSchema().nodeFromJSON(content).check();
    }
    blockContent.value = content;
    markdown.value = target.raw_markdown ?? '';
    blockBodyDirty = false;
    markdownBodyDirty = false;
    editorKey.value += 1;
  }

  function restingStatus(): SaveStatus {
    if (conflict.value) return 'conflict';
    return current().has_private_draft ? 'saved' : 'none';
  }

  /* ── Change tracking ── */

  function changed(): void {
    if (navigating.value || phase.value !== 'ready') return;
    version += 1;
    failed.value = false;
    errorNotice.value = null;
    if (conflict.value) {
      status.value = 'conflict';
      return;
    }
    status.value = 'unsaved';
    clearTimeout(timer);
    timer = setTimeout(() => void save(), AUTOSAVE_DELAY);
  }

  function onBlocksChanged(): void {
    blockBodyDirty = true;
    changed();
  }

  function onMarkdownChanged(value: string): void {
    markdown.value = value;
    markdownBodyDirty = true;
    changed();
  }

  function onTitleChanged(value: string): void {
    title.value = value;
    changed();
  }

  /* ── Payloads ── */

  /** An HTML-backed private draft keeps its HTML through title-only saves and publishes. */
  function preserveHtmlDraft(): boolean {
    return (
      Boolean(current().html_draft) &&
      ((mode.value === 'blocks' && !blockBodyDirty) || (mode.value === 'markdown' && !markdownBodyDirty))
    );
  }

  /** Exact source (line endings included) until the Markdown body is edited. */
  function currentMarkdown(): string {
    const page = current();
    return !markdownBodyDirty && page.raw_markdown != null ? page.raw_markdown : markdown.value;
  }

  /** A title-only edit in the visual editor must not overwrite Markdown source. */
  function preserveSourceMarkdown(): boolean {
    const page = current();
    return (
      mode.value === 'blocks' &&
      page.editor === 'markdown' &&
      page.draft_mode === 'markdown' &&
      !page.html_draft &&
      !page.draft_has_conversion_loss &&
      !blockBodyDirty &&
      page.raw_markdown != null
    );
  }

  /** An untouched empty document stays childless so publishing it is a no-op. */
  function currentBlockDoc(): unknown {
    const page = current();
    if (!blockBodyDirty && (!page.doc.content || page.doc.content.length === 0)) {
      return { type: 'doc' };
    }
    const json = surface()?.getJSON();
    if (!json) throw new Error('The editor is not ready.');
    return toWire(json);
  }

  function bodyPayload(forPublish: boolean): Record<string, unknown> {
    const page = current();
    if (preserveHtmlDraft()) return {};
    if (preserveSourceMarkdown() && (!forPublish || page.lossless)) {
      return { markdown: page.raw_markdown };
    }
    if (mode.value === 'blocks') return { doc: currentBlockDoc() };
    return {
      markdown: currentMarkdown(),
      ...(page.editor !== 'markdown' && { switch_to_markdown: true }),
    };
  }

  function tokens(): { expected_revision_count: number; expected_draft_generation: number } {
    const page = current();
    return {
      expected_revision_count: page.revision_count,
      expected_draft_generation: page.draft_generation,
    };
  }

  /* ── Failure handling ── */

  function recover(error: unknown): void {
    if (CONFLICT_CODES.has(errorCode(error))) {
      const data = (error as EditorRequestError).data;
      conflict.value =
        (typeof data.error === 'string' && data.error) ||
        'Load the published page or discard the private draft to continue.';
      status.value = 'conflict';
    } else {
      failed.value = true;
      errorNotice.value = errorMessage(error, 'The editor request failed.');
      status.value = conflict.value ? 'conflict' : 'error';
    }
  }

  /* ── Draft autosave ── */

  async function save(force = false, confirmLoss = false): Promise<void> {
    clearTimeout(timer);
    if (phase.value !== 'ready') return;
    if (flight) {
      await flight;
      if (failed.value || conflict.value || navigating.value || signal.aborted) return;
      if (!force) return; // the in-flight save schedules any newer buffered change
    }
    if (signal.aborted || navigating.value || conflict.value || version === saved || (busy.value && !force)) {
      return;
    }
    const sending = version;
    let data: Record<string, unknown>;
    try {
      data = {
        name: title.value,
        ...tokens(),
        ...bodyPayload(false),
        ...(confirmLoss && { confirm_conversion_loss: true }),
      };
    } catch (error) {
      recover(error);
      return;
    }
    const expectedRevision = data.expected_revision_count as number;
    const expectedGeneration = data.expected_draft_generation as number;
    status.value = 'saving';
    flight = (async () => {
      try {
        // Not tied to the session signal: a save in flight when the page is
        // left still completes, and its tokens feed the final flush.
        const result = await editorRequest(draftUrl, { method: 'POST', body: data });
        if (
          !isCounter(result.draft_generation) ||
          !isCounter(result.revision_count) ||
          result.revision_count !== expectedRevision ||
          result.draft_generation <= expectedGeneration
        ) {
          throw new Error('Incomplete autosave acknowledgement.');
        }
        const warnings = stringList(result.conversion_warnings);
        patchState({
          draft_generation: result.draft_generation,
          revision_count: result.revision_count,
          name: data.name as string,
          has_private_draft: true,
          ...(warnings && { conversion_warnings: warnings }),
          ...(typeof result.lossless === 'boolean' && { lossless: result.lossless }),
          ...(typeof result.draft_has_conversion_loss === 'boolean' && {
            draft_has_conversion_loss: result.draft_has_conversion_loss,
          }),
          ...(typeof result.markdown_has_scene_loss === 'boolean' && {
            markdown_has_scene_loss: result.markdown_has_scene_loss,
          }),
          ...(typeof result.draft_has_block_only_scene === 'boolean' && {
            draft_has_block_only_scene: result.draft_has_block_only_scene,
          }),
          ...(typeof result.html_draft === 'boolean' && { html_draft: result.html_draft }),
        });
        saved = sending;
        if (signal.aborted) return;
        status.value = saved === version ? 'saved' : 'unsaved';
      } catch (error) {
        if (signal.aborted) return;
        if (errorCode(error) === 'conversion_loss_confirmation_required') {
          failed.value = true;
          status.value = 'confirm';
          const warnings =
            stringList((error as EditorRequestError).data.warnings) ?? current().conversion_warnings;
          lossPrompt.value ??= { kind: 'draft', warnings };
        } else {
          recover(error);
        }
      }
    })();
    await flight;
    flight = null;
    if (
      !signal.aborted &&
      !busy.value &&
      !navigating.value &&
      !conflict.value &&
      !failed.value &&
      saved !== version
    ) {
      clearTimeout(timer);
      timer = setTimeout(() => void save(), AUTOSAVE_DELAY);
    }
  }

  function saveNow(): void {
    if (failed.value && !conflict.value && version !== saved) {
      failed.value = false;
      errorNotice.value = null;
    }
    void save(true);
  }

  /** Runs a blocking operation with the canvas locked. */
  async function exclusive(run: () => Promise<void>): Promise<void> {
    busy.value = true;
    try {
      await run();
    } catch (error) {
      if (!signal.aborted) recover(error);
    } finally {
      busy.value = false;
    }
  }

  const staleConflict = (message: string) => (current().private_draft_stale ? message : null);

  /* ── Loading and reloading ── */

  async function load(): Promise<void> {
    phase.value = 'loading';
    loadError.value = '';
    try {
      const next = await editorRequest(stateUrl, { signal });
      signal.throwIfAborted();
      if (!validPageState(next, requestedMode)) throw new Error('Invalid editor page state.');
      renderEditor(next, requestedMode);
      state.value = next;
      mode.value = requestedMode;
      title.value = next.name;
      resetMetadata();
      conflict.value = staleConflict('The published page changed since this draft was saved.');
      failed.value = false;
      version = saved = 0;
      status.value = restingStatus();
      phase.value = 'ready';
    } catch (error) {
      if (signal.aborted) return;
      loadError.value = errorMessage(error, 'The editor could not be opened.');
      phase.value = 'error';
    }
  }

  async function reloadLatest(): Promise<void> {
    if (locked.value) return;
    await exclusive(async () => {
      const next = await editorRequest(stateUrl, { signal });
      signal.throwIfAborted();
      const nextMode = mode.value;
      if (!validPageState(next, nextMode)) throw new Error('Invalid editor page state.');
      renderEditor(next, nextMode);
      adoptState(next);
      title.value = next.name;
      conflict.value = staleConflict('Discard the stale private draft to continue editing.');
      failed.value = false;
      errorNotice.value = null;
      version = saved = 0;
      clearTimeout(timer);
      status.value = restingStatus();
    });
  }

  /* ── Discard ── */

  async function discard(keepMetadata = false): Promise<void> {
    if (locked.value || phase.value !== 'ready') return;
    await exclusive(async () => {
      status.value = 'saving';
      clearTimeout(timer);
      if (flight) await flight;
      const page = current();
      // Pinned to the generation this tab has seen, so a stale tab can never
      // delete a newer draft it has not inspected.
      const result = await editorRequest(draftUrl, {
        method: 'DELETE',
        body: {
          expected_draft_generation: page.draft_generation,
          ...(page.draft && { unpublished: true }),
        },
        signal,
      });
      signal.throwIfAborted();
      if (page.draft && result.discarded === true) {
        version = saved = 0;
        navigating.value = true;
        invalidateNavBook(screen.book_id);
        pushToast('Draft discarded', { variant: 'success' });
        router.visit(screen.cancel_url);
        return;
      }
      const next = result.page;
      const nextMode = mode.value;
      if (!validPageState(next, nextMode)) throw new Error('Incomplete discard response.');
      renderEditor(next, nextMode);
      if (keepMetadata && !page.draft) {
        adoptState(next);
      } else {
        state.value = next;
        resetMetadata();
      }
      conflict.value = staleConflict('Discard the stale private draft to continue editing.');
      failed.value = false;
      errorNotice.value = null;
      version = saved = 0;
      title.value = next.name;
      status.value = restingStatus();
      pushToast('Draft discarded');
    });
  }

  /* ── Stale draft recovery ── */

  async function restoreStaleDraft(): Promise<void> {
    const stale = state.value?.stale_draft;
    if (!stale || locked.value) return;
    await exclusive(async () => {
      status.value = 'saving';
      if (flight) await flight;
      const result = await editorRequest(rebaseUrl, { method: 'POST', body: tokens(), signal });
      signal.throwIfAborted();
      const page = result.page as Partial<EditorPageState> | undefined;
      const targetMode: EditorMode =
        (typeof stale.raw_markdown === 'string' && !page?.html_draft) ||
        (mode.value === 'markdown' && page?.draft_mode === 'markdown' && !page?.html_draft)
          ? 'markdown'
          : 'blocks';
      if (!validPageState(page, targetMode)) throw new Error('Incomplete rebase response.');
      renderEditor(page, targetMode);
      adoptState(page);
      mode.value = targetMode;
      title.value = page.name;
      conflict.value = staleConflict('Discard or recover the stale private draft to continue editing.');
      failed.value = false;
      errorNotice.value = null;
      version += 1;
      saved = version;
      clearTimeout(timer);
      status.value = conflict.value ? 'conflict' : 'saved';
      if (!conflict.value) pushToast('Draft restored', { variant: 'success' });
    });
  }

  /* ── Mode switch ── */

  async function switchMode(target: EditorMode): Promise<void> {
    if (locked.value || conflict.value || phase.value !== 'ready' || target === mode.value) return;
    await exclusive(async () => {
      failed.value = false;
      errorNotice.value = null;
      await save(true);
      if (conflict.value || failed.value || navigating.value || signal.aborted) return;
      const next = await editorRequest(stateUrl, { signal });
      signal.throwIfAborted();
      if (!validPageState(next, target)) throw new Error('Invalid editor page state.');
      renderEditor(next, target);
      adoptState(next);
      mode.value = target;
      title.value = next.name;
      version = saved = 0;
      conflict.value = staleConflict('The published page changed since this draft was saved.');
      status.value = restingStatus();
    });
  }

  /* ── Lossy conversions ── */

  /** Abandons a Markdown save that would drop a drawing scene and reopens the blocks. */
  async function keepDrawing(): Promise<void> {
    lossPrompt.value = null;
    if (locked.value) return;
    const pendingTitle = title.value !== current().name ? title.value : null;
    await exclusive(async () => {
      const next = await editorRequest(stateUrl, { signal });
      signal.throwIfAborted();
      if (!validPageState(next, 'blocks')) throw new Error('Invalid editor page state.');
      renderEditor(next, 'blocks');
      adoptState(next);
      mode.value = 'blocks';
      conflict.value = staleConflict('Discard the stale private draft to continue editing.');
      failed.value = false;
      errorNotice.value = null;
      clearTimeout(timer);
      const keepTitle = pendingTitle !== null && pendingTitle !== next.name;
      title.value = keepTitle ? (pendingTitle as string) : next.name;
      if (conflict.value) {
        version = keepTitle ? 1 : 0;
        saved = 0;
        status.value = 'conflict';
      } else if (keepTitle) {
        version += 1;
        status.value = 'unsaved';
        timer = setTimeout(() => void save(), AUTOSAVE_DELAY);
      } else {
        version = saved = 0;
        status.value = restingStatus();
      }
    });
  }

  function confirmLoss(): void {
    const prompt = lossPrompt.value;
    lossPrompt.value = null;
    if (!prompt) return;
    if (prompt.kind === 'draft') {
      failed.value = false;
      errorNotice.value = null;
      void save(true, true);
    } else {
      void publish(true);
    }
  }

  function dismissLoss(): void {
    const prompt = lossPrompt.value;
    lossPrompt.value = null;
    if (prompt?.kind === 'publish' && status.value === 'confirm') {
      status.value = version === saved ? restingStatus() : 'unsaved';
    }
  }

  /* ── Publish ── */

  async function publish(confirmed = false): Promise<void> {
    if (locked.value || conflict.value || signal.aborted || phase.value !== 'ready') return;
    const page = current();
    const htmlPreserved = preserveHtmlDraft();
    const markdownDiscardsScene =
      !htmlPreserved &&
      mode.value === 'markdown' &&
      page.markdown_has_scene_loss &&
      (page.draft_has_block_only_scene || currentMarkdown() !== (page.published_markdown ?? ''));
    const htmlDiscardsScene = htmlPreserved && Boolean(page.markdown_has_scene_loss);
    const lossy =
      (!htmlPreserved &&
        ((mode.value === 'blocks' && !page.lossless) || page.draft_has_conversion_loss || lossySourceSwitch())) ||
      htmlDiscardsScene ||
      markdownDiscardsScene;
    if (lossy && !confirmed) {
      const warnings = [...page.conversion_warnings];
      if ((markdownDiscardsScene || htmlDiscardsScene) && !warnings.includes(SCENE_WARNING)) {
        warnings.push(SCENE_WARNING);
      }
      if (warnings.length > 0) {
        lossPrompt.value = { kind: 'publish', warnings };
        return;
      }
    }
    busy.value = true;
    clearTimeout(timer);
    try {
      if (flight) await flight;
      signal.throwIfAborted();
      if (conflict.value || navigating.value) return;
      status.value = 'publishing';
      failed.value = false;
      errorNotice.value = null;
      const result = await editorRequest(publishUrl, {
        method: 'POST',
        body: {
          ...metadata(),
          name: title.value,
          ...tokens(),
          ...bodyPayload(true),
          confirm_conversion_loss: confirmed,
        },
        signal,
      });
      signal.throwIfAborted();
      if (!validSameOriginUrl(result.page_url)) throw new Error('Incomplete publish response.');
      version = saved = 0;
      navigating.value = true;
      invalidateNavBook(screen.book_id);
      pushToast('Page published', { variant: 'success' });
      router.visit(result.page_url);
    } catch (error) {
      if (signal.aborted) return;
      if (errorCode(error) === 'conversion_loss_confirmation_required') {
        const warnings = stringList((error as EditorRequestError).data.warnings);
        patchState({ lossless: false, ...(warnings && { conversion_warnings: warnings }) });
        status.value = 'confirm';
        lossPrompt.value = { kind: 'publish', warnings: current().conversion_warnings };
      } else {
        recover(error);
      }
    } finally {
      busy.value = false;
    }
  }

  /* ── Templates ── */

  async function insertTemplate(id: number | bigint | string): Promise<void> {
    if (locked.value || conflict.value || insertingTemplate.value || phase.value !== 'ready') return;
    const targetMode = mode.value;
    const targetKey = editorKey.value;
    insertingTemplate.value = true;
    templateNotice.value = null;
    try {
      const result = await editorRequest(
        `/ajax/editor/templates/${encodeURIComponent(String(id))}?mode=${targetMode}`,
        { signal },
      );
      if (locked.value || conflict.value || signal.aborted || targetKey !== editorKey.value || targetMode !== mode.value) {
        return;
      }
      const warnings = stringList(result.conversion_warnings);
      if (typeof result.lossless !== 'boolean' || !warnings) {
        throw new Error('Invalid template conversion response.');
      }
      if (targetMode === 'blocks') {
        const doc = result.doc;
        if (!validDocNode(doc) || doc.type !== 'doc') throw new Error('Invalid template document.');
        if (doc.content?.length) {
          const converted = toEditor(doc) as WireNode;
          if (!surface()?.insertContent(converted.content)) {
            throw new Error('The template could not be inserted here.');
          }
        }
      } else {
        if (typeof result.markdown !== 'string') throw new Error('Invalid template Markdown.');
        // At the caret when the source has one; otherwise after everything else.
        if (!surface()?.insertMarkdown?.(result.markdown)) {
          const existing = markdown.value.replace(/\s+$/u, '');
          onMarkdownChanged(existing ? `${existing}\n\n${result.markdown}` : result.markdown);
        }
      }
      if (result.lossless) pushToast('Template inserted', { variant: 'success' });
      else templateNotice.value = { text: 'Some template formatting could not be preserved.', warnings };
    } catch (error) {
      if (signal.aborted) return;
      templateNotice.value = {
        text: errorMessage(error, 'The template could not be inserted.'),
        warnings: (error instanceof EditorRequestError && stringList(error.data.conversion_warnings)) || [],
      };
    } finally {
      insertingTemplate.value = false;
    }
  }

  /* ── Leaving ── */

  const hasUnsavedBody = () => version !== saved;
  const dirty = () => busy.value || Boolean(flight) || version !== saved || hasMetadataChanges.value;

  /**
   * Sends the last buffered change as the page is left. The payload is taken
   * now, while the canvas still exists; the request outlives the component.
   */
  function flushOnLeave(): void {
    clearTimeout(timer);
    if (phase.value !== 'ready' || navigating.value || conflict.value || failed.value || !hasUnsavedBody()) return;
    let body: Record<string, unknown>;
    try {
      body = { name: title.value, ...bodyPayload(false) };
    } catch {
      return;
    }
    const pending = flight;
    const read = () => state.value;
    void (async () => {
      try {
        if (pending) await pending;
        const page = read();
        if (!page || version === saved || conflict.value) return;
        await editorRequest(draftUrl, {
          method: 'POST',
          body: {
            ...body,
            expected_revision_count: page.revision_count,
            expected_draft_generation: page.draft_generation,
          },
        });
      } catch {
        // Best effort: the previous autosave is at most two seconds old.
      }
    })();
  }

  onBeforeUnmount(() => {
    flushOnLeave();
    clearTimeout(timer);
    controller.abort();
  });

  return {
    // state
    phase,
    loadError,
    state,
    mode,
    title,
    markdown,
    blockContent,
    editorKey,
    status,
    busy,
    locked,
    navigating,
    conflict,
    errorNotice,
    templateNotice,
    lossPrompt,
    lossWarning,
    sceneWarning,
    insertingTemplate,
    meta,
    canSwitchMode,
    canDiscard,
    canKeepSettingsOnDiscard,
    hasMetadataChanges,
    // actions
    load,
    onBlocksChanged,
    onMarkdownChanged,
    onTitleChanged,
    setTags,
    setTemplate,
    setSummary,
    saveNow,
    publish,
    switchMode,
    reloadLatest,
    discard,
    restoreStaleDraft,
    keepDrawing,
    confirmLoss,
    dismissLoss,
    insertTemplate,
    dirty,
  };
}

export type EditorSession = ReturnType<typeof useEditorSession>;
