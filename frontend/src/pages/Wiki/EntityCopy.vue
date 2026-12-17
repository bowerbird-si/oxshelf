<script setup lang="ts">
import { computed } from 'vue';
import { Link, useForm, usePage } from '@inertiajs/vue3';
import { ArrowLeft, Copy } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import { Button, Card, CardContent, CardHeader, CardTitle, Input, Label, Select } from '@/components/ui';
import { refreshNavBooks } from '@/components/shell/navTree';
import { mountUrl } from '@/lib/utils';
import type { SharedProps } from '@/types/inertia';

interface EntityTarget {
  id: number;
  name: string;
  url: string;
}

const props = defineProps<{
  pageTitle?: string;
  entityKind: 'shelf' | 'book' | 'chapter' | 'page';
  shelf?: EntityTarget;
  book?: EntityTarget;
  chapter?: EntityTarget;
  page?: EntityTarget;
}>();

const inertiaPage = usePage<SharedProps>();
const entity = computed(() => props.page ?? props.chapter ?? props.book ?? props.shelf);
const needsParent = computed(() => props.entityKind === 'page' || props.entityKind === 'chapter');

const bookOptions = computed(() =>
  (inertiaPage.props.nav?.books ?? []).map((b) => ({ value: `book:${b.id}`, label: b.name })),
);

const form = useForm({
  name: entity.value?.name ? `${entity.value.name} (Copy)` : '',
  entity_selection: '',
});

function submit(): void {
  if (!entity.value) return;
  form.post(mountUrl(`${entity.value.url}/copy`), {
    onSuccess: () => refreshNavBooks(),
  });
}
</script>

<template>
  <AppLayout :title="props.pageTitle || `Copy ${props.entityKind}`">
    <div class="mx-auto flex w-full max-w-lg flex-col gap-6">
      <div class="flex items-center justify-between gap-2">
        <h1 class="text-2xl font-semibold tracking-[-0.025em] capitalize">Copy {{ props.entityKind }}</h1>
        <Button v-if="entity" variant="ghost" size="sm" as-child>
          <Link :href="mountUrl(entity.url)">
            <ArrowLeft class="size-3.5" aria-hidden="true" />
            Back
          </Link>
        </Button>
      </div>

      <Card v-if="entity">
        <CardHeader>
          <CardTitle class="text-base">Duplicate “{{ entity.name }}”</CardTitle>
        </CardHeader>
        <CardContent>
          <form class="flex flex-col gap-4" @submit.prevent="submit">
            <div class="flex flex-col gap-1.5">
              <Label for="copy-name">New name</Label>
              <Input
                id="copy-name"
                v-model="form.name"
                required
                autofocus
                maxlength="191"
                :invalid="Boolean(form.errors.name)"
              />
              <p v-if="form.errors.name" class="text-xs text-destructive">{{ form.errors.name }}</p>
            </div>

            <div v-if="needsParent" class="flex flex-col gap-1.5">
              <Label for="copy-dest">Destination book (optional)</Label>
              <Select
                id="copy-dest"
                v-model="form.entity_selection"
                :options="bookOptions"
                placeholder="Keep in current book"
              />
            </div>

            <div class="flex items-center justify-end gap-2 pt-2">
              <Button variant="outline" type="button" as-child>
                <Link :href="mountUrl(entity.url)">Cancel</Link>
              </Button>
              <Button type="submit" :loading="form.processing">
                <Copy class="size-4" aria-hidden="true" />
                Create copy
              </Button>
            </div>
          </form>
        </CardContent>
      </Card>
    </div>
  </AppLayout>
</template>
