<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue';
import { Check, ImagePlus, Images, Pencil, Search, Trash2, Upload } from 'lucide-vue-next';
import {
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  EmptyState,
  Skeleton,
  Tooltip,
} from '@/components/ui';
import { useToast } from '@/composables/useToast';
import { apiJson, cn } from '@/lib/utils';
import type { MediaImage, MediaListResponse } from '@/components/wiki/types';

/**
 * The page's image gallery: browse, search, upload, rename and delete, then
 * hand one image back to the caller.
 */
const props = withDefaults(
  defineProps<{
    pageId: number;
    /** Label of the primary action. */
    actionLabel?: string;
  }>(),
  { actionLabel: 'Insert image' },
);

const emit = defineEmits<{
  select: [image: { src: string; alt: string }];
}>();

const open = defineModel<boolean>('open', { default: false });
const toast = useToast();

type Filter = 'all' | 'page' | 'book';
const FILTERS: { value: Filter; label: string }[] = [
  { value: 'all', label: 'All' },
  { value: 'book', label: 'This book' },
  { value: 'page', label: 'This page' },
];

const images = ref<MediaImage[]>([]);
const filter = ref<Filter>('all');
const search = ref('');
const page = ref(1);
const hasMore = ref(false);
const canCreate = ref(false);
const loading = ref(false);
const loadingMore = ref(false);
const failed = ref('');
const selectedId = ref<number | null>(null);
const uploading = ref(0);
const dragging = ref(false);
const fileInput = ref<HTMLInputElement | null>(null);

const renaming = ref(false);
const renameValue = ref('');
const confirmingDelete = ref(false);
const working = ref(false);

const selected = computed(() => images.value.find((image) => image.id === selectedId.value) ?? null);
const base = computed(() => `/ajax/ui/pages/${props.pageId}/media`);

let sequence = 0;
let searchTimer: ReturnType<typeof setTimeout> | undefined;

async function load(reset: boolean): Promise<void> {
  const run = ++sequence;
  const nextPage = reset ? 1 : page.value + 1;
  if (reset) loading.value = true;
  else loadingMore.value = true;
  failed.value = '';
  try {
    const query = new URLSearchParams({ page: String(nextPage), filter: filter.value, search: search.value.trim() });
    const result = await apiJson<MediaListResponse>(`${base.value}?${query}`);
    if (run !== sequence) return;
    const rows = Array.isArray(result?.images) ? result.images : [];
    images.value = reset ? rows : [...images.value, ...rows.filter((row) => !images.value.some((image) => image.id === row.id))];
    page.value = nextPage;
    hasMore.value = Boolean(result?.has_more);
    canCreate.value = Boolean(result?.can_create);
    if (reset && !images.value.some((image) => image.id === selectedId.value)) selectedId.value = null;
  } catch (error) {
    if (run !== sequence) return;
    failed.value = error instanceof Error ? error.message : 'The gallery could not be loaded.';
    if (reset) images.value = [];
  } finally {
    if (run === sequence) loading.value = loadingMore.value = false;
  }
}

watch(open, (value) => {
  if (!value) return;
  renaming.value = confirmingDelete.value = false;
  void load(true);
});
watch(filter, () => void load(true));
watch(search, () => {
  clearTimeout(searchTimer);
  searchTimer = setTimeout(() => void load(true), 220);
});
watch(selectedId, () => {
  renaming.value = confirmingDelete.value = false;
});
onBeforeUnmount(() => clearTimeout(searchTimer));

/* ── Upload ── */

async function upload(files: FileList | File[] | null | undefined): Promise<void> {
  const list = Array.from(files ?? []).filter((file) => file.type.startsWith('image/'));
  if (!list.length) {
    if (files && Array.from(files).length) toast.warning('Only image files can be added to the gallery.');
    return;
  }
  for (const file of list) {
    uploading.value += 1;
    try {
      const data = new FormData();
      data.append('file', file);
      const result = await apiJson<{ image: MediaImage }>(base.value, { method: 'POST', formData: data });
      if (result?.image) {
        images.value = [result.image, ...images.value.filter((image) => image.id !== result.image.id)];
        selectedId.value = result.image.id;
      }
    } catch (error) {
      toast.error(`“${file.name}” was not uploaded`, error instanceof Error ? error.message : undefined);
    } finally {
      uploading.value -= 1;
    }
  }
}

function onFiles(event: Event): void {
  const input = event.target as HTMLInputElement;
  void upload(input.files);
  input.value = '';
}

