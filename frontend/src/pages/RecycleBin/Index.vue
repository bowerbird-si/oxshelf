<script setup lang="ts">
import { ref } from 'vue';
import { Link, router } from '@inertiajs/vue3';
import { RotateCcw, Trash2 } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import {
  AlertDialog,
  Badge,
  Button,
  Card,
  CardContent,
  EmptyState,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui';
import { mountUrl } from '@/lib/utils';

interface DeletionRow {
  id: number;
  deletable_type?: string;
  deletable?: { name?: string; type?: string };
  deleter?: { name?: string };
  created_at?: string;
  created_at_relative?: string;
}

const props = defineProps<{
  pageTitle?: string;
  action?: 'index' | 'restore' | 'destroy';
  deletions?: DeletionRow[];
  deletion?: DeletionRow;
  parent_deletion?: DeletionRow | null;
}>();

const emptyOpen = ref(false);
const busy = ref(false);

function restoreItem(id: number): void {
  busy.value = true;
  router.post(
    mountUrl(`/settings/recycle-bin/restore/${id}`),
    {},
    { onFinish: () => { busy.value = false; } },
  );
}

function destroyItem(id: number): void {
  busy.value = true;
  router.delete(mountUrl(`/settings/recycle-bin/destroy/${id}`), {
    onFinish: () => { busy.value = false; },
  });
}

function emptyRecycleBin(): void {
  busy.value = true;
  router.post(
    mountUrl('/settings/recycle-bin/empty'),
    {},
    {
      onFinish: () => {
        busy.value = false;
        emptyOpen.value = false;
      },
    },
  );
}
</script>

<template>
  <AppLayout :title="props.pageTitle || 'Recycle Bin'" active-nav="recycle-bin">
    <template #actions>
      <Button
        v-if="props.action === 'index' && (props.deletions?.length ?? 0) > 0"
        variant="destructive"
        size="sm"
        @click="emptyOpen = true"
      >
        <Trash2 class="size-3.5" aria-hidden="true" />
        Empty recycle bin
      </Button>
    </template>

    <!-- Single-item Restore / Destroy confirmation route -->
    <div v-if="(props.action === 'restore' || props.action === 'destroy') && props.deletion" class="mx-auto max-w-lg">
      <Card>
        <CardContent class="flex flex-col gap-4 p-6">
          <h1 class="text-lg font-semibold">
            {{ props.action === 'restore' ? 'Restore deleted item' : 'Permanently delete item' }}
          </h1>
          <p class="text-sm text-muted-foreground">
            <template v-if="props.action === 'restore'">
              Restore <strong class="text-foreground">{{ props.deletion.deletable?.name || `#${props.deletion.id}` }}</strong>
              back to the workspace?
            </template>
            <template v-else>
              Permanently delete <strong class="text-foreground">{{ props.deletion.deletable?.name || `#${props.deletion.id}` }}</strong>?
              This action cannot be undone.
            </template>
          </p>
          <p v-if="props.parent_deletion" class="rounded-md border border-warning/30 bg-warning/10 p-3 text-xs text-warning">
            Its parent item is also in the recycle bin and will be restored together with it.
          </p>
          <div class="flex items-center justify-end gap-2 pt-2">
            <Button variant="outline" as-child>
              <Link :href="mountUrl('/settings/recycle-bin')">Cancel</Link>
            </Button>
            <Button
              v-if="props.action === 'restore'"
              :loading="busy"
              @click="restoreItem(props.deletion.id)"
            >
              <RotateCcw class="size-4" aria-hidden="true" />
              Restore
            </Button>
            <Button
              v-else
              variant="destructive"
              :loading="busy"
              @click="destroyItem(props.deletion.id)"
            >
              <Trash2 class="size-4" aria-hidden="true" />
              Delete permanently
            </Button>
          </div>
        </CardContent>
      </Card>
    </div>

    <!-- Index list -->
    <div v-else class="flex flex-col gap-6">
      <div class="flex flex-col gap-1">
        <div class="flex items-center gap-2">
          <Trash2 class="size-5 text-muted-foreground" aria-hidden="true" />
          <h1 class="text-2xl font-semibold tracking-[-0.025em]">Recycle Bin</h1>
        </div>
        <p class="text-sm text-muted-foreground">
          Restore soft-deleted shelves, books, chapters, and pages, or remove them permanently.
        </p>
      </div>

      <EmptyState
        v-if="!props.deletions?.length"
        :icon="Trash2"
        title="Recycle bin is empty"
        description="Deleted items will wait here before permanent removal."
      />

      <Card v-else class="overflow-hidden">
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Item</TableHead>
              <TableHead class="hidden sm:table-cell">Deleted by</TableHead>
              <TableHead class="hidden md:table-cell">Deleted</TableHead>
              <TableHead class="text-right">Actions</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="row in props.deletions" :key="row.id">
              <TableCell>
                <div class="flex items-center gap-2">
                  <span class="font-medium text-foreground">{{ row.deletable?.name || `Item #${row.id}` }}</span>
                  <Badge variant="outline" size="sm" class="capitalize">
                    {{ row.deletable?.type || row.deletable_type || 'item' }}
                  </Badge>
                </div>
              </TableCell>
              <TableCell class="hidden sm:table-cell text-xs text-muted-foreground">
                {{ row.deleter?.name || 'System' }}
              </TableCell>
              <TableCell class="hidden md:table-cell text-xs text-muted-foreground">
                {{ row.created_at_relative || row.created_at || '' }}
              </TableCell>
              <TableCell class="text-right">
                <div class="inline-flex items-center gap-1.5">
                  <Button variant="outline" size="xs" as-child>
                    <Link :href="mountUrl(`/settings/recycle-bin/restore/${row.id}`)">
                      <RotateCcw class="size-3" aria-hidden="true" />
                      Restore
                    </Link>
                  </Button>
                  <Button variant="ghost" size="xs" class="text-destructive hover:text-destructive" as-child>
                    <Link :href="mountUrl(`/settings/recycle-bin/destroy/${row.id}`)">
                      <Trash2 class="size-3" aria-hidden="true" />
                      Purge
                    </Link>
                  </Button>
                </div>
              </TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </Card>
    </div>

    <AlertDialog
      v-model:open="emptyOpen"
      title="Empty the recycle bin?"
      description="Every item currently in the recycle bin will be permanently deleted. This cannot be undone."
      confirm-label="Empty recycle bin"
      destructive
      :loading="busy"
      :close-on-confirm="false"
      @confirm="emptyRecycleBin"
    />
  </AppLayout>
</template>
