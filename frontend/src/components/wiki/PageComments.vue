<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, provide, reactive, ref, watch } from 'vue';
import { MessageSquare, RefreshCw } from 'lucide-vue-next';
import { AlertDialog, Avatar, Button, Skeleton } from '@/components/ui';
import { useAuth } from '@/composables/useAuth';
import { useToast } from '@/composables/useToast';
import { apiJson, cn } from '@/lib/utils';
import type { CommentNode } from '@/types/inertia';
import PageCommentComposer from './PageCommentComposer.vue';
import PageCommentItem from './PageCommentItem.vue';
import { COMMENT_ACTIONS, type CommentActions } from './commentKit';
import type { CommentListResponse } from './types';

/** The discussion under a page: threads, replies and the box to add to it. */
const props = defineProps<{
  pageId: number;
}>();

const emit = defineEmits<{ count: [total: number] }>();

const { user } = useAuth();
const toast = useToast();

const phase = ref<'loading' | 'ready' | 'error'>('loading');
const active = ref<CommentNode[]>([]);
const archived = ref<CommentNode[]>([]);
const total = ref(0);
const canCreate = ref(false);
const tab = ref<'active' | 'archived'>('active');
const posting = ref(false);
const composer = ref<InstanceType<typeof PageCommentComposer> | null>(null);
const highlighted = ref<number | null>(null);

const base = computed(() => `/ajax/ui/pages/${props.pageId}/comments`);
let request: AbortController | null = null;
let highlightTimer: ReturnType<typeof setTimeout> | undefined;

const message = (error: unknown, fallback: string) =>
  error instanceof Error && error.message && !/^Request failed/u.test(error.message) ? error.message : fallback;

async function load(quiet = false): Promise<void> {
  request?.abort();
  const controller = new AbortController();
  request = controller;
  if (!quiet) phase.value = 'loading';
  try {
    const result = await apiJson<CommentListResponse>(base.value, { signal: controller.signal });
    if (controller.signal.aborted) return;
    active.value = Array.isArray(result?.active) ? result.active : [];
    archived.value = Array.isArray(result?.archived) ? result.archived : [];
    total.value = Number(result?.total) || 0;
    canCreate.value = Boolean(result?.can_create);
    if (archived.value.length === 0) tab.value = 'active';
    phase.value = 'ready';
    emit('count', total.value);
  } catch (error) {
    if (controller.signal.aborted) return;
    if (quiet) toast.error(message(error, 'Comments could not be refreshed.'));
    else phase.value = 'error';
  }
}

/* ── Thread helpers ── */

function find(nodes: CommentNode[], match: (node: CommentNode) => boolean): CommentNode | null {
  for (const node of nodes) {
    if (match(node)) return node;
    const nested = find(node.replies, match);
    if (nested) return nested;
  }
  return null;
}

function count(nodes: CommentNode[]): number {
  return nodes.reduce((sum, node) => sum + 1 + count(node.replies), 0);
}

function flash(localId: number): void {
  highlighted.value = localId;
  clearTimeout(highlightTimer);
  highlightTimer = setTimeout(() => (highlighted.value = null), 2400);
}

function reveal(localId: number, smooth = true): void {
  const inArchive = Boolean(find(archived.value, (node) => node.local_id === localId));
  if (inArchive) tab.value = 'archived';
  else if (find(active.value, (node) => node.local_id === localId)) tab.value = 'active';
  else return;
  void nextTick(() => {
    const calm = !smooth || window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    document.getElementById(`comment-${localId}`)?.scrollIntoView({ behavior: calm ? 'auto' : 'smooth', block: 'center' });
    flash(localId);
  });
}

/* ── Actions ── */

async function create(html: string, parent: CommentNode | null): Promise<boolean> {
  try {
    const result = await apiJson<{ comment: CommentNode }>(base.value, {
      method: 'POST',
      body: parent ? { html, parent_id: parent.local_id } : { html },
    });
    const comment = { ...result.comment, replies: result.comment.replies ?? [] };
    if (parent) parent.replies.push(comment);
    else active.value.push(comment);
    total.value += 1;
    emit('count', total.value);
    void nextTick(() => flash(comment.local_id));
    return true;
  } catch (error) {
    toast.error(message(error, 'Your comment could not be posted.'));
    return false;
  }
}

async function post(html: string): Promise<void> {
  if (posting.value) return;
  posting.value = true;
  tab.value = 'active';
  const done = await create(html, null);
  posting.value = false;
  if (done) composer.value?.reset();
}

const pendingDelete = ref<CommentNode | null>(null);
const deleteOpen = ref(false);
const deleting = ref(false);

async function confirmDelete(): Promise<void> {
  const comment = pendingDelete.value;
  if (!comment || deleting.value) return;
  deleting.value = true;
  try {
    await apiJson(`${base.value}/${comment.id}`, { method: 'DELETE' });
    deleteOpen.value = false;
    toast.success('Comment deleted');
    await load(true);
  } catch (error) {
    toast.error(message(error, 'The comment could not be deleted.'));
  } finally {
    deleting.value = false;
  }
}

