<script setup lang="ts">
import { computed } from 'vue';
import { useForm } from '@inertiajs/vue3';
import AppLayout from '@/layouts/AppLayout.vue';
import { Button, Card, CardContent, Input, Label, Textarea } from '@/components/ui';
import EditorWorkspace from '@/components/editor/EditorWorkspace.vue';
import type { EditorScreen } from '@/components/editor/editorKit';
import { mountUrl } from '@/lib/utils';

/**
 * Editing a page. Signed-in authors get the full editor; a guest who may edit
 * (public wikis) gets a plain form that saves straight to the page.
 */
const props = defineProps<{
  pageTitle?: string;
  guest?: string;
  screen?: EditorScreen;
  // Guest form
  page?: { name: string; url: string; html?: string | null; markdown?: string | null };
  editor?: string;
  is_draft?: boolean;
  page_title?: string;
  changelog?: string;
}>();

const workspace = computed(() => (props.guest !== 'true' && props.screen ? props.screen : null));
const usesMarkdown = computed(() => props.editor === 'markdown');

const form = useForm({
  name: props.page?.name ?? '',
  body: (props.editor === 'markdown' ? props.page?.markdown : props.page?.html) ?? '',
  summary: props.changelog ?? '',
});

const errors = computed(() => form.errors as Record<string, string | undefined>);

function submit(): void {
  if (!props.page || form.processing) return;
  form
    .transform((data) => ({
      name: data.name,
      [usesMarkdown.value ? 'markdown' : 'html']: data.body,
      ...(data.summary.trim() && { summary: data.summary.trim() }),
    }))
    .put(mountUrl(props.page.url));
}
</script>

<template>
  <EditorWorkspace v-if="workspace" :key="workspace.id" :screen="workspace" />

  <AppLayout v-else :title="props.pageTitle || props.page_title || 'Edit page'">
    <form class="mx-auto flex w-full max-w-3xl flex-col gap-6" @submit.prevent="submit">
      <div>
        <h1 class="text-2xl font-semibold tracking-[-0.025em] text-foreground">
          {{ props.is_draft ? 'Edit draft' : 'Edit page' }}
        </h1>
        <p class="mt-1 text-sm text-muted-foreground">Your changes are published as soon as you save.</p>
      </div>

      <Card>
        <CardContent class="flex flex-col gap-5">
          <div class="flex flex-col gap-1.5">
            <Label for="guest-page-name">Title</Label>
            <Input
              id="guest-page-name"
              v-model="form.name"
              required
              maxlength="255"
              autocomplete="off"
              :invalid="Boolean(errors.name)"
            />
            <p v-if="errors.name" class="text-xs text-destructive">{{ errors.name }}</p>
          </div>

          <div class="flex flex-col gap-1.5">
            <Label for="guest-page-body">{{ usesMarkdown ? 'Markdown' : 'Page HTML' }}</Label>
            <Textarea
              id="guest-page-body"
              v-model="form.body"
              class="min-h-96 font-mono text-[0.8125rem]"
              spellcheck="false"
              :invalid="Boolean(errors.markdown || errors.html)"
            />
            <p v-if="errors.markdown || errors.html" class="text-xs text-destructive">
              {{ errors.markdown || errors.html }}
            </p>
          </div>

          <div class="flex flex-col gap-1.5">
            <Label for="guest-page-summary">Summary of your change</Label>
            <Input
              id="guest-page-summary"
              v-model="form.summary"
              maxlength="191"
              placeholder="Optional"
              autocomplete="off"
              :invalid="Boolean(errors.summary)"
            />
            <p v-if="errors.summary" class="text-xs text-destructive">{{ errors.summary }}</p>
          </div>
        </CardContent>
      </Card>

      <div class="flex items-center justify-end gap-2">
        <Button v-if="props.page" variant="outline" :href="props.page.url">Cancel</Button>
        <Button type="submit" :loading="form.processing">Save page</Button>
      </div>
    </form>
  </AppLayout>
</template>
