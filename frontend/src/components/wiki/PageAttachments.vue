<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue';
import {
  Check,
  ChevronRight,
  ExternalLink,
  Link2,
  Paperclip,
  Pencil,
  Plus,
  Settings2,
  Trash2,
  Upload,
  X,
} from 'lucide-vue-next';
import {
  Badge,
  Button,
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  Skeleton,
  Tooltip,
} from '@/components/ui';
import { useToast } from '@/composables/useToast';
import { apiJson, cn } from '@/lib/utils';
import type { AttachmentListResponse, ManagedAttachment, ReaderAttachment } from './types';

/**
 * A page's attachments.
 *
 * Default: a collapsible reader panel, with a manage dialog for editors.
 * `inline`: only the manager (upload, link, rename, delete), for embedding
 * in a dialog or the editor's inspector.
 */
const props = withDefaults(
  defineProps<{
    pageId: number;
    /** Reader rows rendered by the server (empty for editors, who load live). */
    attachments?: ReaderAttachment[];
    canManage?: boolean;
    inline?: boolean;
    /** Reader pagination: JSON endpoint and whether a second page exists. */
    endpoint?: string;
    hasMore?: boolean;
    defaultOpen?: boolean;
  }>(),
  { attachments: () => [], defaultOpen: true },
);

const emit = defineEmits<{ changed: [count: number] }>();

const toast = useToast();
const base = computed(() => `/ajax/ui/pages/${props.pageId}/attachments`);
const message = (error: unknown) => (error instanceof Error ? error.message : undefined);

/* ── Reader list ── */

const readerRows = ref<ReaderAttachment[]>([...props.attachments]);
const readerPage = ref(1);
const readerMore = ref(Boolean(props.hasMore));
const readerLoading = ref(false);
const panelOpen = ref(props.defaultOpen);
const manageOpen = ref(false);

watch(
  () => props.attachments,
  (rows) => {
    if (!props.canManage) {
      readerRows.value = [...rows];
      readerPage.value = 1;
      readerMore.value = Boolean(props.hasMore);
    }
  },
);

async function loadMoreReader(): Promise<void> {
  if (!props.endpoint || readerLoading.value) return;
  readerLoading.value = true;
  try {
    const next = readerPage.value + 1;
    const joiner = props.endpoint.includes('?') ? '&' : '?';
    const result = await apiJson<{ attachments: ReaderAttachment[]; has_more: boolean }>(
      `${props.endpoint}${joiner}page=${next}`,
    );
    readerRows.value = [...readerRows.value, ...(result?.attachments ?? [])];
    readerPage.value = next;
    readerMore.value = Boolean(result?.has_more);
  } catch (error) {
    toast.error('More attachments could not be loaded', message(error));
  } finally {
    readerLoading.value = false;
  }
}

/* ── Managed list ── */

const rows = ref<ManagedAttachment[]>([]);
const canCreate = ref(false);
const loading = ref(false);
const loaded = ref(false);
const failed = ref('');

async function load(): Promise<void> {
  loading.value = true;
  failed.value = '';
  try {
    const result = await apiJson<AttachmentListResponse>(base.value);
    rows.value = Array.isArray(result?.attachments) ? result.attachments : [];
    canCreate.value = Boolean(result?.can_create);
    loaded.value = true;
    emit('changed', rows.value.length);
  } catch (error) {
    failed.value = message(error) ?? 'Attachments could not be loaded.';
  } finally {
    loading.value = false;
  }
}

const live = computed(() => props.inline || props.canManage);
onMounted(() => {
  if (live.value) void load();
});
watch(
  () => props.pageId,
  () => {
    if (live.value) void load();
  },
);

/** Rows shown in the reader panel: live for editors, server rows otherwise. */
const panelRows = computed<ReaderAttachment[]>(() => (props.canManage ? rows.value : readerRows.value));
const visible = computed(() => props.canManage || readerRows.value.length > 0);

/* ── Upload ── */

const uploading = ref(0);
const dragging = ref(false);
const fileInput = ref<HTMLInputElement | null>(null);

