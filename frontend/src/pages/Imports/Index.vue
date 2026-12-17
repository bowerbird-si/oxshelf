<script setup lang="ts">
import { computed, ref } from 'vue';
import { Link, router, useForm, usePage } from '@inertiajs/vue3';
import { ArrowLeft, FileArchive, Play, Trash2, Upload } from 'lucide-vue-next';
import SettingsLayout from '@/layouts/SettingsLayout.vue';
import {
  Badge,
  Button,
  Card,
  CardContent,
  CardHeader,
  CardTitle,
  EmptyState,
  Label,
  Select,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui';
import { mountUrl } from '@/lib/utils';
import type { SharedProps } from '@/types/inertia';

interface ImportRow {
  id: number;
  name: string;
  type: string;
  size?: number;
  created_at?: string;
}

const props = defineProps<{
  pageTitle?: string;
  mode?: 'index' | 'show';
  imports?: ImportRow[];
  import?: ImportRow;
  items?: Array<{ name?: string; type?: string }>;
  uploader?: { name?: string } | null;
  size?: string;
  needs_parent?: boolean;
}>();

const page = usePage<SharedProps>();
const selectedFile = ref<File | null>(null);
const uploadForm = useForm<{ file: File | null }>({ file: null });
const runForm = useForm({ parent: '' });
const deleting = ref(false);

const bookOptions = computed(() =>
  (page.props.nav?.books ?? []).map((b) => ({ value: `book:${b.id}`, label: b.name })),
);

function onFileChange(event: Event): void {
  const input = event.target as HTMLInputElement;
  selectedFile.value = input.files?.[0] ?? null;
  uploadForm.file = selectedFile.value;
}

function submitUpload(): void {
  if (!uploadForm.file) return;
  uploadForm.post(mountUrl('/import'), { forceFormData: true });
}

function runImport(): void {
  if (!props.import) return;
  runForm.post(mountUrl(`/import/${props.import.id}`));
}

function deleteImport(id: number): void {
  deleting.value = true;
  router.delete(mountUrl(`/import/${id}`), {
    onFinish: () => {
      deleting.value = false;
    },
  });
}
</script>

<template>
  <SettingsLayout
    active="imports"
    :title="props.pageTitle || 'Imports'"
    description="Upload and run portable BookStack / OxShelf ZIP archives."
  >
    <!-- Single Import detail view -->
    <div v-if="props.mode === 'show' && props.import" class="flex flex-col gap-5">
      <div class="flex items-center justify-between gap-2">
        <Button variant="ghost" size="sm" as-child>
          <Link :href="mountUrl('/import')">
            <ArrowLeft class="size-3.5" aria-hidden="true" />
            All imports
          </Link>
        </Button>
        <Button
          variant="outline"
          size="sm"
          class="text-destructive hover:text-destructive"
          :loading="deleting"
          @click="deleteImport(props.import.id)"
        >
          <Trash2 class="size-3.5" aria-hidden="true" />
          Discard upload
        </Button>
      </div>

      <Card>
        <CardHeader>
          <div class="flex items-center justify-between gap-2">
            <CardTitle>{{ props.import.name }}</CardTitle>
            <Badge variant="secondary" class="capitalize">{{ props.import.type }}</Badge>
          </div>
          <p class="text-xs text-muted-foreground">
            <span v-if="props.size">{{ props.size }}</span>
            <span v-if="props.uploader?.name"> · Uploaded by {{ props.uploader.name }}</span>
          </p>
        </CardHeader>
        <CardContent class="flex flex-col gap-4">
          <div v-if="props.items?.length" class="flex flex-col gap-1.5">
            <div class="text-xs font-medium text-muted-foreground">Archive contents</div>
            <div class="divide-y rounded-md border">
              <div
                v-for="(item, idx) in props.items"
                :key="idx"
                class="flex items-center justify-between px-3 py-2 text-xs"
              >
                <span class="font-medium text-foreground">{{ item.name }}</span>
                <Badge variant="outline" size="sm" class="capitalize">{{ item.type }}</Badge>
              </div>
            </div>
          </div>

          <form class="flex flex-col gap-4 border-t pt-4" @submit.prevent="runImport">
            <div v-if="props.needs_parent" class="flex flex-col gap-1.5">
              <Label for="import-parent">Destination book</Label>
              <Select
                id="import-parent"
                v-model="runForm.parent"
                :options="bookOptions"
                placeholder="Choose destination book…"
              />
            </div>

            <div class="flex justify-end">
              <Button
                type="submit"
                :loading="runForm.processing"
                :disabled="props.needs_parent && !runForm.parent"
              >
                <Play class="size-3.5" aria-hidden="true" />
                Run import
              </Button>
            </div>
          </form>
        </CardContent>
      </Card>
    </div>

    <!-- Index + Upload -->
    <div v-else class="flex flex-col gap-6">
      <Card>
        <CardHeader>
          <CardTitle class="text-base">Upload portable ZIP archive</CardTitle>
        </CardHeader>
        <CardContent>
          <form class="flex flex-col gap-4 sm:flex-row sm:items-end" @submit.prevent="submitUpload">
            <div class="flex flex-1 flex-col gap-1.5">
              <Label for="zip-file">Archive (.zip)</Label>
              <input
                id="zip-file"
                type="file"
                accept=".zip,application/zip"
                class="block w-full rounded-md border border-input bg-card px-3 py-2 text-sm file:mr-3 file:rounded file:border-0 file:bg-secondary file:px-2.5 file:py-1 file:text-xs file:font-medium file:text-secondary-foreground"
                @change="onFileChange"
              />
            </div>
            <Button type="submit" :disabled="!selectedFile" :loading="uploadForm.processing">
              <Upload class="size-4" aria-hidden="true" />
              Upload archive
            </Button>
          </form>
        </CardContent>
      </Card>

      <EmptyState
        v-if="!props.imports?.length"
        :icon="FileArchive"
        title="No pending imports"
        description="Upload a BookStack or OxShelf portable ZIP export to review and import its contents."
      />

      <Card v-else class="overflow-hidden">
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Archive</TableHead>
              <TableHead>Type</TableHead>
              <TableHead class="text-right">Action</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="row in props.imports" :key="row.id">
              <TableCell class="font-medium text-foreground">{{ row.name }}</TableCell>
              <TableCell>
                <Badge variant="outline" size="sm" class="capitalize">{{ row.type }}</Badge>
              </TableCell>
              <TableCell class="text-right">
                <Button variant="outline" size="xs" as-child>
                  <Link :href="mountUrl(`/import/${row.id}`)">Inspect &amp; run</Link>
                </Button>
              </TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </Card>
    </div>
  </SettingsLayout>
</template>
