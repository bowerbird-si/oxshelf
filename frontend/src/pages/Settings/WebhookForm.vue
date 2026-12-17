<script setup lang="ts">
import { computed, ref } from 'vue';
import { Link, router, useForm } from '@inertiajs/vue3';
import { ArrowLeft, Check, Copy, KeyRound, RefreshCw, Save, Trash2 } from 'lucide-vue-next';
import SettingsLayout from '@/layouts/SettingsLayout.vue';
import {
  Badge,
  Button,
  Card,
  CardContent,
  CardHeader,
  CardTitle,
  Checkbox,
  Input,
  Label,
  Select,
  Switch,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui';
import { useToast } from '@/composables/useToast';
import { apiJson, mountUrl } from '@/lib/utils';

interface DeliveryRow {
  delivery_id: string;
  event: string;
  attempt: number;
  status: string;
  http_status?: number | null;
  duration_ms?: number | null;
  error_summary?: string | null;
}

const props = defineProps<{
  pageTitle?: string;
  action?: 'create' | 'edit' | 'delete';
  webhook?: {
    id: number;
    name: string;
    endpoint: string;
    timeout: number;
    active: boolean;
    events?: string[];
  };
  signing?: {
    has_secret?: boolean;
    has_previous_secret?: boolean;
    rotation_active?: boolean;
    rotation_expires_at?: string | null;
    app_key_configured?: boolean;
    max_attempts?: number;
    store_response_excerpt?: boolean;
  };
  generated_secret?: string | null;
  deliveries?: DeliveryRow[];
  activity_types?: string[];
}>();

const toast = useToast();
const isEdit = computed(() => props.action === 'edit' && Boolean(props.webhook));
const selectedEvents = ref<string[]>([...(props.webhook?.events ?? ['all'])]);
const deliveries = ref<DeliveryRow[]>([...(props.deliveries ?? [])]);
const deliveryStatus = ref<string>('__all__');
const loadingDeliveries = ref(false);
const copiedSecret = ref(false);
const deleting = ref(false);

const form = useForm({
  name: props.webhook?.name ?? '',
  endpoint: props.webhook?.endpoint ?? '',
  timeout: props.webhook?.timeout ?? 3,
  active: props.webhook?.active ?? true,
});

function toggleEvent(ev: string, checked: boolean | 'indeterminate'): void {
  if (checked === true) {
    if (!selectedEvents.value.includes(ev)) selectedEvents.value = [...selectedEvents.value, ev];
  } else {
    selectedEvents.value = selectedEvents.value.filter((x) => x !== ev);
  }
}

function submit(): void {
  const payload = form.transform((d) => {
    const out: Record<string, unknown> = {
      name: d.name,
      endpoint: d.endpoint,
      timeout: String(d.timeout),
      active: d.active ? 'true' : 'false',
    };
    selectedEvents.value.forEach((ev, idx) => {
      out[`events[${idx}]`] = ev;
    });
    return out;
  });

  if (isEdit.value && props.webhook) {
    payload.put(mountUrl(`/settings/webhooks/${props.webhook.id}`));
  } else {
    payload.post(mountUrl('/settings/webhooks/create'));
  }
}

function secretAction(action: 'generate' | 'rotate' | 'finalize' | 'revoke'): void {
  if (!props.webhook) return;
  router.post(mountUrl(`/settings/webhooks/${props.webhook.id}/secret`), { action });
}

function confirmDelete(): void {
  if (!props.webhook) return;
  deleting.value = true;
  router.delete(mountUrl(`/settings/webhooks/${props.webhook.id}`), {
    onFinish: () => {
      deleting.value = false;
    },
  });
}

async function refreshDeliveries(): Promise<void> {
  if (!props.webhook) return;
  loadingDeliveries.value = true;
  try {
    const qs = deliveryStatus.value !== '__all__' ? `?status=${deliveryStatus.value}` : '';
    const res = await apiJson<{ deliveries: DeliveryRow[] }>(
      `/ajax/ui/webhooks/${props.webhook.id}/deliveries${qs}`,
    );
    deliveries.value = res.deliveries;
  } catch (err) {
    toast.error(err instanceof Error ? err.message : 'Could not load deliveries.');
  } finally {
    loadingDeliveries.value = false;
  }
}

async function clearDeliveries(): Promise<void> {
  if (!props.webhook) return;
  loadingDeliveries.value = true;
  try {
    await apiJson(`/ajax/ui/webhooks/${props.webhook.id}/deliveries`, { method: 'DELETE' });
    deliveries.value = [];
    toast.success('Delivery history cleared');
  } catch (err) {
    toast.error(err instanceof Error ? err.message : 'Could not clear deliveries.');
  } finally {
    loadingDeliveries.value = false;
  }
}

async function copySecret(): Promise<void> {
  if (!props.generated_secret) return;
  await navigator.clipboard.writeText(props.generated_secret);
  copiedSecret.value = true;
  toast.success('Signing secret copied');
  setTimeout(() => {
    copiedSecret.value = false;
  }, 2000);
}

const statusOptions = [
  { value: '__all__', label: 'All statuses' },
  { value: 'succeeded', label: 'Succeeded' },
  { value: 'retrying', label: 'Retrying' },
  { value: 'failed', label: 'Failed' },
];
</script>

<template>
  <SettingsLayout
    active="webhooks"
    :title="props.pageTitle || (isEdit ? 'Edit Webhook' : 'Create Webhook')"
    description="Configure endpoint URL, subscribed events, HMAC signing secrets, and delivery logs."
    wide
  >
    <div class="flex flex-col gap-5">
      <div>
        <Button variant="ghost" size="sm" as-child>
          <Link :href="mountUrl('/settings/webhooks')">
            <ArrowLeft class="size-3.5" aria-hidden="true" />
            All webhooks
          </Link>
        </Button>
      </div>

      <!-- Delete confirmation -->
      <Card v-if="props.action === 'delete' && props.webhook" class="border-destructive/35">
        <CardHeader><CardTitle class="text-base">Delete webhook “{{ props.webhook.name }}”?</CardTitle></CardHeader>
        <CardContent class="flex flex-col gap-4">
          <p class="text-sm text-muted-foreground">
            This will remove the webhook and its signing secrets immediately.
          </p>
          <div class="flex justify-end gap-2">
            <Button variant="outline" as-child>
              <Link :href="mountUrl(`/settings/webhooks/${props.webhook.id}`)">Cancel</Link>
            </Button>
            <Button variant="destructive" :loading="deleting" @click="confirmDelete">
              <Trash2 class="size-4" aria-hidden="true" />
              Delete webhook
            </Button>
          </div>
        </CardContent>
      </Card>

      <template v-else>
        <!-- One-time secret reveal -->
        <Card v-if="props.generated_secret" class="border-success/40 bg-success/5">
          <CardHeader>
            <CardTitle class="flex items-center gap-2 text-sm text-success">
              <KeyRound class="size-4" aria-hidden="true" />
              Signing secret (shown once — copy it now)
            </CardTitle>
          </CardHeader>
          <CardContent class="flex items-center gap-2">
            <code class="flex-1 overflow-x-auto rounded-md border bg-card px-3 py-2 font-mono text-xs">
              {{ props.generated_secret }}
            </code>
            <Button variant="outline" size="sm" @click="copySecret">
              <Check v-if="copiedSecret" class="size-3.5 text-success" aria-hidden="true" />
              <Copy v-else class="size-3.5" aria-hidden="true" />
              {{ copiedSecret ? 'Copied' : 'Copy' }}
            </Button>
          </CardContent>
        </Card>

        <!-- Main config form -->
        <form class="flex flex-col gap-6" @submit.prevent="submit">
          <Card>
            <CardHeader><CardTitle class="text-base">Endpoint</CardTitle></CardHeader>
            <CardContent class="flex flex-col gap-4">
              <div class="grid grid-cols-1 gap-4 sm:grid-cols-2">
                <div class="flex flex-col gap-1.5">
                  <Label for="wh-name">Name</Label>
                  <Input id="wh-name" v-model="form.name" required autofocus :invalid="Boolean(form.errors.name)" />
                  <p v-if="form.errors.name" class="text-xs text-destructive">{{ form.errors.name }}</p>
                </div>
                <div class="flex flex-col gap-1.5">
                  <Label for="wh-timeout">Timeout (seconds)</Label>
                  <Input id="wh-timeout" v-model.number="form.timeout" type="number" min="1" max="60" />
                </div>
              </div>

              <div class="flex flex-col gap-1.5">
                <Label for="wh-endpoint">Endpoint URL</Label>
                <Input
                  id="wh-endpoint"
                  v-model="form.endpoint"
                  type="url"
                  placeholder="https://hooks.example.com/oxshelf"
                  required
                  :invalid="Boolean(form.errors.endpoint)"
                />
                <p v-if="form.errors.endpoint" class="text-xs text-destructive">{{ form.errors.endpoint }}</p>
              </div>

              <div class="flex items-center justify-between border-t pt-4">
                <div>
                  <div class="text-sm font-medium">Webhook active</div>
                  <p class="text-xs text-muted-foreground">Pause or resume event delivery without deleting the endpoint.</p>
                </div>
                <Switch v-model="form.active" />
              </div>
            </CardContent>
          </Card>

          <Card>
            <CardHeader><CardTitle class="text-base">Subscribed events</CardTitle></CardHeader>
            <CardContent class="grid grid-cols-1 gap-2 sm:grid-cols-2 lg:grid-cols-3">
              <label
                v-for="ev in ['all', ...(props.activity_types ?? [])]"
                :key="ev"
                class="flex cursor-pointer items-center gap-2 rounded-md border px-2.5 py-1.5 font-mono text-xs hover:bg-muted/40"
              >
                <Checkbox
                  :model-value="selectedEvents.includes(ev)"
                  @update:model-value="(val) => toggleEvent(ev, val)"
                />
                <span class="truncate">{{ ev }}</span>
              </label>
            </CardContent>
          </Card>

          <div class="flex items-center justify-between">
            <Button
              v-if="isEdit && props.webhook"
              variant="ghost"
              size="sm"
              class="text-destructive hover:text-destructive"
              as-child
            >
              <Link :href="mountUrl(`/settings/webhooks/${props.webhook.id}/delete`)">
                <Trash2 class="size-3.5" aria-hidden="true" />
                Delete webhook
              </Link>
            </Button>
            <div v-else />
            <Button type="submit" :loading="form.processing">
              <Save class="size-4" aria-hidden="true" />
              {{ isEdit ? 'Save webhook' : 'Create webhook' }}
            </Button>
          </div>
        </form>

        <!-- Signing secret management -->
        <Card v-if="isEdit && props.webhook && props.signing">
          <CardHeader><CardTitle class="text-base">HMAC-SHA256 Signing</CardTitle></CardHeader>
          <CardContent class="flex flex-wrap items-center justify-between gap-4">
            <div class="flex items-center gap-2 text-sm">
              <Badge :variant="props.signing.has_secret ? 'success' : 'outline'">
                {{ props.signing.has_secret ? 'Signed deliveries' : 'Unsigned' }}
              </Badge>
              <Badge
                v-if="props.signing.has_previous_secret || props.signing.rotation_active"
                variant="warning"
              >
                Rotation overlap active
              </Badge>
            </div>
            <div class="flex flex-wrap items-center gap-2">
              <Button
                v-if="!props.signing.has_secret"
                variant="outline"
                size="sm"
                :disabled="!props.signing.app_key_configured"
                @click="secretAction('generate')"
              >
                <KeyRound class="size-3.5" aria-hidden="true" />
                Generate secret
              </Button>
              <template v-else>
                <Button variant="outline" size="sm" @click="secretAction('rotate')">Rotate secret</Button>
                <Button
                  v-if="props.signing.has_previous_secret || props.signing.rotation_active"
                  variant="outline"
                  size="sm"
                  @click="secretAction('finalize')"
                >
                  Finalize rotation
                </Button>
                <Button variant="ghost" size="sm" class="text-destructive hover:text-destructive" @click="secretAction('revoke')">
                  Revoke secret
                </Button>
              </template>
            </div>
          </CardContent>
        </Card>

        <!-- Delivery history -->
        <Card v-if="isEdit && props.webhook">
          <CardHeader class="flex flex-row flex-wrap items-center justify-between gap-2">
            <CardTitle class="text-base">Delivery history</CardTitle>
            <div class="flex items-center gap-2">
              <Select
                v-model="deliveryStatus"
                :options="statusOptions"
                size="sm"
                class="w-36"
                @update:model-value="refreshDeliveries"
              />
              <Button variant="outline" size="sm" :disabled="loadingDeliveries" @click="refreshDeliveries">
                <RefreshCw class="size-3.5" :class="loadingDeliveries ? 'animate-spin' : ''" aria-hidden="true" />
                Refresh
              </Button>
              <Button
                v-if="deliveries.length > 0"
                variant="ghost"
                size="sm"
                class="text-destructive hover:text-destructive"
                @click="clearDeliveries"
              >
                Clear
              </Button>
            </div>
          </CardHeader>
          <CardContent class="p-0">
            <Table v-if="deliveries.length > 0">
              <TableHeader>
                <TableRow>
                  <TableHead>Event</TableHead>
                  <TableHead>Status</TableHead>
                  <TableHead>HTTP</TableHead>
                  <TableHead>Attempt</TableHead>
                  <TableHead class="text-right">Duration</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                <TableRow v-for="d in deliveries" :key="`${d.delivery_id}-${d.attempt}`">
                  <TableCell class="font-mono text-xs">{{ d.event }}</TableCell>
                  <TableCell>
                    <Badge
                      :variant="d.status === 'succeeded' ? 'success' : d.status === 'retrying' ? 'warning' : 'destructive'"
                      size="sm"
                    >
                      {{ d.status }}
                    </Badge>
                  </TableCell>
                  <TableCell class="font-mono text-xs text-muted-foreground">{{ d.http_status ?? '—' }}</TableCell>
                  <TableCell class="tabular-nums text-xs text-muted-foreground">#{{ d.attempt }}</TableCell>
                  <TableCell class="text-right tabular-nums text-xs text-muted-foreground">
                    {{ d.duration_ms != null ? `${d.duration_ms} ms` : '—' }}
                  </TableCell>
                </TableRow>
              </TableBody>
            </Table>
            <p v-else class="px-6 pb-5 text-sm text-muted-foreground">No deliveries recorded yet.</p>
          </CardContent>
        </Card>
      </template>
    </div>
  </SettingsLayout>
</template>
