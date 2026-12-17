<script setup lang="ts">
import { computed, ref } from 'vue';
import { Link, useForm } from '@inertiajs/vue3';
import { ArrowLeft, Plus, Save, Trash2 } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import { Button, Card, CardContent, CardHeader, CardTitle, Input, Label, Textarea } from '@/components/ui';
import { refreshNavBooks } from '@/components/shell/navTree';
import { mountUrl } from '@/lib/utils';

interface TagItem {
  name: string;
  value: string;
}

const props = defineProps<{
  pageTitle?: string;
  action?: 'create' | 'edit';
  book?: { id: number; name: string; url: string };
  chapter?: { id: number; name: string; description?: string; url: string; tags?: TagItem[] };
}>();

const isEdit = computed(() => props.action === 'edit' && Boolean(props.chapter));
const tags = ref<TagItem[]>((props.chapter?.tags ?? []).map((t) => ({ name: t.name, value: t.value ?? '' })));

const form = useForm({
  name: props.chapter?.name ?? '',
  description_html: props.chapter?.description ?? '',
});

function addTag(): void {
  tags.value = [...tags.value, { name: '', value: '' }];
}

function removeTag(idx: number): void {
  tags.value = tags.value.filter((_, i) => i !== idx);
}

function submit(): void {
  const payload = form.transform((data) => ({
    ...data,
    tags: tags.value.filter((t) => t.name.trim().length > 0),
  }));
  if (isEdit.value && props.chapter) {
    payload.put(mountUrl(props.chapter.url), { onSuccess: () => refreshNavBooks() });
  } else if (props.book) {
    payload.post(mountUrl(`${props.book.url}/create-chapter`), { onSuccess: () => refreshNavBooks() });
  }
}

const backUrl = computed(() =>
  isEdit.value && props.chapter
    ? mountUrl(props.chapter.url)
    : props.book
      ? mountUrl(props.book.url)
      : mountUrl('/books'),
);
</script>

<template>
  <AppLayout :title="props.pageTitle || (isEdit ? 'Edit Chapter' : 'Create New Chapter')">
    <div class="mx-auto flex w-full max-w-2xl flex-col gap-6">
      <div class="flex items-center justify-between gap-2">
        <div>
          <h1 class="text-2xl font-semibold tracking-[-0.025em]">
            {{ isEdit ? `Edit ${props.chapter?.name}` : 'Create new chapter' }}
          </h1>
          <p v-if="props.book && !isEdit" class="mt-1 text-sm text-muted-foreground">
            Inside book <strong class="text-foreground">{{ props.book.name }}</strong>.
          </p>
        </div>
        <Button variant="ghost" size="sm" as-child>
          <Link :href="backUrl">
            <ArrowLeft class="size-3.5" aria-hidden="true" />
            Back
          </Link>
        </Button>
      </div>

      <form class="flex flex-col gap-6" @submit.prevent="submit">
        <Card>
          <CardHeader><CardTitle class="text-base">Chapter details</CardTitle></CardHeader>
          <CardContent class="flex flex-col gap-4">
            <div class="flex flex-col gap-1.5">
              <Label for="chapter-name">Name</Label>
              <Input id="chapter-name" v-model="form.name" required autofocus :invalid="Boolean(form.errors.name)" />
              <p v-if="form.errors.name" class="text-xs text-destructive">{{ form.errors.name }}</p>
            </div>

            <div class="flex flex-col gap-1.5">
              <Label for="chapter-desc">Description</Label>
              <Textarea id="chapter-desc" v-model="form.description_html" placeholder="Overview of what this chapter covers…" />
            </div>
          </CardContent>
        </Card>

        <Card>
          <CardHeader class="flex flex-row items-center justify-between">
            <CardTitle class="text-base">Tags</CardTitle>
            <Button type="button" variant="outline" size="xs" @click="addTag">
              <Plus class="size-3.5" aria-hidden="true" />
              Add tag
            </Button>
          </CardHeader>
          <CardContent class="flex flex-col gap-2.5">
            <div v-for="(tag, idx) in tags" :key="idx" class="flex items-center gap-2">
              <Input v-model="tag.name" placeholder="Tag name" class="h-8 text-xs" />
              <Input v-model="tag.value" placeholder="Value (optional)" class="h-8 text-xs" />
              <Button type="button" variant="ghost" size="icon-xs" aria-label="Remove tag" @click="removeTag(idx)">
                <Trash2 class="size-3.5 text-muted-foreground" aria-hidden="true" />
              </Button>
            </div>
            <p v-if="tags.length === 0" class="text-xs text-muted-foreground">No tags attached yet.</p>
          </CardContent>
        </Card>

        <div class="flex items-center justify-end gap-2">
          <Button variant="outline" type="button" as-child>
            <Link :href="backUrl">Cancel</Link>
          </Button>
          <Button type="submit" :loading="form.processing">
            <Save class="size-4" aria-hidden="true" />
            {{ isEdit ? 'Save changes' : 'Create chapter' }}
          </Button>
        </div>
      </form>
    </div>
  </AppLayout>
</template>
