<script setup lang="ts">
import { ref } from 'vue';
import { Link, router } from '@inertiajs/vue3';
import { ChevronLeft, ChevronRight, ScrollText, Search, X } from 'lucide-vue-next';
import SettingsLayout from '@/layouts/SettingsLayout.vue';
import {
  Badge,
  Button,
  Card,
  EmptyState,
  Input,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui';
import { mountUrl } from '@/lib/utils';

interface AuditRow {
  id?: number;
  type: string;
  detail?: string;
  ip?: string;
  user?: { name?: string; slug?: string } | null;
  entity?: { name?: string; url?: string } | null;
  created_at?: string;
  created_at_relative?: string;
}

const props = defineProps<{
  pageTitle?: string;
  activities?: AuditRow[];
  filters?: { event?: string; ip?: string; date_from?: string; date_to?: string };
  pagination?: { previous?: string | null; next?: string | null };
}>();

const event = ref(props.filters?.event ?? '');
const ip = ref(props.filters?.ip ?? '');
const dateFrom = ref(props.filters?.date_from ?? '');
const dateTo = ref(props.filters?.date_to ?? '');

function applyFilters(): void {
  const qs = new URLSearchParams();
  if (event.value.trim()) qs.set('event', event.value.trim());
  if (ip.value.trim()) qs.set('ip', ip.value.trim());
  if (dateFrom.value) qs.set('date_from', dateFrom.value);
  if (dateTo.value) qs.set('date_to', dateTo.value);
  const q = qs.toString();
  router.visit(mountUrl(q ? `/settings/audit?${q}` : '/settings/audit'));
}

function reset(): void {
  event.value = '';
  ip.value = '';
  dateFrom.value = '';
  dateTo.value = '';
  router.visit(mountUrl('/settings/audit'));
}
</script>

<template>
  <SettingsLayout
    active="audit"
    :title="props.pageTitle || 'Audit Log'"
    description="Filter and inspect workspace activity, mutations, sign-ins, and MCP tool calls."
    wide
  >
    <div class="flex flex-col gap-5">
      <form class="flex flex-wrap items-center gap-2" @submit.prevent="applyFilters">
        <Input v-model="event" placeholder="Event (e.g. page_update)" class="h-8 w-44 text-xs" />
        <Input v-model="ip" placeholder="IP address" class="h-8 w-36 text-xs" />
        <Input v-model="dateFrom" type="date" class="h-8 w-36 text-xs" />
        <Input v-model="dateTo" type="date" class="h-8 w-36 text-xs" />
        <Button type="submit" variant="outline" size="sm">
          <Search class="size-3.5" aria-hidden="true" />
          Filter
        </Button>
        <Button
          v-if="event || ip || dateFrom || dateTo"
          type="button"
          variant="ghost"
          size="sm"
          @click="reset"
        >
          <X class="size-3.5" aria-hidden="true" />
          Reset
        </Button>
      </form>

      <EmptyState
        v-if="!props.activities?.length"
        :icon="ScrollText"
        title="No matching audit events"
        description="Try widening your date range or clearing filters."
      />

      <Card v-else class="overflow-hidden">
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Event</TableHead>
              <TableHead>Detail</TableHead>
              <TableHead class="hidden sm:table-cell">Actor</TableHead>
              <TableHead class="hidden lg:table-cell">IP</TableHead>
              <TableHead class="text-right">Time</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="(row, idx) in props.activities" :key="row.id ?? idx">
              <TableCell>
                <Badge variant="outline" size="sm" class="font-mono">{{ row.type }}</Badge>
              </TableCell>
              <TableCell class="max-w-xs truncate text-xs">
                <Link
                  v-if="row.entity?.url"
                  :href="mountUrl(row.entity.url)"
                  class="font-medium text-link hover:underline"
                >
                  {{ row.entity.name }}
                </Link>
                <span v-else class="text-muted-foreground">{{ row.detail || '—' }}</span>
              </TableCell>
              <TableCell class="hidden sm:table-cell text-xs text-muted-foreground">
                {{ row.user?.name || 'System' }}
              </TableCell>
              <TableCell class="hidden lg:table-cell font-mono text-xs text-muted-foreground">
                {{ row.ip || '—' }}
              </TableCell>
              <TableCell class="text-right text-xs text-muted-foreground whitespace-nowrap">
                {{ row.created_at_relative || row.created_at || '' }}
              </TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </Card>

      <div v-if="props.pagination?.previous || props.pagination?.next" class="flex items-center justify-between">
        <Button v-if="props.pagination?.previous" variant="outline" size="sm" as-child>
          <Link :href="mountUrl(props.pagination.previous)">
            <ChevronLeft class="size-4" aria-hidden="true" />
            Previous
          </Link>
        </Button>
        <div v-else />
        <Button v-if="props.pagination?.next" variant="outline" size="sm" as-child>
          <Link :href="mountUrl(props.pagination.next)">
            Next
            <ChevronRight class="size-4" aria-hidden="true" />
          </Link>
        </Button>
      </div>
    </div>
  </SettingsLayout>
</template>