async function upload(files: FileList | File[] | null | undefined): Promise<void> {
  for (const file of Array.from(files ?? [])) {
    uploading.value += 1;
    try {
      const data = new FormData();
      data.append('file', file);
      const result = await apiJson<{ attachment: ManagedAttachment }>(`${base.value}/upload`, {
        method: 'POST',
        formData: data,
      });
      if (result?.attachment) rows.value = [...rows.value, result.attachment];
    } catch (error) {
      toast.error(`“${file.name}” was not uploaded`, message(error));
    } finally {
      uploading.value -= 1;
    }
  }
  emit('changed', rows.value.length);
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

/* ── Link ── */

const linking = ref(false);
const linkName = ref('');
const linkUrl = ref('');
const linkSaving = ref(false);

async function addLink(): Promise<void> {
  const name = linkName.value.trim();
  const link = linkUrl.value.trim();
  if (!name || !link || linkSaving.value) return;
  linkSaving.value = true;
  try {
    const result = await apiJson<{ attachment: ManagedAttachment }>(`${base.value}/link`, {
      method: 'POST',
      body: { name, link },
    });
    if (result?.attachment) rows.value = [...rows.value, result.attachment];
    linkName.value = linkUrl.value = '';
    linking.value = false;
    emit('changed', rows.value.length);
  } catch (error) {
    toast.error('The link was not added', message(error));
  } finally {
    linkSaving.value = false;
  }
}

/* ── Rename and delete ── */

const editingId = ref<number | null>(null);
const editName = ref('');
const editLink = ref('');
const deletingId = ref<number | null>(null);
const workingId = ref<number | null>(null);

function startEdit(row: ManagedAttachment): void {
  editingId.value = row.id;
  editName.value = row.name;
  editLink.value = row.external ? row.url : '';
  deletingId.value = null;
}

async function saveEdit(row: ManagedAttachment): Promise<void> {
  const name = editName.value.trim();
  if (!name || workingId.value !== null) return;
  workingId.value = row.id;
  try {
    const result = await apiJson<{ attachment: ManagedAttachment }>(`${base.value}/${row.id}`, {
      method: 'PUT',
      body: { name, ...(row.external && editLink.value.trim() && { link: editLink.value.trim() }) },
    });
    if (result?.attachment) rows.value = rows.value.map((item) => (item.id === row.id ? result.attachment : item));
    editingId.value = null;
    emit('changed', rows.value.length);
  } catch (error) {
    toast.error('The attachment was not updated', message(error));
  } finally {
    workingId.value = null;
  }
}

async function remove(row: ManagedAttachment): Promise<void> {
  if (workingId.value !== null) return;
  if (deletingId.value !== row.id) {
    deletingId.value = row.id;
    editingId.value = null;
    return;
  }
  workingId.value = row.id;
  try {
    await apiJson(`${base.value}/${row.id}`, { method: 'DELETE' });
    rows.value = rows.value.filter((item) => item.id !== row.id);
    emit('changed', rows.value.length);
  } catch (error) {
    toast.error('The attachment was not deleted', message(error));
  } finally {
    workingId.value = null;
    deletingId.value = null;
  }
}

function onManagerChanged(): void {
  // The dialog's manager is a separate instance; mirror its list here.
  void load();
}

const fieldClass =
  'h-8 min-w-0 flex-1 rounded-md border border-input bg-card px-2.5 text-[0.8125rem] text-foreground outline-none transition-[border-color,box-shadow] placeholder:text-muted-foreground/70 focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/30 dark:bg-input/20';
</script>

<template>
  <!-- Manager -->
  <div
    v-if="props.inline"
    :class="cn('relative flex flex-col gap-3 rounded-lg transition-colors', dragging && 'bg-primary/5')"
    @dragover.prevent="dragging = canCreate"
    @dragleave.self="dragging = false"
    @drop.prevent="onDrop"
  >
    <div v-if="canCreate" class="flex flex-wrap items-center gap-2">
      <input ref="fileInput" type="file" multiple class="sr-only" tabindex="-1" @change="onFiles" />
      <Button variant="outline" size="sm" :loading="uploading > 0" @click="fileInput?.click()">
        <Upload v-if="uploading === 0" aria-hidden="true" />
        Upload files
      </Button>
      <Button variant="ghost" size="sm" :aria-expanded="linking" @click="linking = !linking">
        <Link2 aria-hidden="true" />
        Add a link
      </Button>
      <span class="text-xs text-muted-foreground max-sm:hidden">or drop files here</span>
    </div>

    <form
      v-if="linking"
      class="flex flex-col gap-2 rounded-lg border bg-muted/30 p-2.5 sm:flex-row sm:items-center"
      @submit.prevent="addLink"
    >
      <input v-model="linkName" type="text" maxlength="191" required placeholder="Name" aria-label="Link name" :class="fieldClass" />
      <input v-model="linkUrl" type="url" inputmode="url" required placeholder="https://…" aria-label="Link URL" :class="fieldClass" />
      <Button type="submit" size="sm" :loading="linkSaving">Add</Button>
    </form>

    <div v-if="loading && !loaded" class="flex flex-col gap-1.5">
      <Skeleton v-for="index in 3" :key="index" class="h-9" />
    </div>
    <div v-else-if="failed" class="flex items-center justify-between gap-3 rounded-lg border border-destructive/25 bg-destructive/6 px-3 py-2 text-[0.8125rem]">
      <span>{{ failed }}</span>
      <Button variant="outline" size="xs" @click="load">Try again</Button>
    </div>
    <div
      v-else-if="rows.length === 0"
      class="rounded-lg border border-dashed border-border-strong/80 px-4 py-6 text-center text-[0.8125rem] text-muted-foreground"
    >
      Nothing attached yet.
    </div>
    <ul v-else class="flex flex-col divide-y rounded-lg border bg-card">
      <li v-for="row in rows" :key="row.id" class="group/row flex min-h-10 items-center gap-2 px-2.5 py-1.5">
        <component
          :is="row.external ? Link2 : Paperclip"
          class="size-3.5 shrink-0 text-muted-foreground"
          aria-hidden="true"
        />
        <form v-if="editingId === row.id" class="flex min-w-0 flex-1 flex-wrap items-center gap-1.5" @submit.prevent="saveEdit(row)">
          <input v-model="editName" type="text" maxlength="191" required aria-label="Attachment name" :class="fieldClass" @keydown.esc.stop.prevent="editingId = null" />
          <input
            v-if="row.external"
            v-model="editLink"
            type="url"
            inputmode="url"
            aria-label="Link URL"
            :class="fieldClass"
            @keydown.esc.stop.prevent="editingId = null"
          />
          <Button type="submit" variant="ghost" size="icon-xs" aria-label="Save" :loading="workingId === row.id">
            <Check v-if="workingId !== row.id" aria-hidden="true" />
          </Button>
          <Button variant="ghost" size="icon-xs" aria-label="Cancel" @click="editingId = null">
            <X aria-hidden="true" />
          </Button>
        </form>
        <template v-else>
          <a
            :href="row.url"
            :target="row.external ? '_blank' : undefined"
            :rel="row.external ? 'noopener noreferrer' : undefined"
            class="min-w-0 flex-1 truncate rounded-sm text-[0.8125rem] text-foreground outline-none hover:text-link hover:underline focus-visible:ring-[3px] focus-visible:ring-ring/40"
          >
            {{ row.name }}
          </a>
          <Badge v-if="row.extension && !row.external" variant="outline" size="sm" class="uppercase">
            {{ row.extension }}
          </Badge>
          <template v-if="deletingId === row.id">
            <Button variant="destructive" size="xs" :loading="workingId === row.id" @click="remove(row)">Delete</Button>
            <Button variant="ghost" size="xs" @click="deletingId = null">Keep</Button>
          </template>
          <div v-else class="flex shrink-0 items-center opacity-70 transition-opacity group-focus-within/row:opacity-100 group-hover/row:opacity-100">
            <Tooltip v-if="row.can_update" content="Rename" side="top">
              <Button variant="ghost" size="icon-xs" aria-label="Rename attachment" @click="startEdit(row)">
                <Pencil aria-hidden="true" />
              </Button>
            </Tooltip>
            <Tooltip v-if="row.can_delete" content="Delete" side="top">
              <Button variant="ghost" size="icon-xs" aria-label="Delete attachment" class="hover:bg-destructive/10 hover:text-destructive" @click="remove(row)">
                <Trash2 aria-hidden="true" />
              </Button>
            </Tooltip>
          </div>
        </template>
      </li>
    </ul>

    <div
      v-if="dragging"
      class="pointer-events-none absolute inset-0 flex items-center justify-center rounded-lg border-2 border-dashed border-primary/50 bg-background/85 text-sm font-medium text-primary"
    >
      Drop files to attach
    </div>
  </div>

  <!-- Reader panel -->
  <section v-else-if="visible" id="ox-reader-attachments" aria-label="Attachments" class="scroll-mt-20">
    <Collapsible v-model:open="panelOpen">
      <div class="flex items-center gap-2">
        <CollapsibleTrigger>
          <button
            type="button"
            class="group/trigger -ml-1 flex items-center gap-1.5 rounded-md px-1 py-0.5 text-sm font-semibold text-foreground outline-none focus-visible:ring-[3px] focus-visible:ring-ring/40"
          >
            <ChevronRight
              class="size-4 text-muted-foreground transition-transform duration-150 group-data-[state=open]/trigger:rotate-90"
              aria-hidden="true"
            />
            Attachments
            <Badge v-if="panelRows.length" variant="secondary" size="sm">
              {{ panelRows.length }}{{ readerMore && !props.canManage ? '+' : '' }}
            </Badge>
          </button>
        </CollapsibleTrigger>
        <Button v-if="props.canManage" variant="ghost" size="xs" class="ml-auto" @click="manageOpen = true">
          <Settings2 aria-hidden="true" />
          Manage
        </Button>
      </div>
      <CollapsibleContent>
        <div v-if="props.canManage && loading && !loaded" class="flex flex-col gap-1.5 pt-3">
          <Skeleton v-for="index in 2" :key="index" class="h-9" />
        </div>
        <button
          v-else-if="panelRows.length === 0"
          type="button"
          class="mt-3 flex w-full items-center justify-center gap-2 rounded-lg border border-dashed border-border-strong/80 px-4 py-5 text-[0.8125rem] text-muted-foreground outline-none transition-colors hover:border-border-strong hover:bg-muted/40 hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40"
          @click="manageOpen = true"
        >
          <Plus class="size-4" aria-hidden="true" />
          Attach a file or a link
        </button>
        <ul v-else class="grid gap-2 pt-3 sm:grid-cols-2">
          <li v-for="(row, index) in panelRows" :key="row.id ?? `${index}-${row.url}`">
            <a
              :href="row.url"
              :target="row.external ? '_blank' : undefined"
              :rel="row.external ? 'noopener noreferrer' : undefined"
              class="group/item flex items-center gap-2.5 rounded-lg border bg-card px-3 py-2 outline-none transition-colors hover:border-border-strong hover:bg-accent/50 focus-visible:ring-[3px] focus-visible:ring-ring/40"
            >
              <span class="flex size-7 shrink-0 items-center justify-center rounded-md bg-muted text-muted-foreground">
                <component :is="row.external ? Link2 : Paperclip" class="size-3.5" aria-hidden="true" />
              </span>
              <span class="min-w-0 flex-1 truncate text-[0.8125rem] font-medium text-foreground">{{ row.name }}</span>
              <ExternalLink
                v-if="row.external"
                class="size-3.5 shrink-0 text-muted-foreground opacity-0 transition-opacity group-hover/item:opacity-100"
                aria-hidden="true"
              />
            </a>
          </li>
        </ul>
        <div v-if="!props.canManage && readerMore" class="pt-3">
          <Button variant="outline" size="sm" :loading="readerLoading" @click="loadMoreReader">Show more</Button>
        </div>
      </CollapsibleContent>
    </Collapsible>

    <Dialog v-if="props.canManage" v-model:open="manageOpen">
      <DialogContent size="lg">
        <DialogHeader>
          <DialogTitle>Manage attachments</DialogTitle>
          <DialogDescription>Files and links readers can open from this page.</DialogDescription>
        </DialogHeader>
        <PageAttachments :page-id="props.pageId" inline @changed="onManagerChanged" />
      </DialogContent>
    </Dialog>
  </section>
</template>
