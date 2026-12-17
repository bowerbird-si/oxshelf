<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, useId, watch } from 'vue';
import { ChevronLeft, ChevronRight, LayoutTemplate, Plus, Search, Trash2, X } from 'lucide-vue-next';
import { Button, Sheet, Skeleton, Switch } from '@/components/ui';
import PageAttachments from '@/components/wiki/PageAttachments.vue';
import { cn } from '@/lib/utils';
import {
  editorRequest,
  errorMessage,
  type DocStats,
  type EditorMode,
  type EditorTag,
  type OutlineItem,
} from './editorKit';

/**
 * The editor's side drawer: page settings that are saved on publish, template
 * insertion, attachments and facts about the document.
 */
const props = defineProps<{
  pageId: number;
  mode: EditorMode;
  tags: EditorTag[];
  template: boolean;
  summary: string;
  canManageTemplates: boolean;
  hasPendingSettings: boolean;
  stats: DocStats;
  outline: OutlineItem[];
  insertingTemplate: boolean;
  canDiscard: boolean;
  deleteUrl: string | null;
  disabled?: boolean;
}>();

const emit = defineEmits<{
  'update:tags': [tags: EditorTag[]];
  'update:template': [value: boolean];
  'update:summary': [value: string];
  'insert-template': [id: number | bigint];
  jump: [item: OutlineItem];
  discard: [];
}>();

const open = defineModel<boolean>('open', { default: false });

const MAX_TAGS = 50;
const templateSwitchId = useId();
const summaryId = useId();

/* ── Tags ── */

const tagList = ref<HTMLElement | null>(null);

function patchTag(index: number, patch: Partial<EditorTag>): void {
  emit(
    'update:tags',
    props.tags.map((tag, position) => (position === index ? { ...tag, ...patch } : tag)),
  );
}

function addTag(): void {
  if (props.tags.length >= MAX_TAGS) return;
  emit('update:tags', [...props.tags, { name: '', value: '' }]);
  void nextTick(() => {
    const inputs = tagList.value?.querySelectorAll<HTMLInputElement>('input[data-tag-name]');
    inputs?.[inputs.length - 1]?.focus();
  });
}

function removeTag(index: number): void {
  emit(
    'update:tags',
    props.tags.filter((_, position) => position !== index),
  );
}

/* ── Templates ── */

interface TemplateRow {
  id: number | bigint;
  name: string;
}

const templates = ref<TemplateRow[]>([]);
const templateSearch = ref('');
const templatePage = ref(1);
const templateTotal = ref(0);
const templateMore = ref(false);
const templatesLoading = ref(false);
const templatesError = ref('');
const templatesRequested = ref(false);
const insertingId = ref<string | null>(null);

let templateSequence = 0;
let templateTimer: ReturnType<typeof setTimeout> | undefined;

async function loadTemplates(page: number): Promise<void> {
  clearTimeout(templateTimer);
  const run = ++templateSequence;
  templatesRequested.value = true;
  templatesLoading.value = true;
  templatesError.value = '';
  try {
    const query = new URLSearchParams({ search: templateSearch.value, page: String(page) });
    const result = await editorRequest<{
      templates?: unknown;
      page?: unknown;
      total?: unknown;
      has_more?: unknown;
    }>(`/ajax/editor/templates?${query}`);
    if (run !== templateSequence) return;
    if (!Array.isArray(result.templates) || typeof result.has_more !== 'boolean') {
      throw new Error('Invalid template list.');
    }
    templates.value = result.templates.filter(
      (row): row is TemplateRow =>
        Boolean(row) && (typeof row.id === 'number' || typeof row.id === 'bigint') && typeof row.name === 'string',
    );
    templatePage.value = typeof result.page === 'number' ? result.page : page;
    templateTotal.value = Number(result.total ?? templates.value.length) || 0;
    templateMore.value = result.has_more;
  } catch (error) {
    if (run !== templateSequence) return;
    templatesError.value = errorMessage(error, 'Templates could not be loaded.');
    templates.value = [];
    templateMore.value = false;
    templatePage.value = 1;
  } finally {
    if (run === templateSequence) templatesLoading.value = false;
  }
}

watch(open, (value) => {
  if (value && !templatesRequested.value) void loadTemplates(1);
});
watch(templateSearch, () => {
  clearTimeout(templateTimer);
  templateSequence += 1;
  templatesLoading.value = true;
  templateTimer = setTimeout(() => void loadTemplates(1), 200);
});
watch(
  () => props.insertingTemplate,
  (value) => {
    if (!value) insertingId.value = null;
  },
);
onBeforeUnmount(() => clearTimeout(templateTimer));

function insertTemplate(row: TemplateRow): void {
  if (props.insertingTemplate || props.disabled) return;
  insertingId.value = String(row.id);
  emit('insert-template', row.id);
}

/* ── Document ── */

const number = new Intl.NumberFormat();
const readingTime = computed(() =>
  props.stats.minutes === 0 ? '—' : props.stats.minutes === 1 ? '1 min' : `${props.stats.minutes} min`,
);
const minLevel = computed(() => props.outline.reduce((min, item) => Math.min(min, item.level), 6));

