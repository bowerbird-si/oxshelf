<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { Link, useForm, usePage } from '@inertiajs/vue3';
import { ArrowLeft, FolderInput } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import { Button, Card, CardContent, CardHeader, CardTitle, Label, Select } from '@/components/ui';
import { refreshNavBooks } from '@/components/shell/navTree';
import { apiJson, mountUrl } from '@/lib/utils';
import type { SharedProps } from '@/types/inertia';

const props = defineProps<{
  pageTitle?: string;
  page: { id: number; name: string; url: string };
}>();

const inertiaPage = usePage<SharedProps>();
const selectedBook = ref<string | null>(null);
const chapters = ref<Array<{ id: number; name: string }>>([]);

const bookOptions = computed(() =>
  (inertiaPage.props.nav?.books ?? []).map((b) => ({ value: String(b.id), label: b.name })),
);

const destinationOptions = computed(() => {
  if (!selectedBook.value) return [];
  const book = (inertiaPage.props.nav?.books ?? []).find((b) => String(b.id) === selectedBook.value);
  return [
    { value: `book:${selectedBook.value}`, label: `${book?.name ?? 'Book'} (top level)` },
    ...chapters.value.map((c) => ({ value: `chapter:${c.id}`, label: `↳ Chapter: ${c.name}` })),
  ];
});

const form = useForm({ entity_selection: '' });

watch(selectedBook, async (bookId) => {
  chapters.value = [];
  if (!bookId) {
    form.entity_selection = '';
    return;
  }
  form.entity_selection = `book:${bookId}`;
  try {
    const res = await apiJson<{ items?: Array<{ id: number; kind: string; name: string }> }>(
      `/ajax/ui/nav/book/${bookId}`,
    );
    chapters.value = (res.items ?? [])
      .filter((i) => i.kind === 'chapter')
      .map((i) => ({ id: i.id, name: i.name }));
  } catch {
    chapters.value = [];
  }
});

function submit(): void {
  form.put(mountUrl(`${props.page.url}/move`), {
    onSuccess: () => refreshNavBooks(),
  });
}
</script>

<template>
  <AppLayout :title="props.pageTitle || `Move ${props.page.name}`">
    <div class="mx-auto flex w-full max-w-lg flex-col gap-6">
      <div class="flex items-center justify-between gap-2">
        <h1 class="text-2xl font-semibold tracking-[-0.025em]">Move page</h1>
        <Button variant="ghost" size="sm" as-child>
          <Link :href="mountUrl(props.page.url)">
            <ArrowLeft class="size-3.5" aria-hidden="true" />
            Back
          </Link>
        </Button>
      </div>

      <Card>
        <CardHeader>
          <CardTitle class="text-base">Move “{{ props.page.name }}”</CardTitle>
        </CardHeader>
        <CardContent>
          <form class="flex flex-col gap-4" @submit.prevent="submit">
            <div class="flex flex-col gap-1.5">
              <Label for="move-book">Book</Label>
              <Select
                id="move-book"
                v-model="selectedBook"
                :options="bookOptions"
                placeholder="Choose destination book…"
              />
            </div>

            <div v-if="selectedBook" class="flex flex-col gap-1.5">
              <Label for="move-dest">Placement</Label>
              <Select
                id="move-dest"
                v-model="form.entity_selection"
                :options="destinationOptions"
                placeholder="Choose placement…"
              />
            </div>

            <p v-if="form.errors.entity_selection" class="text-xs text-destructive">
              {{ form.errors.entity_selection }}
            </p>

            <div class="flex items-center justify-end gap-2">
              <Button variant="outline" type="button" as-child>
                <Link :href="mountUrl(props.page.url)">Cancel</Link>
              </Button>
              <Button type="submit" :disabled="!form.entity_selection" :loading="form.processing">
                <FolderInput class="size-4" aria-hidden="true" />
                Move page
              </Button>
            </div>
          </form>
        </CardContent>
      </Card>
    </div>
  </AppLayout>
</template>