function onDrop(event: DragEvent): void {
  dragging.value = false;
  if (canCreate.value) void upload(event.dataTransfer?.files);
}

/* ── Rename and delete ── */

function startRename(): void {
  if (!selected.value) return;
  renameValue.value = selected.value.name;
  renaming.value = true;
  confirmingDelete.value = false;
}

async function saveRename(): Promise<void> {
  const image = selected.value;
  const name = renameValue.value.trim();
  if (!image || !name || working.value) return;
  working.value = true;
  try {
    const result = await apiJson<{ image: MediaImage }>(`${base.value}/${image.id}`, {
      method: 'PUT',
      body: { name },
    });
    if (result?.image) images.value = images.value.map((row) => (row.id === image.id ? result.image : row));
    renaming.value = false;
  } catch (error) {
    toast.error('The image was not renamed', error instanceof Error ? error.message : undefined);
  } finally {
    working.value = false;
  }
}

async function removeSelected(): Promise<void> {
  const image = selected.value;
  if (!image || working.value) return;
  if (!confirmingDelete.value) {
    confirmingDelete.value = true;
    renaming.value = false;
    return;
  }
  working.value = true;
  try {
    await apiJson(`${base.value}/${image.id}`, { method: 'DELETE' });
    images.value = images.value.filter((row) => row.id !== image.id);
    selectedId.value = null;
  } catch (error) {
    toast.error('The image was not deleted', error instanceof Error ? error.message : undefined);
  } finally {
    working.value = false;
    confirmingDelete.value = false;
  }
}

function choose(image: MediaImage | null = selected.value): void {
  if (!image) return;
  // The file name is a poor description; authors add alt text on the image.
  emit('select', { src: image.url, alt: '' });
  open.value = false;
}
</script>

