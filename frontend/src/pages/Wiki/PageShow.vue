<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { Link, router } from '@inertiajs/vue3';
import { useEventListener, useLocalStorage, useWindowScroll } from '@vueuse/core';
import {
  ArrowUp,
  ChevronDown,
  Copy,
  Ellipsis,
  FileText,
  FolderInput,
  History,
  Link2,
  ListTree,
  MessageSquare,
  MoveHorizontal,
  Paperclip,
  Pencil,
  Plus,
  Shield,
  Star,
  Trash2,
  Waypoints,
} from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import {
  Avatar,
  Badge,
  Button,
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
  Tooltip,
} from '@/components/ui';
import { isTypingTarget } from '@/components/shell/platform';
import ExportMenu from '@/components/wiki/ExportMenu.vue';
import PageAttachments from '@/components/wiki/PageAttachments.vue';
import PageBacklinks from '@/components/wiki/PageBacklinks.vue';
import PageComments from '@/components/wiki/PageComments.vue';
import PageContent from '@/components/wiki/PageContent.vue';
import PageToc from '@/components/wiki/PageToc.vue';
import PageWorkflowBadge from '@/components/wiki/PageWorkflowBadge.vue';
import WatchMenu from '@/components/wiki/WatchMenu.vue';
import { hueIndex, statusTone, type PageScreen } from '@/components/wiki/types';
import { useToast } from '@/composables/useToast';
import { apiJson, cn, mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle?: string;
  shell?: { editUrl?: string | null };
  screen: PageScreen;
}>();

const toast = useToast();

const menu = computed(() => props.screen.page_menu);
const workflow = computed(() => props.screen.workflow);
const editUrl = computed(() => (menu.value?.can_edit ? menu.value.edit_url : (props.shell?.editUrl ?? '')));
const isDraft = computed(() => menu.value === null);

/* ── Reading preferences ── */

const wide = useLocalStorage('oxshelf:reader-wide', false);
const { y: scrollY } = useWindowScroll();
const showTop = computed(() => scrollY.value > 900);
const tocOpen = ref(false);

function toTop(): void {
  const calm = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  window.scrollTo({ top: 0, behavior: calm ? 'auto' : 'smooth' });
}

/* ── Favourite ── */

const favourite = ref(Boolean(menu.value?.is_favourite));
const favouriteBusy = ref(false);
watch(
  () => [props.screen.id, menu.value?.is_favourite] as const,
  () => (favourite.value = Boolean(menu.value?.is_favourite)),
);

async function toggleFavourite(): Promise<void> {
  if (favouriteBusy.value) return;
  favouriteBusy.value = true;
  const next = !favourite.value;
  favourite.value = next;
  try {
    const result = await apiJson<{ active: boolean }>('/ajax/ui/favourites/toggle', {
      method: 'POST',
      body: { type: 'page', id: props.screen.id, active: next },
    });
    favourite.value = Boolean(result.active);
    toast.success(favourite.value ? 'Added to favourites' : 'Removed from favourites');
  } catch (error) {
    favourite.value = !next;
    toast.error(error instanceof Error ? error.message : 'Your favourites could not be updated.');
  } finally {
    favouriteBusy.value = false;
  }
}

/* ── Page actions ── */

function copyLink(): void {
  const url = new URL(window.location.href);
  url.hash = '';
  navigator.clipboard.writeText(url.href).then(
    () => toast.success('Link copied'),
    () => toast.error('The link could not be copied.'),
  );
}

useEventListener(window, 'keydown', (event: KeyboardEvent) => {
  if (event.defaultPrevented || event.isComposing || event.repeat) return;
  if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey || isTypingTarget(event.target)) return;
  if (document.querySelector('[role="dialog"][data-state="open"], [role="alertdialog"][data-state="open"], [role="menu"]')) {
    return;
  }
  if (event.key.toLowerCase() === 'e' && editUrl.value) {
    event.preventDefault();
    router.visit(mountUrl(editUrl.value));
  }
});

/* ── Sections ── */

const commentCount = ref<number | null>(null);
const attachmentCount = ref(props.screen.attachments.length);
const showAttachments = computed(() => props.screen.reader_attachments || props.screen.can_manage_media);
const backlinkCount = computed(() => Math.max(props.screen.reference_count ?? 0, props.screen.backlinks.length));
const hasSubPages = computed(() => props.screen.sub_pages.length > 0 || Boolean(props.screen.new_sub_page_url));
const hasToc = computed(() => props.screen.headings.length > 1);

