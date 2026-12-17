<script setup lang="ts">
import { computed, inject, ref } from 'vue';
import { Link } from '@inertiajs/vue3';
import { Archive, ArchiveRestore, CornerDownRight, Ellipsis, Link2, Pencil, Trash2 } from 'lucide-vue-next';
import {
  Avatar,
  Button,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui';
import { cn, mountUrl } from '@/lib/utils';
import type { CommentNode } from '@/types/inertia';
import PageCommentComposer from './PageCommentComposer.vue';
import { COMMENT_ACTIONS, commentBodyClass, commentDraft, type CommentDraft } from './commentKit';

/**
 * Thread rail: an elbow from the parent's avatar column into each reply, and
 * a straight run past every reply that has a sibling below it.
 */
const RAIL =
  'relative pt-2 pl-5 before:absolute before:top-0 before:left-0 before:w-3.5 before:rounded-bl-lg before:border-b before:border-l before:border-border-strong [&:not(:last-child)]:after:absolute [&:not(:last-child)]:after:top-0 [&:not(:last-child)]:after:left-0 [&:not(:last-child)]:after:h-full [&:not(:last-child)]:after:border-l [&:not(:last-child)]:after:border-border-strong';

/** One comment and, below it, the replies it started. */
const props = withDefaults(
  defineProps<{
    comment: CommentNode;
    depth?: number;
    /** Archived threads are read-only apart from restoring them. */
    archived?: boolean;
    highlighted?: number | null;
  }>(),
  { depth: 0, archived: false, highlighted: null },
);

const actions = inject(COMMENT_ACTIONS);

const replying = ref(false);
const editing = ref(false);
const draft = ref<CommentDraft | null>(null);
const busy = ref(false);

const canReply = computed(() => Boolean(actions?.canCreate) && !props.archived);
const hasMenu = computed(() => Boolean(actions));
/** Indentation stops after a few levels so deep threads stay readable. */
const indentReplies = computed(() => props.depth < 3);
/** Replies carry a smaller avatar, so the thread starter stays the anchor. */
const compact = computed(() => props.depth > 0);
const composing = computed(() => replying.value && !editing.value);
const hasThread = computed(() => props.comment.replies.length > 0 || composing.value);

const absoluteTime = computed(() => {
  if (!props.comment.created_at) return '';
  const date = new Date(props.comment.created_at);
  return Number.isNaN(date.getTime())
    ? ''
    : new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' }).format(date);
});

function startEdit(): void {
  draft.value = commentDraft(props.comment.html);
  replying.value = false;
  editing.value = true;
}

async function saveEdit(html: string): Promise<void> {
  if (!actions || busy.value) return;
  busy.value = true;
  const done = await actions.edit(props.comment, html);
  busy.value = false;
  if (done) editing.value = false;
}

async function sendReply(html: string): Promise<void> {
  if (!actions || busy.value) return;
  busy.value = true;
  const done = await actions.reply(props.comment, html);
  busy.value = false;
  if (done) replying.value = false;
}

async function setArchived(value: boolean): Promise<void> {
  if (!actions || busy.value) return;
  busy.value = true;
  await actions.archive(props.comment, value);
  busy.value = false;
}
</script>

<template>
  <li :id="`comment-${props.comment.local_id}`" class="scroll-mt-24">
    <article
      :class="
        cn(
          'group/comment -mx-2 flex gap-3 rounded-lg px-2 py-1.5 transition-colors duration-300',
          props.highlighted === props.comment.local_id
            ? 'bg-primary/8'
            : 'hover:bg-muted/45 has-[[data-state=open]]:bg-muted/45',
        )
      "
      :aria-label="`Comment by ${props.comment.author.name}`"
    >
      <div class="flex shrink-0 flex-col">
        <component
          :is="props.comment.author.profile_url ? Link : 'span'"
          :href="props.comment.author.profile_url ? mountUrl(props.comment.author.profile_url) : undefined"
          class="mt-0.5 flex rounded-full outline-none focus-visible:ring-[3px] focus-visible:ring-ring/40"
          :tabindex="props.comment.author.profile_url ? -1 : undefined"
          aria-hidden="true"
        >
          <Avatar
            :size="compact ? 'sm' : 'default'"
            :name="props.comment.author.name"
            :initials="props.comment.author.initials"
            :hue="props.comment.author.hue"
          />
        </component>
        <!-- The rail leaves from under the avatar and meets the replies below. -->
        <span
          v-if="hasThread && indentReplies"
          :class="cn('mt-1.5 -mb-1.5 w-px flex-1 bg-border-strong', compact ? 'ml-3' : 'ml-4')"
          aria-hidden="true"
        />
      </div>

      <div class="min-w-0 flex-1">
        <header class="flex min-h-7 items-center gap-x-2 text-[0.8125rem]">
          <div class="flex min-w-0 flex-1 flex-wrap items-baseline gap-x-2">
            <component
              :is="props.comment.author.profile_url ? Link : 'span'"
              :href="props.comment.author.profile_url ? mountUrl(props.comment.author.profile_url) : undefined"
              :class="
                cn(
                  'truncate font-semibold tracking-[-0.005em] text-foreground outline-none',
                  props.comment.author.profile_url && 'rounded-sm hover:underline focus-visible:ring-[3px] focus-visible:ring-ring/40',
                )
              "
            >
              {{ props.comment.author.name }}
            </component>
            <a
              v-if="props.comment.created_relative"
              :href="`#comment-${props.comment.local_id}`"
              :title="absoluteTime || undefined"
              class="shrink-0 rounded-sm text-xs text-muted-foreground tabular-nums outline-none transition-colors hover:text-foreground hover:underline focus-visible:ring-[3px] focus-visible:ring-ring/40"
            >
              <time :datetime="props.comment.created_at ?? undefined">{{ props.comment.created_relative }}</time>
            </a>
            <span
              v-if="props.comment.edited"
              class="shrink-0 text-xs text-muted-foreground/80"
              :title="props.comment.updated_relative ? `Edited ${props.comment.updated_relative}` : undefined"
            >
              · edited
            </span>
          </div>

          <div
            v-if="!editing"
            class="flex shrink-0 items-center gap-0.5 opacity-0 transition-opacity duration-150 group-focus-within/comment:opacity-100 group-hover/comment:opacity-100 has-[[data-state=open]]:opacity-100 [@media(hover:none)]:opacity-100"
          >
            <Button
              v-if="canReply"
              variant="ghost"
              size="xs"
              :class="cn('text-muted-foreground hover:bg-foreground/6', replying && 'bg-foreground/6 text-foreground')"
              :aria-expanded="replying"
              @click="replying = !replying"
            >
              <CornerDownRight aria-hidden="true" />
              Reply
            </Button>
            <DropdownMenu v-if="hasMenu">
              <DropdownMenuTrigger as-child>
                <Button
                  variant="ghost"
                  size="icon-xs"
                  class="text-muted-foreground hover:bg-foreground/6 data-[state=open]:bg-foreground/6"
                  :aria-label="`More actions for the comment by ${props.comment.author.name}`"
                >
                  <Ellipsis aria-hidden="true" />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end" class="min-w-44">
                <DropdownMenuItem v-if="props.comment.can_edit && !props.archived" @select="startEdit">
                  <Pencil aria-hidden="true" />
                  Edit
                </DropdownMenuItem>
                <DropdownMenuItem @select="actions?.copyLink(props.comment)">
                  <Link2 aria-hidden="true" />
                  Copy link
                </DropdownMenuItem>
                <DropdownMenuItem
                  v-if="props.comment.can_archive && props.depth === 0"
                  @select="setArchived(!props.comment.archived)"
                >
                  <component :is="props.comment.archived ? ArchiveRestore : Archive" aria-hidden="true" />
                  {{ props.comment.archived ? 'Restore thread' : 'Archive thread' }}
                </DropdownMenuItem>
                <template v-if="props.comment.can_delete">
                  <DropdownMenuSeparator />
                  <DropdownMenuItem variant="destructive" @select="actions?.remove(props.comment)">
                    <Trash2 aria-hidden="true" />
                    Delete
                  </DropdownMenuItem>
                </template>
              </DropdownMenuContent>
            </DropdownMenu>
          </div>
        </header>

        <PageCommentComposer
          v-if="editing"
          class="mt-1 mb-1"
          :initial="draft"
          :busy="busy"
          label="Edit comment"
          submit-label="Save"
          autofocus
          cancellable
          @submit="saveEdit"
          @cancel="editing = false"
        />
        <!-- eslint-disable-next-line vue/no-v-html -- `comment.html` is purified by the server (Comment.safe_html). -->
        <div v-else :class="commentBodyClass" v-html="props.comment.html" />
      </div>
    </article>

    <!-- Replies, then the reply box as the thread's last entry. -->
    <ol
      v-if="hasThread"
      :class="cn('flex flex-col', indentReplies ? (compact ? 'ml-3' : 'ml-4') : 'mt-1 gap-1')"
    >
      <PageCommentItem
        v-for="reply in props.comment.replies"
        :key="reply.id"
        :comment="reply"
        :depth="props.depth + 1"
        :archived="props.archived"
        :highlighted="props.highlighted"
        :class="indentReplies && [RAIL, 'before:h-7']"
      />
      <li v-if="composing" :class="indentReplies ? [RAIL, 'pb-1 before:h-8'] : 'pt-1 pb-1'">
        <PageCommentComposer
          :placeholder="`Reply to ${props.comment.author.name}…`"
          :busy="busy"
          label="Reply"
          submit-label="Reply"
          autofocus
          cancellable
          @submit="sendReply"
          @cancel="replying = false"
        />
      </li>
    </ol>
  </li>
</template>
