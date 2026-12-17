<script setup lang="ts">
import { computed, ref } from 'vue';
import { Link, useForm } from '@inertiajs/vue3';
import { ArrowLeft, Plus, Save, Trash2 } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import {
  Button,
  Card,
  CardContent,
  CardHeader,
  CardTitle,
  Checkbox,
  Input,
  Label,
  Textarea,
} from '@/components/ui';
import { refreshNavBooks } from '@/components/shell/navTree';
import { mountUrl } from '@/lib/utils';

interface BookOption {
  id: number;
  name: string;
}

interface TagItem {
  name: string;
  value: string;
}

const props = defineProps<{
  pageTitle?: string;
  action?: 'create' | 'edit';
  shelf?: {
    id: number;
    name: string;
    description?: string;
    description_html?: string;
    url: string;
    cover_url?: string;
    tags?: TagItem[];
    books?: BookOption[];
    visible_books?: BookOption[];
  };
  books?: BookOption[];
  shelf_books?: BookOption[];
  sorted_visible_shelf_books?: BookOption[];
}>();

const isEdit = computed(() => props.action === 'edit' && Boolean(props.shelf));
const attachedBooks = computed<BookOption[]>(
  () =>
    props.sorted_visible_shelf_books ??
    props.shelf?.visible_books ??
    props.shelf_books ??
    props.shelf?.books ??
    [],
);
const availableBooks = computed<BookOption[]>(() => {
  const map = new Map<number, BookOption>();
  for (const b of attachedBooks.value) map.set(b.id, b);
  for (const b of props.books ?? []) map.set(b.id, b);
  return Array.from(map.values());
});

const selectedBookIds = ref<number[]>(attachedBooks.value.map((b) => b.id));
const tags = ref<TagItem[]>((props.shelf?.tags ?? []).map((t) => ({ name: t.name, value: t.value ?? '' })));
const imageFile = ref<File | null>(null);
const imageReset = ref(false);

const form = useForm({
  name: props.shelf?.name ?? '',
  description_html: props.shelf?.description ?? '',
  image: null as File | null,
});

function toggleBook(id: number, checked: boolean | 'indeterminate'): void {
  if (checked === true) {
    if (!selectedBookIds.value.includes(id)) selectedBookIds.value = [...selectedBookIds.value, id];
  } else {
    selectedBookIds.value = selectedBookIds.value.filter((x) => x !== id);
  }
}

function addTag(): void {
  tags.value = [...tags.value, { name: '', value: '' }];
}

function removeTag(idx: number): void {
  tags.value = tags.value.filter((_, i) => i !== idx);
}

function onFileChange(event: Event): void {
  const input = event.target as HTMLInputElement;
  imageFile.value = input.files?.[0] ?? null;
  if (imageFile.value) imageReset.value = false;
}

function submit(): void {
  const payload = form.transform((data) => {
    const out: Record<string, unknown> = {
      name: data.name,
      description_html: data.description_html,
      books: selectedBookIds.value.join(','),
      tags: tags.value.filter((t) => t.name.trim().length > 0),
    };
    if (isEdit.value) out._method = 'PUT';
    if (imageFile.value) out.image = imageFile.value;
    if (imageReset.value) out.image_reset = '1';
    return out;
  });

  const target = isEdit.value && props.shelf ? mountUrl(props.shelf.url) : mountUrl('/shelves');
  payload.post(target, {
    forceFormData: Boolean(imageFile.value) || isEdit.value,
    onSuccess: () => refreshNavBooks(),
  });
}
</script>

<template>
  <AppLayout :title="props.pageTitle || (isEdit ? 'Edit Shelf' : 'Create New Shelf')" active-nav="library">
    <div class="mx-auto flex w-full max-w-2xl flex-col gap-6">
      <div class="flex items-center justify-between gap-2">
        <div>
          <h1 class="text-2xl font-semibold tracking-[-0.025em]">
            {{ isEdit ? `Edit ${props.shelf?.name}` : 'Create new shelf' }}
          </h1>
          <p class="mt-1 text-sm text-muted-foreground">
            Group related books together on a shared shelf.
          </p>
        </div>
        <Button variant="ghost" size="sm" as-child>
          <Link :href="isEdit && props.shelf ? mountUrl(props.shelf.url) : mountUrl('/shelves')">
            <ArrowLeft class="size-3.5" aria-hidden="true" />
            Back
          </Link>
        </Button>
      </div>

      <form class="flex flex-col gap-6" @submit.prevent="submit">
        <Card>
          <CardHeader><CardTitle class="text-base">Details</CardTitle></CardHeader>
          <CardContent class="flex flex-col gap-4">
            <div class="flex flex-col gap-1.5">
              <Label for="shelf-name">Name</Label>
              <Input id="shelf-name" v-model="form.name" required autofocus :invalid="Boolean(form.errors.name)" />
              <p v-if="form.errors.name" class="text-xs text-destructive">{{ form.errors.name }}</p>
            </div>

            <div class="flex flex-col gap-1.5">
              <Label for="shelf-desc">Description</Label>
              <Textarea id="shelf-desc" v-model="form.description_html" placeholder="What books belong on this shelf?" />
            </div>

            <div class="flex flex-col gap-1.5">
              <Label for="shelf-image">Cover image (optional)</Label>
              <input
                id="shelf-image"
                type="file"
                accept="image/*"
                class="block w-full rounded-md border border-input bg-card px-3 py-2 text-sm file:mr-3 file:rounded file:border-0 file:bg-secondary file:px-2.5 file:py-1 file:text-xs file:font-medium"
                @change="onFileChange"
              />
              <label v-if="isEdit && props.shelf?.cover_url" class="mt-1 inline-flex items-center gap-2 text-xs text-muted-foreground">
                <Checkbox v-model="imageReset" />
                Remove current cover image
              </label>
              <p v-if="form.errors.image" class="text-xs text-destructive">{{ form.errors.image }}</p>
            </div>
          </CardContent>
        </Card>

        <Card v-if="availableBooks.length > 0">
          <CardHeader>
            <CardTitle class="text-base">Books on this shelf</CardTitle>
          </CardHeader>
          <CardContent class="max-h-64 divide-y overflow-y-auto py-0">
            <label
              v-for="book in availableBooks"
              :key="book.id"
              class="flex cursor-pointer items-center gap-3 py-2.5 text-sm"
            >
              <Checkbox
                :model-value="selectedBookIds.includes(book.id)"
                @update:model-value="(val) => toggleBook(book.id, val)"
              />
              <span class="truncate">{{ book.name }}</span>
            </label>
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
            <Link :href="isEdit && props.shelf ? mountUrl(props.shelf.url) : mountUrl('/shelves')">Cancel</Link>
          </Button>
          <Button type="submit" :loading="form.processing">
            <Save class="size-4" aria-hidden="true" />
            {{ isEdit ? 'Save changes' : 'Create shelf' }}
          </Button>
        </div>
      </form>
    </div>
  </AppLayout>
</template>