const railLink =
  'flex items-center gap-2 rounded-md py-1 text-[0.8125rem] text-muted-foreground outline-none transition-colors hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40';
const sectionClass = 'mt-12 border-t pt-8';
</script>

<template>
  <AppLayout :title="props.pageTitle || props.screen.name">
    <template #actions>
      <span v-if="workflow && (workflow.can_edit || workflow.status)" class="inline-flex max-sm:hidden">
        <PageWorkflowBadge :page-id="props.screen.id" :workflow="workflow" />
      </span>

      <Tooltip v-if="menu?.is_member" :content="favourite ? 'Remove from favourites' : 'Add to favourites'">
        <Button
          variant="ghost"
          size="icon-sm"
          :aria-label="favourite ? 'Remove from favourites' : 'Add to favourites'"
          :aria-pressed="favourite"
          @click="toggleFavourite"
        >
          <Star :class="cn('transition-colors', favourite && 'fill-warning text-warning')" aria-hidden="true" />
        </Button>
      </Tooltip>

      <WatchMenu
        v-if="menu?.can_watch"
        :page-id="props.screen.id"
        :level="menu.watch_level"
        :effective="menu.watch_effective"
      />

      <ExportMenu
        v-if="menu?.can_export"
        :pdf-url="menu.export_pdf_url"
        :markdown-url="menu.export_md_url"
        :html-url="menu.export_html_url"
        :text-url="menu.export_txt_url"
        :zip-url="menu.export_zip_url"
      />

      <Tooltip v-if="editUrl" content="Edit page" :keys="['E']">
        <Button size="sm" :href="editUrl">
          <Pencil aria-hidden="true" />
          Edit
        </Button>
      </Tooltip>

      <DropdownMenu>
        <DropdownMenuTrigger as-child>
          <Button variant="ghost" size="icon-sm" aria-label="More page actions">
            <Ellipsis aria-hidden="true" />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" class="min-w-52">
          <template v-if="menu">
            <DropdownMenuItem v-if="menu.can_revisions && menu.revisions_url" :href="menu.revisions_url">
              <History aria-hidden="true" />
              <span class="flex-1">Revisions</span>
              <span v-if="menu.revision_count" class="text-xs text-muted-foreground tabular-nums">
                {{ menu.revision_count }}
              </span>
            </DropdownMenuItem>
            <DropdownMenuItem v-if="menu.can_copy" :href="menu.copy_url">
              <Copy aria-hidden="true" />
              Copy page
            </DropdownMenuItem>
            <DropdownMenuItem v-if="menu.can_move" :href="menu.move_url">
              <FolderInput aria-hidden="true" />
              Move page
            </DropdownMenuItem>
            <DropdownMenuItem v-if="menu.can_permissions" :href="menu.permissions_url">
              <Shield aria-hidden="true" />
              Permissions
            </DropdownMenuItem>
          </template>
          <DropdownMenuItem v-if="props.screen.references_url" :href="props.screen.references_url">
            <Waypoints aria-hidden="true" />
            <span class="flex-1">References</span>
            <span v-if="backlinkCount" class="text-xs text-muted-foreground tabular-nums">{{ backlinkCount }}</span>
          </DropdownMenuItem>
          <DropdownMenuSeparator />
          <DropdownMenuItem @select="wide = !wide">
            <MoveHorizontal aria-hidden="true" />
            {{ wide ? 'Use reading width' : 'Use full width' }}
          </DropdownMenuItem>
          <DropdownMenuItem @select="copyLink">
            <Link2 aria-hidden="true" />
            Copy link
          </DropdownMenuItem>
          <template v-if="menu?.can_delete">
            <DropdownMenuSeparator />
            <DropdownMenuItem variant="destructive" :href="menu.delete_url">
              <Trash2 aria-hidden="true" />
              Delete page
            </DropdownMenuItem>
          </template>
        </DropdownMenuContent>
      </DropdownMenu>
    </template>

    <div class="mx-auto flex w-full justify-center gap-12 xl:gap-16">
      <article :class="cn('w-full min-w-0', wide ? 'max-w-none flex-1' : 'max-w-measure')">
        <p v-if="props.screen.mirror" class="mb-3 text-sm text-muted-foreground" data-mirror-source>
          Mirrored from
          <a v-if="props.screen.mirror.url" :href="props.screen.mirror.url" class="underline"><code>{{ props.screen.mirror.path }}</code></a>
          <code v-else>{{ props.screen.mirror.path }}</code>
        </p>
        <header class="mb-8">
          <div v-if="isDraft" class="mb-3">
            <Badge variant="warning" size="sm" dot>Draft</Badge>
          </div>
          <h1 class="text-[2rem] leading-[1.2] font-semibold tracking-[-0.02em] text-balance text-foreground">
            {{ props.screen.name }}
          </h1>

          <div class="mt-4 flex flex-wrap items-center gap-x-2.5 gap-y-2 text-[0.8125rem] text-muted-foreground">
            <span v-if="props.screen.author_name" class="inline-flex items-center gap-2">
              <Avatar
                size="xs"
                :src="props.screen.author_avatar"
                :name="props.screen.author_name"
                :initials="props.screen.author_initials"
                :hue="hueIndex(props.screen.author_hue)"
                aria-hidden="true"
              />
              <span class="font-medium text-foreground">{{ props.screen.author_name }}</span>
            </span>
            <span v-if="props.screen.author_name && props.screen.updated_relative" aria-hidden="true">·</span>
            <span v-if="props.screen.updated_relative">Updated {{ props.screen.updated_relative }}</span>
            <span v-if="workflow && (workflow.can_edit || workflow.status)" class="inline-flex sm:hidden">
              <PageWorkflowBadge :page-id="props.screen.id" :workflow="workflow" />
            </span>
          </div>

          <ul v-if="props.screen.tags.length" class="mt-4 flex flex-wrap gap-1.5" aria-label="Tags">
            <li v-for="tag in props.screen.tags" :key="tag.label">
              <Link
                :href="tag.url"
                class="inline-flex h-6 items-center rounded-md border bg-card px-2 text-xs text-muted-foreground outline-none transition-colors hover:border-border-strong hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40"
              >
                <span class="font-medium text-foreground">{{ tag.name }}</span>
                <template v-if="tag.value">
                  <span class="mx-1 opacity-50" aria-hidden="true">:</span>
                  {{ tag.value }}
                </template>
              </Link>
            </li>
          </ul>

          <Collapsible v-if="hasToc" v-model:open="tocOpen" class="mt-6 rounded-xl border bg-card xl:hidden">
            <CollapsibleTrigger
              :as-child="false"
              class="flex h-10 w-full items-center gap-2 rounded-xl px-3.5 text-[0.8125rem] font-medium text-foreground outline-none focus-visible:ring-[3px] focus-visible:ring-ring/40"
            >
              <ListTree class="size-4 text-muted-foreground" aria-hidden="true" />
              On this page
              <span class="font-normal text-muted-foreground tabular-nums">{{ props.screen.headings.length }}</span>
              <ChevronDown
                :class="cn('ml-auto size-4 text-muted-foreground transition-transform', tocOpen && 'rotate-180')"
                aria-hidden="true"
              />
            </CollapsibleTrigger>
            <CollapsibleContent>
              <PageToc
                class="px-3.5 pb-3.5 [&>p]:sr-only"
                :headings="props.screen.headings"
                :id-prefix="`${props.screen.toc_id_prefix}m-`"
                @navigate="tocOpen = false"
              />
            </CollapsibleContent>
          </Collapsible>
        </header>

        <PageContent v-if="props.screen.html.trim()" :html="props.screen.html" :wide="wide" />
        <div v-else class="rounded-xl border border-dashed px-5 py-8 text-center">
          <p class="text-sm font-medium text-foreground">This page is empty</p>
          <p class="mt-1 text-[0.8125rem] text-muted-foreground">
            {{ editUrl ? 'Open the editor to start writing.' : 'Nothing has been written here yet.' }}
          </p>
          <Button v-if="editUrl" class="mt-4" size="sm" :href="editUrl">
            <Pencil aria-hidden="true" />
            Start writing
          </Button>
        </div>

        <section v-if="hasSubPages" :class="sectionClass" aria-labelledby="ox-reader-subpages-title">
          <div class="mb-3 flex items-center justify-between gap-3">
            <h2 id="ox-reader-subpages-title" class="text-sm font-semibold text-foreground">
              Sub-pages
              <span v-if="props.screen.sub_pages.length" class="ml-1 font-normal text-muted-foreground tabular-nums">
                {{ props.screen.sub_pages.length }}
              </span>
            </h2>
            <Button v-if="props.screen.new_sub_page_url" variant="ghost" size="xs" :href="props.screen.new_sub_page_url">
              <Plus aria-hidden="true" />
              New sub-page
            </Button>
          </div>
          <ul v-if="props.screen.sub_pages.length" class="grid gap-2 sm:grid-cols-2">
            <li v-for="page in props.screen.sub_pages" :key="page.id">
              <Link
                :href="page.url"
                class="group/sub flex h-full items-center gap-2.5 rounded-lg border bg-card px-3 py-2.5 outline-none transition-[border-color,box-shadow] hover:border-border-strong hover:shadow-xs focus-visible:ring-[3px] focus-visible:ring-ring/40"
              >
                <FileText class="size-4 shrink-0 text-page" aria-hidden="true" />
                <span class="min-w-0 flex-1 truncate text-[0.8125rem] font-medium text-foreground">{{ page.name }}</span>
                <span
                  v-if="statusTone(page.status)"
                  :class="
                    cn(
                      'inline-flex h-5 shrink-0 items-center gap-1.5 rounded-full border px-2 text-[0.6875rem] font-medium',
                      statusTone(page.status)?.soft,
                    )
                  "
                >
                  <span :class="cn('size-1.5 rounded-full', statusTone(page.status)?.dot)" aria-hidden="true" />
                  {{ page.status_label }}
                </span>
              </Link>
            </li>
          </ul>
          <Link
            v-else
            :href="props.screen.new_sub_page_url"
            class="flex items-center gap-2.5 rounded-lg border border-dashed px-3 py-3 text-[0.8125rem] text-muted-foreground outline-none transition-colors hover:border-border-strong hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40"
          >
            <Plus class="size-4" aria-hidden="true" />
            Add a page beneath this one
          </Link>
        </section>

        <div v-if="showAttachments" :class="sectionClass">
          <PageAttachments
            :page-id="props.screen.id"
            :attachments="props.screen.attachments"
            :can-manage="props.screen.can_manage_media"
            :endpoint="props.screen.attachment_endpoint"
            :has-more="Boolean(props.screen.attachments_next)"
            @changed="attachmentCount = $event"
          />
        </div>

        <PageBacklinks
          v-if="props.screen.backlinks.length"
          :class="sectionClass"
          :backlinks="props.screen.backlinks"
          :reference-count="props.screen.reference_count"
          :references-url="props.screen.references_url"
        />

        <PageComments
          v-if="props.screen.comments_enabled"
          :class="sectionClass"
          :page-id="props.screen.id"
          @count="commentCount = $event"
        />
      </article>

      <aside
        v-if="hasToc || backlinkCount || showAttachments || props.screen.comments_enabled"
        class="hidden w-52 shrink-0 xl:block print:hidden"
        aria-label="Page outline"
      >
        <div class="sticky top-20 flex flex-col gap-6">
          <PageToc v-if="hasToc" :headings="props.screen.headings" :id-prefix="props.screen.toc_id_prefix" />

          <div class="flex flex-col">
            <a v-if="showAttachments && attachmentCount > 0" href="#ox-reader-attachments" :class="railLink">
              <Paperclip class="size-3.5" aria-hidden="true" />
              Attachments
              <span class="ml-auto text-xs tabular-nums">{{ attachmentCount }}</span>
            </a>
            <a v-if="props.screen.backlinks.length" href="#ox-reader-backlinks" :class="railLink">
              <Waypoints class="size-3.5" aria-hidden="true" />
              Linked from
              <span class="ml-auto text-xs tabular-nums">{{ backlinkCount }}</span>
            </a>
            <a v-if="props.screen.comments_enabled" href="#ox-reader-comments" :class="railLink">
              <MessageSquare class="size-3.5" aria-hidden="true" />
              Comments
              <span v-if="commentCount" class="ml-auto text-xs tabular-nums">{{ commentCount }}</span>
            </a>
            <button
              type="button"
              :class="cn(railLink, 'transition-opacity', showTop ? 'opacity-100' : 'pointer-events-none opacity-0')"
              :tabindex="showTop ? undefined : -1"
              @click="toTop"
            >
              <ArrowUp class="size-3.5" aria-hidden="true" />
              Back to top
            </button>
          </div>
        </div>
      </aside>
    </div>
  </AppLayout>
</template>
