<script setup lang="ts">
import { computed } from 'vue';
import { Link, useForm, usePage } from '@inertiajs/vue3';
import { ArrowLeft, FolderInput } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import { Button, Card, CardContent, CardHeader, CardTitle, Label, Select } from '@/components/ui';
import { refreshNavBooks } from '@/components/shell/navTree';
import { mountUrl } from '@/lib/utils';
import type { SharedProps } from '@/types/inertia';

const props = defineProps<{
  pageTitle?: string;
  chapter: { id: number; name: string; url: string };
}>();

const page = usePage<SharedProps>();
const bookOptions = computed(() =>
  (page.props.nav?.books ?? []).map((b) => ({ value: `book:${b.id}`, label: b.name })),
);

const form = useForm({ entity_selection: '' });

function submit(): void {
  form.put(mountUrl(`${props.chapter.url}/move`), {
    onSuccess: () => refreshNavBooks(),
  });
}
</script>

<template>
  <AppLayout :title="props.pageTitle || `Move ${props.chapter.name}`">
    <div class="mx-auto flex w-full max-w-lg flex-col gap-6">
      <div class="flex items-center justify-between gap-2">
        <h1 class="text-2xl font-semibold tracking-[-0.025em]">Move chapter</h1>
        <Button variant="ghost" size="sm" as-child>
          <Link :href="mountUrl(props.chapter.url)">
            <ArrowLeft class="size-3.5" aria-hidden="true" />
            Back
          </Link>
        </Button>
      </div>

      <Card>
        <CardHeader>
          <CardTitle class="text-base">Move “{{ props.chapter.name }}”</CardTitle>
        </CardHeader>
        <CardContent>
          <form class="flex flex-col gap-4" @submit.prevent="submit">
            <div class="flex flex-col gap-1.5">
              <Label for="move-book">Destination book</Label>
              <Select
                id="move-book"
                v-model="form.entity_selection"
                :options="bookOptions"
                placeholder="Choose destination book…"
              />
              <p v-if="form.errors.entity_selection" class="text-xs text-destructive">
                {{ form.errors.entity_selection }}
              </p>
            </div>
            <div class="flex items-center justify-end gap-2">
              <Button variant="outline" type="button" as-child>
                <Link :href="mountUrl(props.chapter.url)">Cancel</Link>
              </Button>
              <Button type="submit" :disabled="!form.entity_selection" :loading="form.processing">
                <FolderInput class="size-4" aria-hidden="true" />
                Move chapter
              </Button>
            </div>
          </form>
        </CardContent>
      </Card>
    </div>
  </AppLayout>
</template>
