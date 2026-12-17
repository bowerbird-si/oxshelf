<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { router, usePage } from '@inertiajs/vue3';
import { useEventListener } from '@vueuse/core';
import { CircleAlert, Copy, Download, History, Images, Info, PanelRight, RefreshCw, RotateCcw, Trash2, TriangleAlert, X } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import {
  AlertDialog,
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  EmptyState,
  Skeleton,
  Switch,
  Tooltip,
} from '@/components/ui';
import { modKey } from '@/components/shell/platform';
import { useToast } from '@/composables/useToast';
import { stringifyLosslessJson } from '@/editor-schema.js';
import { cn } from '@/lib/utils';
import type { BreadcrumbItem, SharedProps } from '@/types/inertia';
import EditorInspectorSheet from './EditorInspectorSheet.vue';
import OxEditor from './OxEditor.vue';
import type { EditorMode, EditorScreen, OutlineItem } from './editorKit';
import { useEditorSession, type SaveStatus } from './useEditorSession';

/**
 * The page editor for a signed-in author: the app bar controls, the writing
 * canvas and every prompt of the save protocol (conflicts, lossy conversions,
 * discarding, leaving with unpublished settings).
 */
const props = defineProps<{
  screen: EditorScreen;
}>();

const page = usePage<SharedProps>();
const toast = useToast();

const canvas = ref<InstanceType<typeof OxEditor> | null>(null);

const {
  phase,
  loadError,
  state,
  mode,
  title,
  markdown,
  blockContent,
  editorKey,
  status,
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
} = useEditorSession(props.screen, () => canvas.value);

onMounted(() => void load());

/* ── App bar ── */

const breadcrumbs = computed<BreadcrumbItem[]>(() => [
  ...(page.props.breadcrumbs ?? []).map((crumb) => ({ ...crumb, current: false })),
  { label: title.value.trim() || 'Untitled', current: true },
]);

const STATUS: Record<SaveStatus, { label: string; dot: string }> = {
  none: { label: '', dot: '' },
  saved: { label: 'Draft saved', dot: 'bg-success' },
  unsaved: { label: 'Unsaved changes', dot: 'bg-warning' },
  saving: { label: 'Saving…', dot: 'bg-muted-foreground animate-pulse' },
  publishing: { label: 'Publishing…', dot: 'bg-primary animate-pulse' },
  conflict: { label: 'Not saving: conflict', dot: 'bg-destructive' },
  confirm: { label: 'Waiting for you', dot: 'bg-warning' },
  error: { label: 'Not saved', dot: 'bg-destructive' },
};
const statusView = computed(() => STATUS[status.value]);

const MODES: { value: EditorMode; label: string }[] = [
  { value: 'blocks', label: 'Visual' },
  { value: 'markdown', label: 'Markdown' },
];
const ready = computed(() => phase.value === 'ready');
const canPublish = computed(() => ready.value && !locked.value && !conflict.value);

/* ── Inspector ── */

const inspectorOpen = ref(false);
const stats = computed(() => canvas.value?.stats ?? { words: 0, characters: 0, minutes: 0 });
const outline = computed(() => canvas.value?.outline ?? []);

function jumpTo(item: OutlineItem): void {
  canvas.value?.jumpTo(item);
}

/* ── Conflicts and the stale draft ── */

const staleOpen = ref(false);
const stale = computed(() => state.value?.stale_draft ?? null);

const staleText = computed(() => {
  const draft = stale.value;
  if (!draft) return '';
  if (typeof draft.raw_markdown === 'string') return draft.raw_markdown;
  if (typeof draft.raw_html === 'string') return draft.raw_html;
  return staleJson(true);
});
const staleKind = computed(() => {
  const draft = stale.value;
  if (typeof draft?.raw_markdown === 'string') return 'Markdown';
  if (typeof draft?.raw_html === 'string') return 'HTML';
  return 'Blocks';
});

function staleJson(pretty = false): string {
  const draft = stale.value;
  if (!draft) return '';
  if (!pretty) return stringifyLosslessJson({ title: draft.title, doc: draft.doc });
  try {
    return JSON.stringify(draft.doc, (_key, value) => (typeof value === 'bigint' ? value.toString() : value), 2);
  } catch {
    return stringifyLosslessJson(draft.doc);
  }
}