const INDENT = ['pl-2', 'pl-5', 'pl-8', 'pl-11', 'pl-14', 'pl-14'];
function indent(level: number): string {
  return INDENT[Math.max(0, Math.min(INDENT.length - 1, level - minLevel.value))];
}

function jump(item: OutlineItem): void {
  if (item.pos === null) return;
  emit('jump', item);
  open.value = false;
}

const sectionTitle = 'text-[0.6875rem] font-medium tracking-wide text-muted-foreground uppercase';
const fieldClass =
  'h-8 w-full min-w-0 rounded-md border border-input bg-card px-2.5 text-[0.8125rem] text-foreground outline-none transition-[border-color,box-shadow] placeholder:text-muted-foreground/70 focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/30 dark:bg-input/20';
</script>

<template>
  <Sheet
    v-model:open="open"
    title="Page details"
    description="Settings are saved when you publish."
    class="w-[min(24rem,calc(100vw-2rem))]"
  >
    <div class="flex flex-col divide-y" :inert="props.disabled">
      <!-- Tags -->
      <section class="flex flex-col gap-2.5 px-4 py-4">
        <div class="flex items-center justify-between">
          <h3 :class="sectionTitle">Tags</h3>
          <span v-if="props.tags.length" class="text-xs text-muted-foreground tabular-nums">
            {{ props.tags.length }} / {{ MAX_TAGS }}
          </span>
        </div>
        <div v-if="props.tags.length" ref="tagList" class="flex flex-col gap-1.5">
          <div v-for="(tag, index) in props.tags" :key="index" class="flex items-center gap-1.5">
            <input
              :value="tag.name"
              data-tag-name
              type="text"
              maxlength="191"
              placeholder="Name"
              aria-label="Tag name"
              :class="fieldClass"
              @input="patchTag(index, { name: ($event.target as HTMLInputElement).value })"
            />
            <input
              :value="tag.value"
              type="text"
              maxlength="191"
              placeholder="Value (optional)"
              aria-label="Tag value"
              :class="fieldClass"
              @input="patchTag(index, { value: ($event.target as HTMLInputElement).value })"
            />
            <Button variant="ghost" size="icon-xs" class="shrink-0" aria-label="Remove tag" @click="removeTag(index)">
              <X aria-hidden="true" />
            </Button>
          </div>
        </div>
        <Button
          variant="outline"
          size="sm"
          class="self-start"
          :disabled="props.tags.length >= MAX_TAGS"
          @click="addTag"
        >
          <Plus aria-hidden="true" />
          Add tag
        </Button>
      </section>

      <!-- Publish settings -->
      <section class="flex flex-col gap-3 px-4 py-4">
        <h3 :class="sectionTitle">When you publish</h3>
        <div class="flex flex-col gap-1.5">
          <label :for="summaryId" class="text-[0.8125rem] font-medium text-foreground">Revision summary</label>
          <input
            :id="summaryId"
            :value="props.summary"
            type="text"
            maxlength="191"
            placeholder="What changed? (optional)"
            :class="fieldClass"
            @input="emit('update:summary', ($event.target as HTMLInputElement).value)"
          />
        </div>
        <div v-if="props.canManageTemplates" class="flex items-center justify-between gap-3">
          <label :for="templateSwitchId" class="flex flex-col gap-0.5">
            <span class="text-[0.8125rem] font-medium text-foreground">Use as a template</span>
            <span class="text-xs text-muted-foreground">Offer this page when others start a new one.</span>
          </label>
          <Switch
            :id="templateSwitchId"
            :model-value="props.template"
            @update:model-value="emit('update:template', $event)"
          />
        </div>
        <div v-if="props.hasPendingSettings" class="flex items-center gap-2 text-xs text-muted-foreground" role="status">
          <span class="size-1.5 shrink-0 rounded-full bg-warning" aria-hidden="true" />
          Unpublished settings. They are saved when you publish.
        </div>
      </section>

      <!-- Templates -->
      <section class="flex flex-col gap-2.5 px-4 py-4">
        <h3 :class="sectionTitle">Insert a template</h3>
        <div class="relative">
          <Search
            class="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground"
            aria-hidden="true"
          />
          <input
            v-model="templateSearch"
            type="search"
            maxlength="128"
            placeholder="Search templates"
            aria-label="Search templates"
            :class="cn(fieldClass, 'pl-8')"
          />
        </div>
        <div v-if="templatesLoading && templates.length === 0" class="flex flex-col gap-1.5">
          <Skeleton v-for="index in 3" :key="index" class="h-8" />
        </div>
        <div v-else-if="templatesError" class="text-[0.8125rem] text-destructive">{{ templatesError }}</div>
        <div v-else-if="templates.length === 0" class="text-[0.8125rem] text-muted-foreground">
          {{ templateSearch.trim() ? 'No templates match your search.' : 'No templates yet. Mark a page as a template to see it here.' }}
        </div>
        <ul v-else :class="cn('flex flex-col gap-px transition-opacity', templatesLoading && 'opacity-60')">
          <li v-for="row in templates" :key="String(row.id)">
            <button
              type="button"
              class="group/template flex h-8 w-full items-center gap-2 rounded-md px-2 text-left text-[0.8125rem] text-foreground outline-none transition-colors hover:bg-accent focus-visible:ring-[3px] focus-visible:ring-ring/40 disabled:pointer-events-none disabled:opacity-50"
              :disabled="props.insertingTemplate"
              @click="insertTemplate(row)"
            >
              <LayoutTemplate class="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
              <span class="min-w-0 flex-1 truncate">{{ row.name }}</span>
              <span class="shrink-0 text-xs text-muted-foreground opacity-0 transition-opacity group-hover/template:opacity-100 group-focus-visible/template:opacity-100">
                {{ insertingId === String(row.id) ? 'Inserting…' : 'Insert' }}
              </span>
            </button>
          </li>
        </ul>
        <div v-if="templatePage > 1 || templateMore" class="flex items-center justify-between">
          <span class="text-xs text-muted-foreground tabular-nums">
            {{ number.format(templateTotal) }} templates · page {{ templatePage }}
          </span>
          <div class="flex items-center gap-0.5">
            <Button
              variant="ghost"
              size="icon-xs"
              aria-label="Previous templates"
              :disabled="templatesLoading || templatePage <= 1"
              @click="loadTemplates(templatePage - 1)"
            >
              <ChevronLeft aria-hidden="true" />
            </Button>
            <Button
              variant="ghost"
              size="icon-xs"
              aria-label="Next templates"
              :disabled="templatesLoading || !templateMore"
              @click="loadTemplates(templatePage + 1)"
            >
              <ChevronRight aria-hidden="true" />
            </Button>
          </div>
        </div>
        <p v-if="props.mode === 'markdown' && templates.length" class="text-xs text-muted-foreground">
          In Markdown mode a template is added at the end of the document.
        </p>
      </section>

      <!-- Attachments -->
      <section class="flex flex-col gap-2.5 px-4 py-4">
        <h3 :class="sectionTitle">Attachments</h3>
        <PageAttachments v-if="open" :page-id="props.pageId" inline />
      </section>

      <!-- Document -->
      <section class="flex flex-col gap-3 px-4 py-4">
        <h3 :class="sectionTitle">Document</h3>
        <dl class="grid grid-cols-3 gap-2">
          <div class="flex flex-col gap-0.5 rounded-lg border bg-card px-2.5 py-2">
            <dt class="text-xs text-muted-foreground">Words</dt>
            <dd class="text-sm font-semibold text-foreground tabular-nums">{{ number.format(props.stats.words) }}</dd>
          </div>
          <div class="flex flex-col gap-0.5 rounded-lg border bg-card px-2.5 py-2">
            <dt class="text-xs text-muted-foreground">Characters</dt>
            <dd class="text-sm font-semibold text-foreground tabular-nums">{{ number.format(props.stats.characters) }}</dd>
          </div>
          <div class="flex flex-col gap-0.5 rounded-lg border bg-card px-2.5 py-2">
            <dt class="text-xs text-muted-foreground">Reading</dt>
            <dd class="text-sm font-semibold text-foreground tabular-nums">{{ readingTime }}</dd>
          </div>
        </dl>
        <div class="flex flex-col gap-1">
          <span class="text-[0.8125rem] font-medium text-foreground">Outline</span>
          <div v-if="props.outline.length === 0" class="text-[0.8125rem] text-muted-foreground">
            Headings you add appear here.
          </div>
          <ul v-else class="flex flex-col gap-px">
            <li v-for="(item, index) in props.outline" :key="index">
              <component
                :is="item.pos === null ? 'div' : 'button'"
                :type="item.pos === null ? undefined : 'button'"
                :class="
                  cn(
                    'flex min-h-7 w-full items-center rounded-md py-1 pr-2 text-left text-[0.8125rem] text-muted-foreground outline-none',
                    item.pos !== null && 'transition-colors hover:bg-accent hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40',
                    item.level === minLevel && 'font-medium text-foreground',
                    indent(item.level),
                  )
                "
                @click="jump(item)"
              >
                <span class="truncate">{{ item.text || 'Untitled heading' }}</span>
              </component>
            </li>
          </ul>
        </div>
      </section>

      <!-- Danger zone -->
      <section v-if="props.canDiscard || props.deleteUrl" class="flex flex-col gap-2.5 px-4 py-4">
        <h3 :class="sectionTitle">Draft</h3>
        <div class="flex flex-wrap items-center gap-2">
          <Button
            v-if="props.canDiscard"
            variant="outline"
            size="sm"
            class="text-destructive hover:bg-destructive/10 hover:text-destructive"
            @click="emit('discard')"
          >
            <Trash2 aria-hidden="true" />
            Discard draft
          </Button>
          <Button v-if="props.deleteUrl" variant="ghost" size="sm" :href="props.deleteUrl">Delete page…</Button>
        </div>
      </section>
    </div>
  </Sheet>
</template>
