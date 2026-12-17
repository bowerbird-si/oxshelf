<script setup lang="ts">
import { Link } from '@inertiajs/vue3';
import { Plus, Webhook } from 'lucide-vue-next';
import SettingsLayout from '@/layouts/SettingsLayout.vue';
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

interface WebhookRow {
  id: number;
  name: string;
  endpoint: string;
  active: boolean;
  events?: string[];
  last_called_at?: string | null;
}

const props = defineProps<{
  pageTitle?: string;
  webhooks: WebhookRow[];
}>();
</script>

<template>
  <SettingsLayout
    active="webhooks"
    :title="props.pageTitle || 'Webhooks'"
    description="Receive HMAC-SHA256 signed event notifications with automatic retries and delivery logs."
    wide
  >
    <template #actions>
      <Button size="sm" as-child>
        <Link :href="mountUrl('/settings/webhooks/create')">
          <Plus class="size-3.5" aria-hidden="true" />
          Create webhook
        </Link>
      </Button>
    </template>

    <EmptyState
      v-if="!props.webhooks.length"
      :icon="Webhook"
      title="No webhooks configured"
      description="Create a webhook to notify external systems when pages, books, or comments change."
    >
      <Button size="sm" as-child>
        <Link :href="mountUrl('/settings/webhooks/create')">
          <Plus class="size-3.5" aria-hidden="true" />
          Create webhook
        </Link>
      </Button>
    </EmptyState>

    <Card v-else class="overflow-hidden">
      <Table>
        <TableHeader>
          <TableRow>
            <TableHead>Webhook</TableHead>
            <TableHead class="hidden md:table-cell">Events</TableHead>
            <TableHead>Status</TableHead>
            <TableHead class="text-right">Manage</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          <TableRow v-for="hook in props.webhooks" :key="hook.id">
            <TableCell>
              <Link :href="mountUrl(`/settings/webhooks/${hook.id}`)" class="group block">
                <div class="font-medium text-foreground group-hover:text-primary">{{ hook.name }}</div>
                <div class="max-w-sm truncate font-mono text-xs text-muted-foreground">{{ hook.endpoint }}</div>
              </Link>
            </TableCell>
            <TableCell class="hidden md:table-cell">
              <div class="flex flex-wrap gap-1">
                <Badge v-for="ev in (hook.events ?? []).slice(0, 3)" :key="ev" variant="outline" size="sm">
                  {{ ev }}
                </Badge>
                <Badge v-if="(hook.events?.length ?? 0) > 3" variant="secondary" size="sm">
                  +{{ (hook.events?.length ?? 0) - 3 }}
                </Badge>
              </div>
            </TableCell>
            <TableCell>
              <Badge :variant="hook.active ? 'success' : 'outline'" size="sm">
                {{ hook.active ? 'Active' : 'Paused' }}
              </Badge>
            </TableCell>
            <TableCell class="text-right">
              <Button variant="ghost" size="xs" as-child>
                <Link :href="mountUrl(`/settings/webhooks/${hook.id}`)">Edit</Link>
              </Button>
            </TableCell>
          </TableRow>
        </TableBody>
      </Table>
    </Card>
  </SettingsLayout>
</template>
