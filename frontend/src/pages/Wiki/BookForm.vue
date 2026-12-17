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

interface TagItem {
  name: string;
  value: string;
}

const props = defineProps<{
  pageTitle?: string;
  action?: 'create' | 'edit';
  bookshelf?: { id: number; name: string; slug: string; url: string } | null;
  book?: {
    id: number;
    name: string;
    description?: string;
    url: string;
    cover_url?: string;
    tags?: TagItem[];
  };
}>();

const isEdit = computed(() => props.action === 'edit' && Boolean(props.book));
const tags = ref<TagItem[]>((props.book?.tags ?? []).map((t) => ({ name: t.name, value: t.value ?? '' })));
const imageFile = ref<File | null>(null);
const imageReset = ref(false);

const form = useForm({
  name: props.book?.name ?? '',
  description_html: props.book?.description ?? '',
  image: null as File | null,
});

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
      tags: tags.value.filter((t) => t.name.trim().length > 0),
    };
    if (isEdit.value) out._method = 'PUT';
    if (imageFile.value) out.image = imageFile.value;
    if (imageReset.value) out.image_reset = '1';
    return out;
  });

  const target = isEdit.value && props.book
    ? mountUrl(props.book.url)
    : props.bookshelf
      ? mountUrl(`${props.bookshelf.url}/create-book`)
      : mountUrl('/books');

  payload.post(target, {
    forceFormData: Boolean(imageFile.value) || isEdit.value,
    onSuccess: () => refreshNavBooks(),
  });
}

const backUrl = computed(() =>
  isEdit.value && props.book
    ? mountUrl(props.book.url)
    : props.bookshelf
      ? mountUrl(props.bookshelf.url)
      : mountUrl('/books'),
);
</script>

<template>
  <AppLayout :title="props.pageTitle || (isEdit ? 'Edit Book' : 'Create New Book')" active-nav="library">
    <div class="mx-auto flex w-full max-w-2xl flex-col gap-6">
      <div class="flex items-center justify-between gap-2">
        <div>
          <h1 class="text-2xl font-semibold tracking-[-0.025em]">
            {{ isEdit ? `Edit ${props.book?.name}` : 'Create new book' }}
          </h1>
          <p class="mt-1 text-sm text-muted-foreground">
            <template v-if="props.bookshelf && !isEdit">
              Adding to shelf <strong class="text-foreground">{{ props.bookshelf.name }}</strong>.
            </template>
            <template v-else>
              Organize pages and chapters inside a dedicated book.
            </template>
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
          <CardHeader><CardTitle class="text-base">Book details</CardTitle></CardHeader>
          <CardContent class="flex flex-col gap-4">
            <div class="flex flex-col gap-1.5">
              <Label for="book-name">Name</Label>
              <Input id="book-name" v-model="form.name" required autofocus :invalid="Boolean(form.errors.name)" />
              <p v-if="form.errors.name" class="text-xs text-destructive">{{ form.errors.name }}</p>
            </div>

            <div class="flex flex-col gap-1.5">
              <Label for="book-desc">Description</Label>
              <Textarea id="book-desc" v-model="form.description_html" placeholder="Short summary shown in the Library…" />
            </div>

            <div class="flex flex-col gap-1.5">
              <Label for="book-image">Cover image (optional)</Label>
              <input
                id="book-image"
                type="file"
                accept="image/*"
                class="block w-full rounded-md border border-input bg-card px-3 py-2 text-sm file:mr-3 file:rounded file:border-0 file:bg-secondary file:px-2.5 file:py-1 file:text-xs file:font-medium"
                @change="onFileChange"
              />
              <label v-if="isEdit && props.book?.cover_url" class="mt-1 inline-flex items-center gap-2 text-xs text-muted-foreground">
                <Checkbox v-model="imageReset" />
                Remove current cover image
              </label>
              <p v-if="form.errors.image" class="text-xs text-destructive">{{ form.errors.image }}</p>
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
            {{ isEdit ? 'Save changes' : 'Create book' }}
          </Button>
        </div>
      </form>
    </div>
  </AppLayout>
</template>