const actions: CommentActions = reactive({
    canCreate: false,
    reply: (parent: CommentNode, html: string) => create(html, parent),
    async edit(comment: CommentNode, html: string): Promise<boolean> {
      try {
        const result = await apiJson<{ comment: CommentNode }>(`${base.value}/${comment.id}`, {
          method: 'PUT',
          body: { body: html, is_html: true },
        });
        const { replies: _replies, ...fresh } = result.comment;
        Object.assign(comment, fresh);
        return true;
      } catch (error) {
        toast.error(message(error, 'Your changes could not be saved.'));
        return false;
      }
    },
    async archive(comment: CommentNode, value: boolean): Promise<boolean> {
      try {
        await apiJson(`${base.value}/${comment.id}/archive`, { method: 'POST', body: { archived: value } });
        toast.success(value ? 'Thread archived' : 'Thread restored');
        await load(true);
        if (!value) tab.value = 'active';
        return true;
      } catch (error) {
        toast.error(message(error, value ? 'The thread could not be archived.' : 'The thread could not be restored.'));
        return false;
      }
    },
    remove(comment: CommentNode): void {
      pendingDelete.value = comment;
      deleteOpen.value = true;
    },
    copyLink(comment: CommentNode): void {
      const url = new URL(window.location.href);
      url.hash = `comment-${comment.local_id}`;
      navigator.clipboard.writeText(url.href).then(
        () => toast.success('Link copied'),
        () => toast.error('The link could not be copied.'),
      );
    },
});
watch(canCreate, (value) => (actions.canCreate = value));
provide(COMMENT_ACTIONS, actions);

/* ── Lifecycle ── */

function hashTarget(): number | null {
  const match = /^#comment-?(\d+)$/u.exec(window.location.hash);
  return match ? Number(match[1]) : null;
}

onMounted(async () => {
  await load();
  const target = hashTarget();
  if (target !== null) reveal(target, false);
});
watch(
  () => props.pageId,
  () => void load(),
);
onBeforeUnmount(() => {
  request?.abort();
  clearTimeout(highlightTimer);
});

const visible = computed(() => (tab.value === 'archived' ? archived.value : active.value));
const archivedCount = computed(() => count(archived.value));
const activeCount = computed(() => count(active.value));
const deleteDescription = computed(() =>
  pendingDelete.value?.replies.length
    ? 'This comment and its place in the thread are removed for everyone. This cannot be undone.'
    : 'The comment is removed for everyone. This cannot be undone.',
);

const tabClass =
  'inline-flex h-7 items-center gap-1.5 rounded-md px-2.5 text-[0.8125rem] font-medium text-muted-foreground outline-none transition-colors hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40 aria-selected:bg-muted aria-selected:text-foreground';
</script>

<template>
  <section id="ox-reader-comments" aria-labelledby="ox-reader-comments-title" class="scroll-mt-20">
    <div class="mb-4 flex min-h-8 items-center justify-between gap-3">
      <h2 id="ox-reader-comments-title" class="text-sm font-semibold text-foreground">
        Comments
        <span v-if="phase === 'ready' && total > 0" class="ml-1 font-normal text-muted-foreground tabular-nums">
          {{ total }}
        </span>
      </h2>
      <div v-if="phase === 'ready' && archived.length" class="flex items-center gap-0.5" role="tablist" aria-label="Threads">
        <button type="button" role="tab" :class="tabClass" :aria-selected="tab === 'active'" @click="tab = 'active'">
          Active
          <span class="text-xs font-normal tabular-nums opacity-70">{{ activeCount }}</span>
        </button>
        <button type="button" role="tab" :class="tabClass" :aria-selected="tab === 'archived'" @click="tab = 'archived'">
          Archived
          <span class="text-xs font-normal tabular-nums opacity-70">{{ archivedCount }}</span>
        </button>
      </div>
    </div>

    <div v-if="phase === 'loading'" class="flex flex-col gap-5" aria-label="Loading comments" role="status">
      <div v-for="index in 2" :key="index" class="flex gap-3">
        <Skeleton class="size-8 shrink-0 rounded-full" />
        <div class="flex flex-1 flex-col gap-2 pt-1">
          <Skeleton class="h-3 w-32" />
          <Skeleton class="h-3 w-full" />
          <Skeleton class="h-3 w-3/5" />
        </div>
      </div>
    </div>

    <div
      v-else-if="phase === 'error'"
      class="flex items-center justify-between gap-3 rounded-xl border border-dashed px-4 py-3.5"
      role="alert"
    >
      <p class="text-[0.8125rem] text-muted-foreground">Comments could not be loaded.</p>
      <Button variant="outline" size="sm" @click="load()">
        <RefreshCw aria-hidden="true" />
        Try again
      </Button>
    </div>

    <template v-else>
      <ol v-if="visible.length" :class="cn('flex flex-col gap-3', tab === 'archived' && 'opacity-90')">
        <PageCommentItem
          v-for="comment in visible"
          :key="comment.id"
          :comment="comment"
          :archived="tab === 'archived'"
          :highlighted="highlighted"
        />
      </ol>
      <div
        v-else-if="tab === 'active' && !canCreate"
        class="flex items-center gap-3 rounded-xl border border-dashed px-4 py-4 text-[0.8125rem] text-muted-foreground"
      >
        <MessageSquare class="size-4 shrink-0" aria-hidden="true" />
        No comments yet.
      </div>

      <div v-if="canCreate && tab === 'active'" :class="cn('flex gap-3', visible.length && 'mt-5')">
        <Avatar
          class="mt-1 hidden shrink-0 sm:inline-flex"
          :src="user?.avatar_url"
          :name="user?.name"
          :initials="user?.initials"
          :hue="user?.hue"
          aria-hidden="true"
        />
        <PageCommentComposer
          ref="composer"
          class="min-w-0 flex-1"
          :placeholder="visible.length ? 'Add to the discussion…' : 'Start the discussion…'"
          :busy="posting"
          label="New comment"
          @submit="post"
        />
      </div>
    </template>

    <AlertDialog
      v-model:open="deleteOpen"
      title="Delete this comment?"
      :description="deleteDescription"
      confirm-label="Delete comment"
      destructive
      :loading="deleting"
      :close-on-confirm="false"
      @confirm="confirmDelete"
    />
  </section>
</template>
