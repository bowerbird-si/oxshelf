<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { router, useForm, usePage } from '@inertiajs/vue3';
import { FilePlus, LoaderCircle } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import { Button, Card, CardContent, Input, Label } from '@/components/ui';
import { invalidateNavBook } from '@/components/shell/navTree';
import { mountUrl } from '@/lib/utils';
import type { SharedProps } from '@/types/inertia';

/**
 * Starting a page. For an author this is a doorway: a private draft is
 * created and the editor opens on it. A guest names the page first.
 */
interface CreateScreen {
  action: string;
  auto_start: boolean;
  parent_page: number;
  editor: string;
  html: string;
  markdown: string;
  cancel_url: string;
}

const props = defineProps<{
  pageTitle?: string;
  guest?: string;
  screen?: CreateScreen;
  // Guest form
  parent?: { name: string; url: string; type?: string; book?: { name: string; url: string } | null };
  parent_page?: number | null;
  page_title?: string;
}>();

const page = usePage<SharedProps>();
const author = computed(() => (props.guest !== 'true' && props.screen ? props.screen : null));

/* ── Author: create the draft ── */

const creating = ref(false);
const failure = ref('');

const RECENT_KEY = 'oxshelf:page-create';

/** A draft is never started twice for the same visit (reloads, redirects back with errors). */
function recentlyStarted(action: string): boolean {
  try {
    const [stored, at] = (sessionStorage.getItem(RECENT_KEY) ?? '').split('|');
    return stored === action && Date.now() - Number(at) < 8000;
  } catch {
    return false;
  }
}

function start(): void {
  const screen = author.value;
  if (!screen || creating.value) return;
  creating.value = true;
  failure.value = '';
  try {
    sessionStorage.setItem(RECENT_KEY, `${screen.action}|${Date.now()}`);
  } catch {
    // Private browsing: the guard is best effort.
  }
  router.post(
    screen.action,
    {
      name: 'New Page',
      editor: screen.editor,
      _v2_editor: screen.editor,
      ...(screen.parent_page > 0 && { parent_page: screen.parent_page }),
      html: screen.html,
      markdown: screen.markdown,
      // Without this the server publishes the page instead of opening a draft.
      save_draft: '1',
    },
    {
      replace: true,
      onSuccess: () => invalidateNavBook(page.props.activeBookId ?? undefined),
      onError: (errors) => {
        failure.value = Object.values(errors)[0] ?? 'The page could not be created.';
      },
      onFinish: () => {
        creating.value = false;
      },
    },
  );
}

onMounted(() => {
  const screen = author.value;
  if (!screen?.auto_start) return;
  if (Object.keys(page.props.errors ?? {}).length > 0 || recentlyStarted(screen.action)) return;
  start();
});

/* ── Guest: name the page ── */

const form = useForm({ name: '' });
const errors = computed(() => form.errors as Record<string, string | undefined>);

function submitGuest(): void {
  if (!props.parent || form.processing) return;
  const parentPage = Number(props.parent_page) || 0;
  form
    .transform((data) => ({ name: data.name.trim(), ...(parentPage > 0 && { parent_page: parentPage }) }))
    .post(mountUrl(`${props.parent.url.replace(/\/+$/u, '')}/create-guest-page`));
}
</script>

<template>
  <AppLayout :title="props.pageTitle || props.page_title || 'New page'">
    <!-- Author -->
    <template v-if="author">
      <div
        v-if="creating || (author.auto_start && !failure && !errors.name)"
        class="flex min-h-[50vh] flex-col items-center justify-center gap-3 text-center"
        role="status"
        aria-live="polite"
      >
        <LoaderCircle v-if="creating" class="size-5 animate-spin text-muted-foreground" aria-hidden="true" />
        <p class="text-sm font-medium text-foreground">{{ creating ? 'Creating draft…' : 'Ready to start a new page' }}</p>
        <p v-if="creating" class="text-[0.8125rem] text-muted-foreground">The editor opens in a moment.</p>
        <div v-else class="flex items-center gap-2">
          <Button variant="outline" size="sm" :href="author.cancel_url">Cancel</Button>
          <Button size="sm" @click="start">Start new page</Button>
        </div>
      </div>

      <div v-else class="mx-auto w-full max-w-md pt-[8vh]">
        <Card>
          <CardContent class="flex flex-col items-start gap-4">
            <div class="flex size-10 items-center justify-center rounded-lg bg-primary/10 text-primary" aria-hidden="true">
              <FilePlus class="size-5" />
            </div>
            <div>
              <h1 class="text-lg font-semibold tracking-[-0.015em] text-foreground">Start a new page</h1>
              <p class="mt-1 text-sm leading-relaxed text-muted-foreground">
                A private draft is created and opened in the editor. Nothing is visible to others until you publish.
              </p>
            </div>
            <p v-if="failure" class="text-[0.8125rem] text-destructive" role="alert">{{ failure }}</p>
            <div class="flex w-full items-center justify-end gap-2">
              <Button variant="outline" :href="author.cancel_url">Cancel</Button>
              <Button :loading="creating" @click="start">Start new page</Button>
            </div>
          </CardContent>
        </Card>
      </div>
    </template>

    <!-- Guest -->
    <form v-else class="mx-auto flex w-full max-w-md flex-col gap-5 pt-[8vh]" @submit.prevent="submitGuest">
      <div>
        <h1 class="text-2xl font-semibold tracking-[-0.025em] text-foreground">New page</h1>
        <p v-if="props.parent" class="mt-1 text-sm text-muted-foreground">
          In <strong class="font-medium text-foreground">{{ props.parent.name }}</strong
          ><template v-if="props.parent.book"> · {{ props.parent.book.name }}</template>
        </p>
      </div>
      <Card>
        <CardContent class="flex flex-col gap-1.5">
          <Label for="guest-new-page-name">Page name</Label>
          <Input
            id="guest-new-page-name"
            v-model="form.name"
            required
            autofocus
            maxlength="255"
            autocomplete="off"
            :invalid="Boolean(errors.name)"
          />
          <p v-if="errors.name" class="text-xs text-destructive">{{ errors.name }}</p>
        </CardContent>
      </Card>
      <div class="flex items-center justify-end gap-2">
        <Button v-if="props.parent" variant="outline" :href="props.parent.url">Cancel</Button>
        <Button type="submit" :loading="form.processing" :disabled="!form.name.trim()">Continue</Button>
      </div>
    </form>
  </AppLayout>
</template>
