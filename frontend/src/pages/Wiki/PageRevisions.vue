<script setup lang="ts">
import { Link, router } from '@inertiajs/vue3';
import { ArrowLeft, ChevronLeft, ChevronRight, Diff, Eye, History, RotateCcw, Trash2 } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import {
  Badge,
  Button,
  Card,
  EmptyState,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui';
import { mountUrl } from '@/lib/utils';

interface RevisionRow {
  id: number;
  revision_number: number;
  name: string;
  summary?: string;
  created_by?: { name?: string } | null;
  created_at?: string;
  created_at_relative?: string;
  url?: string;
  changes_url?: string;
  restore_url?: string;
  delete_url?: string;
}

const props = defineProps<{
  pageTitle?: string;
  page: { id: number; name: string; url: string; mirrored?: boolean };
  revisions: RevisionRow[];
  revisions_pagination?: { previous?: string | null; next?: string | null };
}>();

function restoreRevision(rev: RevisionRow): void {
  const target = rev.restore_url || `${props.page.url}/revisions/${rev.id}/restore`;
  router.put(mountUrl(target));
}

function deleteRevision(rev: RevisionRow): void {
  const target = rev.delete_url || `${props.page.url}/revisions/${rev.id}/delete`;
  router.delete(mountUrl(target));
}
</script>

<template>
  <AppLayout :title="props.pageTitle || `Revisions — ${props.page.name}`">
    <div class="mx-auto flex w-full max-w-4xl flex-col gap-6">
      <div class="flex items-center justify-between gap-3">
        <div>
          <div class="flex items-center gap-2">
            <History class="size-5 text-muted-foreground" aria-hidden="true" />
            <h1 class="text-2xl font-semibold tracking-[-0.025em]">Revision history</h1>
          </div>
          <p class="mt-1 text-sm text-muted-foreground">{{ props.page.name }}</p>
        </div>
        <Button variant="ghost" size="sm" as-child>
          <Link :href="mountUrl(props.page.url)">
            <ArrowLeft class="size-3.5" aria-hidden="true" />
            Back to page
          </Link>
        </Button>
      </div>

      <EmptyState
        v-if="!props.revisions.length"
        :icon="History"
        title="No saved revisions"
        description="Revisions are created automatically whenever this page is updated."
      />

      <Card v-else class="overflow-hidden">
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead class="w-20">Rev</TableHead>
              <TableHead>Title &amp; Summary</TableHead>
              <TableHead class="hidden sm:table-cell">Author</TableHead>
              <TableHead class="hidden md:table-cell">Date</TableHead>
              <TableHead class="text-right">Actions</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="(rev, idx) in props.revisions" :key="rev.id">
              <TableCell>
                <Badge :variant="idx === 0 ? 'default' : 'secondary'" size="sm" class="font-mono">
                  #{{ rev.revision_number }}
                </Badge>
              </TableCell>
              <TableCell>
                <div class="font-medium text-foreground">{{ rev.name }}</div>
                <p v-if="rev.summary" class="mt-0.5 text-xs text-muted-foreground">{{ rev.summary }}</p>
              </TableCell>
              <TableCell class="hidden sm:table-cell text-xs text-muted-foreground">
                {{ rev.created_by?.name || 'System' }}
              </TableCell>
              <TableCell class="hidden md:table-cell text-xs text-muted-foreground whitespace-nowrap">
                {{ rev.created_at_relative || rev.created_at || '' }}
              </TableCell>
              <TableCell class="text-right">
                <div class="inline-flex items-center gap-1">
                  <Button variant="ghost" size="xs" as-child>
                    <Link :href="mountUrl(rev.url || `${props.page.url}/revisions/${rev.id}`)">
                      <Eye class="size-3.5" aria-hidden="true" />
                      Preview
                    </Link>
                  </Button>
                  <Button variant="ghost" size="xs" as-child>
                    <Link :href="mountUrl(rev.changes_url || `${props.page.url}/revisions/${rev.id}/changes`)">
                      <Diff class="size-3.5" aria-hidden="true" />
                      Diff
                    </Link>
                  </Button>
                  <Button v-if="idx > 0 && !props.page.mirrored" variant="outline" size="xs" @click="restoreRevision(rev)">
                    <RotateCcw class="size-3" aria-hidden="true" />
                    Restore
                  </Button>
                  <Button
                    v-if="idx > 0 && !props.page.mirrored"
                    variant="ghost"
                    size="icon-xs"
                    class="text-destructive hover:text-destructive"
                    aria-label="Delete revision"
                    @click="deleteRevision(rev)"
                  >
                    <Trash2 class="size-3.5" aria-hidden="true" />
                  </Button>
                </div>
              </TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </Card>

      <div v-if="props.revisions_pagination?.previous || props.revisions_pagination?.next" class="flex items-center justify-between">
        <Button v-if="props.revisions_pagination?.previous" variant="outline" size="sm" as-child>
          <Link :href="mountUrl(props.revisions_pagination.previous)">
            <ChevronLeft class="size-4" aria-hidden="true" />
            Previous
          </Link>
        </Button>
        <div v-else />
        <Button v-if="props.revisions_pagination?.next" variant="outline" size="sm" as-child>
          <Link :href="mountUrl(props.revisions_pagination.next)">
            Next
            <ChevronRight class="size-4" aria-hidden="true" />
          </Link>
        </Button>
      </div>
    </div>
  </AppLayout>
</template>