<template>
  <Dialog v-model:open="open">
    <DialogContent size="xl" class="gap-0 overflow-hidden p-0">
      <DialogHeader class="border-b px-5 pt-4 pb-3.5">
        <DialogTitle>Image gallery</DialogTitle>
        <DialogDescription class="text-[0.8125rem] text-muted-foreground">
          Pick an image, or drop files here to upload them.
        </DialogDescription>
      </DialogHeader>

      <div class="flex flex-wrap items-center gap-2 border-b px-5 py-2.5">
        <div class="relative min-w-40 flex-1">
          <Search
            class="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground"
            aria-hidden="true"
          />
          <input
            v-model="search"
            type="search"
            maxlength="255"
            placeholder="Search images"
            aria-label="Search images"
            class="h-8 w-full rounded-md border border-input bg-card pr-2.5 pl-8 text-[0.8125rem] outline-none transition-[border-color,box-shadow] placeholder:text-muted-foreground/70 focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/30 dark:bg-input/20"
          />
        </div>
        <div role="radiogroup" aria-label="Show images from" class="flex h-8 items-center gap-0.5 rounded-lg bg-muted p-[3px]">
          <button
            v-for="item in FILTERS"
            :key="item.value"
            type="button"
            role="radio"
            :aria-checked="filter === item.value"
            :class="
              cn(
                'h-full rounded-md px-2.5 text-[0.8125rem] font-medium whitespace-nowrap text-muted-foreground outline-none transition-colors hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40',
                filter === item.value && 'bg-card text-foreground shadow-xs dark:bg-accent',
              )
            "
            @click="filter = item.value"
          >
            {{ item.label }}
          </button>
        </div>
        <template v-if="canCreate">
          <input ref="fileInput" type="file" accept="image/*" multiple class="sr-only" tabindex="-1" @change="onFiles" />
          <Button variant="outline" size="sm" :loading="uploading > 0" @click="fileInput?.click()">
            <Upload v-if="uploading === 0" aria-hidden="true" />
            Upload
          </Button>
        </template>
      </div>

      <div
        :class="
          cn(
            'relative max-h-[52dvh] min-h-64 overflow-y-auto px-5 py-4 transition-colors',
            dragging && 'bg-primary/5',
          )
        "
        @dragover.prevent="dragging = canCreate"
        @dragleave.self="dragging = false"
        @drop.prevent="onDrop"
      >
        <div v-if="loading" class="grid grid-cols-2 gap-3 sm:grid-cols-3 md:grid-cols-4">
          <Skeleton v-for="index in 8" :key="index" class="aspect-[4/3] rounded-lg" />
        </div>

        <EmptyState
          v-else-if="failed"
          :icon="Images"
          title="The gallery could not be loaded"
          :description="failed"
          variant="plain"
          size="sm"
        >
          <Button variant="outline" size="sm" @click="load(true)">Try again</Button>
        </EmptyState>

        <EmptyState
          v-else-if="images.length === 0"
          :icon="ImagePlus"
          :title="search.trim() ? 'No images match your search' : 'No images yet'"
          :description="
            canCreate
              ? 'Drop image files here or use Upload to add the first one.'
              : 'Images uploaded to this page or its book appear here.'
          "
          variant="plain"
          size="sm"
        />

        <template v-else>
          <div role="listbox" aria-label="Images" class="grid grid-cols-2 gap-3 sm:grid-cols-3 md:grid-cols-4">
            <button
              v-for="image in images"
              :key="image.id"
              type="button"
              role="option"
              :aria-selected="image.id === selectedId"
              :title="image.name"
              :class="
                cn(
                  'group/tile relative flex flex-col overflow-hidden rounded-lg border bg-card text-left outline-none transition-[border-color,box-shadow] hover:border-border-strong focus-visible:ring-[3px] focus-visible:ring-ring/40',
                  image.id === selectedId && 'border-primary ring-2 ring-primary/30 hover:border-primary',
                )
              "
              @click="selectedId = image.id"
              @dblclick="choose(image)"
            >
              <span class="block aspect-[4/3] w-full overflow-hidden bg-muted/50">
                <img
                  :src="image.thumb_url"
                  alt=""
                  loading="lazy"
                  decoding="async"
                  class="size-full object-cover"
                />
              </span>
              <span class="truncate px-2 py-1.5 text-xs text-muted-foreground">{{ image.name }}</span>
              <span
                v-if="image.id === selectedId"
                class="absolute top-1.5 right-1.5 flex size-5 items-center justify-center rounded-full bg-primary text-primary-foreground shadow-xs"
                aria-hidden="true"
              >
                <Check class="size-3" :stroke-width="3" />
              </span>
            </button>
          </div>
          <div v-if="hasMore" class="flex justify-center pt-4">
            <Button variant="outline" size="sm" :loading="loadingMore" @click="load(false)">Show more</Button>
          </div>
        </template>

        <div
          v-if="dragging"
          class="pointer-events-none absolute inset-3 flex items-center justify-center rounded-xl border-2 border-dashed border-primary/50 bg-background/80 text-sm font-medium text-primary backdrop-blur-sm"
        >
          Drop images to upload
        </div>
      </div>

      <div class="flex min-h-14 flex-wrap items-center gap-2 border-t bg-muted/30 px-5 py-2.5">
        <template v-if="selected">
          <form v-if="renaming" class="flex min-w-0 flex-1 items-center gap-1.5" @submit.prevent="saveRename">
            <input
              v-model="renameValue"
              type="text"
              maxlength="191"
              aria-label="Image name"
              class="h-8 min-w-0 flex-1 rounded-md border border-input bg-card px-2.5 text-[0.8125rem] outline-none focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/30 dark:bg-input/20"
              @keydown.esc.stop.prevent="renaming = false"
            />
            <Button type="submit" variant="outline" size="sm" :loading="working">Save</Button>
            <Button variant="ghost" size="sm" @click="renaming = false">Cancel</Button>
          </form>
          <template v-else>
            <span class="min-w-0 flex-1 truncate text-[0.8125rem] text-foreground">{{ selected.name }}</span>
            <Tooltip v-if="selected.can_update" content="Rename" side="top">
              <Button variant="ghost" size="icon-sm" aria-label="Rename image" @click="startRename">
                <Pencil aria-hidden="true" />
              </Button>
            </Tooltip>
            <Button
              v-if="selected.can_delete"
              :variant="confirmingDelete ? 'destructive' : 'ghost'"
              :size="confirmingDelete ? 'sm' : 'icon-sm'"
              :loading="working && confirmingDelete"
              :aria-label="confirmingDelete ? undefined : 'Delete image'"
              @click="removeSelected"
              @blur="confirmingDelete = false"
            >
              <template v-if="confirmingDelete">Delete for everyone?</template>
              <Trash2 v-else aria-hidden="true" />
            </Button>
          </template>
        </template>
        <span v-else class="flex-1 text-[0.8125rem] text-muted-foreground">
          Select an image. Double-click inserts it straight away.
        </span>
        <Button :disabled="!selected" @click="choose()">{{ props.actionLabel }}</Button>
      </div>
    </DialogContent>
  </Dialog>
</template>