function copyStale(): void {
  navigator.clipboard.writeText(staleText.value).then(
    () => toast.success('Draft copied'),
    () => toast.error('The draft could not be copied.'),
  );
}

function downloadStale(): void {
  const blob = new Blob([staleJson()], { type: 'application/json' });
  const url = URL.createObjectURL(blob);
  const link = document.createElement('a');
  link.href = url;
  link.download = `draft-page-${props.screen.id}.json`;
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

async function restoreStale(): Promise<void> {
  staleOpen.value = false;
  await restoreStaleDraft();
}

/* ── Discard ── */

const discardOpen = ref(false);
const keepSettings = ref(true);

function askDiscard(): void {
  inspectorOpen.value = false;
  keepSettings.value = true;
  discardOpen.value = true;
}

function confirmDiscard(): void {
  void discard(canKeepSettingsOnDiscard.value && keepSettings.value);
}

const discardDescription = computed(() =>
  state.value?.draft
    ? 'This page has never been published. Discarding the draft deletes the page.'
    : 'Your unpublished changes are removed and the editor returns to the published page.',
);

/* ── Lossy conversions ── */

const publishLossOpen = computed(() => lossPrompt.value?.kind === 'publish');
const draftLossOpen = computed(() => lossPrompt.value?.kind === 'draft');
const lossWarnings = computed(() => lossPrompt.value?.warnings ?? []);
const warningsOpen = ref(false);

/* ── Keys ── */

const overlayOpen = () =>
  Boolean(document.querySelector('[role="dialog"][data-state="open"], [role="alertdialog"][data-state="open"]'));

useEventListener(
  window,
  'keydown',
  (event: KeyboardEvent) => {
    if (event.isComposing || event.altKey || event.shiftKey || !(event.metaKey || event.ctrlKey)) return;
    const key = event.key.toLowerCase();
    if (key === 's') {
      // Always ours: the browser's "save page" dialog has no use here.
      event.preventDefault();
      event.stopPropagation();
      if (ready.value) saveNow();
    } else if (key === 'enter' && ready.value && !overlayOpen()) {
      event.preventDefault();
      event.stopPropagation();
      void publish();
    }
  },
  { capture: true },
);

/* ── Leaving ── */

// Body edits are flushed on the way out; settings only exist in this tab.
const leaveOpen = ref(false);
let pendingLeave: { url: string } | null = null;
let leaveConfirmed = false;

const blocksLeave = () =>
  ready.value && !navigating.value && (hasMetadataChanges.value || status.value === 'error' || (Boolean(conflict.value) && dirty()));

const stopBefore = router.on('before', (event) => {
  if (leaveConfirmed || !blocksLeave()) return;
  const visit = event.detail.visit;
  if (visit.method !== 'get') return;
  event.preventDefault();
  pendingLeave = { url: visit.url.href };
  leaveOpen.value = true;
});
onBeforeUnmount(stopBefore);

function confirmLeave(): void {
  const target = pendingLeave;
  pendingLeave = null;
  if (!target) return;
  leaveConfirmed = true;
  router.visit(target.url);
}

useEventListener(window, 'beforeunload', (event: BeforeUnloadEvent) => {
  if (!ready.value || navigating.value || !dirty()) return;
  event.preventDefault();
});

const leaveDescription = computed(() =>
  hasMetadataChanges.value
    ? 'Tags, the template setting and the revision summary are only saved when you publish. Your writing is kept as a draft.'
    : 'The last changes could not be saved. If you leave now they are lost.',
);

watch(phase, (value) => {
  if (value !== 'ready') inspectorOpen.value = false;
});

const noticeBase = 'mb-4 flex items-start gap-2.5 rounded-xl border px-3.5 py-3 text-[0.8125rem] leading-relaxed';
</script>

<template>
  <AppLayout full-bleed :title="title.trim() ? `Editing ${title.trim()}` : 'Editing page'" :breadcrumbs="breadcrumbs">
    <template #actions>
      <span
        class="mr-1 hidden min-w-0 items-center gap-1.5 text-xs whitespace-nowrap text-muted-foreground md:inline-flex"
        role="status"
        aria-live="polite"
      >
        <template v-if="ready && statusView.label">
          <span :class="cn('size-1.5 shrink-0 rounded-full', statusView.dot)" aria-hidden="true" />
          {{ statusView.label }}
        </template>
      </span>

      <div
        v-if="ready && canSwitchMode"
        class="hidden h-8 items-center gap-0.5 rounded-lg bg-muted p-[3px] sm:inline-flex"
        role="radiogroup"
        aria-label="Editor"
      >
        <button
          v-for="option in MODES"
          :key="option.value"
          type="button"
          role="radio"
          :aria-checked="mode === option.value"
          :disabled="locked || Boolean(conflict)"
          class="inline-flex h-full items-center rounded-md px-2.5 text-xs font-medium text-muted-foreground outline-none transition-[color,background-color,box-shadow] hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40 disabled:pointer-events-none disabled:opacity-60 aria-checked:bg-card aria-checked:text-foreground aria-checked:shadow-xs dark:aria-checked:bg-accent"
          @click="switchMode(option.value)"
        >
          {{ option.label }}
        </button>
      </div>

      <Tooltip content="Image gallery">
        <Button variant="ghost" size="icon-sm" aria-label="Image gallery" :disabled="!ready || locked" @click="canvas?.openMedia()">
          <Images aria-hidden="true" />
        </Button>
      </Tooltip>

      <Tooltip content="Page details">
        <Button
          variant="ghost"
          size="icon-sm"
          class="relative"
          aria-label="Page details"
          :disabled="!ready"
          @click="inspectorOpen = true"
        >
          <PanelRight aria-hidden="true" />
          <span
            v-if="hasMetadataChanges"
            class="absolute top-1.5 right-1.5 size-1.5 rounded-full bg-warning ring-2 ring-background"
            aria-hidden="true"
          />
        </Button>
      </Tooltip>

      <Button variant="ghost" size="sm" class="max-sm:hidden" :href="props.screen.cancel_url">Close</Button>

      <Tooltip content="Publish" :keys="[modKey, '↵']">
        <Button size="sm" :loading="status === 'publishing'" :disabled="!canPublish" @click="publish()">Publish</Button>
      </Tooltip>
    </template>

    <!-- Loading -->
    <div v-if="phase === 'loading'" class="mx-auto w-full max-w-[43rem] px-6 pt-10" role="status" aria-label="Opening the editor">
      <Skeleton class="h-9 w-3/5" />
      <div class="mt-8 flex flex-col gap-3">
        <Skeleton class="h-4 w-full" />
        <Skeleton class="h-4 w-11/12" />
        <Skeleton class="h-4 w-4/5" />
        <Skeleton class="mt-4 h-4 w-full" />
        <Skeleton class="h-4 w-2/3" />
      </div>
    </div>

    <!-- Could not open -->
    <div v-else-if="phase === 'error'" class="mx-auto w-full max-w-md px-6 pt-16">
      <EmptyState :icon="CircleAlert" title="The editor could not be opened" :description="loadError">
        <div class="flex items-center gap-2">
          <Button variant="outline" size="sm" :href="props.screen.cancel_url">Back to the page</Button>
          <Button size="sm" @click="load()">
            <RefreshCw aria-hidden="true" />
            Try again
          </Button>
        </div>
      </EmptyState>
    </div>

    <OxEditor
      v-else
      :key="editorKey"
      ref="canvas"
      :page-id="props.screen.id"
      :mode="mode"
      :title="title"
      :content="blockContent"
      :markdown="markdown"
      :locked="locked"
      @update:title="onTitleChanged"
      @update:markdown="onMarkdownChanged"
      @blocks-changed="onBlocksChanged"
      @save="saveNow"
    >
      <template #alerts>
        <div
          v-if="conflict"
          :class="cn(noticeBase, 'flex-wrap border-warning/35 bg-warning/8')"
          role="alert"
        >
          <TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
          <div class="min-w-48 flex-1">
            <p class="font-medium text-foreground">This page changed while you were editing</p>
            <p class="text-muted-foreground">{{ conflict }}</p>
          </div>
          <div class="flex w-full flex-wrap items-center gap-1.5 pl-6.5 sm:w-auto sm:pl-0">
            <Button variant="outline" size="xs" :disabled="locked" @click="reloadLatest()">
              <RefreshCw aria-hidden="true" />
              Reload latest
            </Button>
            <Button v-if="stale" variant="outline" size="xs" :disabled="locked" @click="staleOpen = true">
              <History aria-hidden="true" />
              View my draft
            </Button>
            <Button
              v-if="canDiscard"
              variant="ghost"
              size="xs"
              class="text-destructive hover:bg-destructive/10 hover:text-destructive"
              :disabled="locked"
              @click="askDiscard"
            >
              Discard draft
            </Button>
          </div>
        </div>

        <div v-if="errorNotice" :class="cn(noticeBase, 'border-destructive/30 bg-destructive/6')" role="alert">
          <CircleAlert class="mt-0.5 size-4 shrink-0 text-destructive" aria-hidden="true" />
          <p class="flex-1 text-foreground">{{ errorNotice }}</p>
          <Button v-if="!conflict" variant="outline" size="xs" :disabled="locked" @click="saveNow()">Try again</Button>
        </div>

        <div v-if="meta.conflicts.length" :class="cn(noticeBase, 'border-warning/35 bg-warning/8')" role="status">
          <TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
          <p class="flex-1 text-foreground">
            The published {{ meta.conflicts.join(' and ') }} changed since you opened the editor. Publishing replaces
            {{ meta.conflicts.length > 1 ? 'them' : 'it' }} with your version.
          </p>
        </div>

        <div v-if="lossWarning" :class="cn(noticeBase, 'bg-muted/40')" role="status">
          <Info class="mt-0.5 size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
          <div class="min-w-0 flex-1">
            <p class="text-foreground">{{ lossWarning.text }}</p>
            <template v-if="lossWarning.warnings.length">
              <button
                type="button"
                class="mt-0.5 rounded-sm text-xs font-medium text-muted-foreground underline-offset-2 outline-none hover:text-foreground hover:underline focus-visible:ring-[3px] focus-visible:ring-ring/40"
                :aria-expanded="warningsOpen"
                @click="warningsOpen = !warningsOpen"
              >
                {{ warningsOpen ? 'Hide details' : `Show ${lossWarning.warnings.length} ${lossWarning.warnings.length === 1 ? 'detail' : 'details'}` }}
              </button>
              <ul v-if="warningsOpen" class="mt-1.5 list-disc pl-4 text-xs text-muted-foreground">
                <li v-for="warning in lossWarning.warnings" :key="warning">{{ warning }}</li>
              </ul>
            </template>
          </div>
        </div>

        <div v-if="sceneWarning" :class="cn(noticeBase, 'border-warning/35 bg-warning/8')" role="status">
          <TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
          <p class="flex-1 text-foreground">
            This page holds a drawing that Markdown cannot store. Publishing from Markdown keeps its picture but not the
            editable scene.
          </p>
        </div>

        <div v-if="templateNotice" :class="cn(noticeBase, 'bg-muted/40')" role="status">
          <Info class="mt-0.5 size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
          <div class="min-w-0 flex-1">
            <p class="text-foreground">{{ templateNotice.text }}</p>
            <ul v-if="templateNotice.warnings.length" class="mt-1 list-disc pl-4 text-xs text-muted-foreground">
              <li v-for="warning in templateNotice.warnings" :key="warning">{{ warning }}</li>
            </ul>
          </div>
          <Button variant="ghost" size="icon-xs" aria-label="Dismiss" @click="templateNotice = null">
            <X aria-hidden="true" />
          </Button>
        </div>
      </template>
    </OxEditor>

    <EditorInspectorSheet
      v-if="state"
      v-model:open="inspectorOpen"
      :page-id="props.screen.id"
      :mode="mode"
      :tags="meta.tags"
      :template="meta.template"
      :summary="meta.summary"
      :can-manage-templates="state.can_manage_templates"
      :has-pending-settings="hasMetadataChanges"
      :stats="stats"
      :outline="outline"
      :inserting-template="insertingTemplate"
      :can-discard="canDiscard"
      :delete-url="props.screen.delete_url"
      :disabled="locked"
      @update:tags="setTags"
      @update:template="setTemplate"
      @update:summary="setSummary"
      @insert-template="insertTemplate"
      @jump="jumpTo"
      @discard="askDiscard"
    />

    <!-- The draft that was overtaken by a newer published version -->
    <Dialog v-model:open="staleOpen">
      <DialogContent size="lg">
        <DialogHeader>
          <DialogTitle>Your earlier draft</DialogTitle>
          <DialogDescription>
            It was written against an older version of this page. Copy what you need, or restore it on top of the
            latest version.
          </DialogDescription>
        </DialogHeader>
        <template v-if="stale">
          <dl class="flex flex-wrap gap-x-6 gap-y-1 text-[0.8125rem]">
            <div class="flex gap-1.5">
              <dt class="text-muted-foreground">Title</dt>
              <dd class="font-medium text-foreground">{{ stale.title || 'Untitled' }}</dd>
            </div>
            <div class="flex gap-1.5">
              <dt class="text-muted-foreground">Format</dt>
              <dd class="font-medium text-foreground">{{ staleKind }}</dd>
            </div>
          </dl>
          <pre
            class="max-h-72 overflow-auto rounded-lg border bg-muted/40 p-3 font-mono text-xs leading-relaxed whitespace-pre-wrap text-foreground"
            tabindex="0"
            aria-label="Draft content"
          >{{ staleText }}</pre>
          <ul v-if="stale.conversion_warnings.length" class="list-disc pl-4 text-xs text-muted-foreground">
            <li v-for="warning in stale.conversion_warnings" :key="warning">{{ warning }}</li>
          </ul>
        </template>
        <DialogFooter class="gap-2 sm:justify-between">
          <div class="flex items-center gap-1.5">
            <Button variant="outline" size="sm" @click="copyStale">
              <Copy aria-hidden="true" />
              Copy
            </Button>
            <Button variant="outline" size="sm" @click="downloadStale">
              <Download aria-hidden="true" />
              Download JSON
            </Button>
          </div>
          <Button size="sm" :disabled="locked" @click="restoreStale">
            <RotateCcw aria-hidden="true" />
            Restore this draft
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>

    <AlertDialog
      v-model:open="discardOpen"
      title="Discard this draft?"
      :description="discardDescription"
      confirm-label="Discard draft"
      destructive
      @confirm="confirmDiscard"
    >
      <label v-if="canKeepSettingsOnDiscard" class="flex items-center justify-between gap-3 text-[0.8125rem] text-foreground">
        Keep my unpublished tag and template changes
        <Switch v-model="keepSettings" />
      </label>
    </AlertDialog>

    <AlertDialog
      :open="publishLossOpen"
      title="Publish with some formatting lost?"
      description="Parts of this page cannot be carried over exactly. Publishing makes the change permanent in the new revision."
      confirm-label="Publish anyway"
      cancel-label="Keep editing"
      @update:open="!$event && dismissLoss()"
      @confirm="confirmLoss"
    >
      <ul v-if="lossWarnings.length" class="max-h-40 list-disc overflow-y-auto pl-4 text-[0.8125rem] text-muted-foreground">
        <li v-for="warning in lossWarnings" :key="warning">{{ warning }}</li>
      </ul>
    </AlertDialog>

    <!-- Saving Markdown would drop a drawing's scene: the choice has to be explicit. -->
    <Dialog :open="draftLossOpen">
      <DialogContent
        :show-close="false"
        @escape-key-down.prevent
        @pointer-down-outside.prevent
        @interact-outside.prevent
      >
        <DialogHeader>
          <DialogTitle>Keep the editable drawing?</DialogTitle>
          <DialogDescription>
            Markdown cannot store a drawing's scene. Saving this Markdown keeps the picture, but the drawing can no
            longer be edited.
          </DialogDescription>
        </DialogHeader>
        <ul v-if="lossWarnings.length" class="list-disc pl-4 text-[0.8125rem] text-muted-foreground">
          <li v-for="warning in lossWarnings" :key="warning">{{ warning }}</li>
        </ul>
        <DialogFooter class="gap-2">
          <Button variant="outline" size="sm" @click="confirmLoss">
            <Trash2 aria-hidden="true" />
            Drop the scene and save Markdown
          </Button>
          <Button size="sm" @click="keepDrawing()">Keep the drawing</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>

    <AlertDialog
      v-model:open="leaveOpen"
      title="Leave the editor?"
      :description="leaveDescription"
      confirm-label="Leave"
      cancel-label="Stay"
      @confirm="confirmLeave"
    />
  </AppLayout>
</template>
