<script setup lang="ts">
import { ref } from 'vue';
import { Link, router, useForm } from '@inertiajs/vue3';
import { ArrowLeft, ArrowUpDown, Plus, Save, Trash2 } from 'lucide-vue-next';
import SettingsLayout from '@/layouts/SettingsLayout.vue';
import {
  Badge,
  Button,
  Card,
  CardContent,
  CardHeader,
  CardTitle,
  EmptyState,
  Input,
  Label,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui';
import { mountUrl } from '@/lib/utils';

interface SortRule {
  id: number;
  name: string;
  operations?: Array<{ value?: string; label?: string }>;
}

const props = defineProps<{
  pageTitle?: string;
  action?: 'index' | 'create' | 'edit';
  settings?: Record<string, unknown>;
  sort_rules?: SortRule[];
  rule?: SortRule;
  configured_ops?: Array<{ value?: string; label?: string }>;
  available_ops?: Array<{ value: string; label: string }>;
}>();

const s = props.settings ?? {};
const pageCountsForm = useForm({
  'setting-lists-page-count-shelves': String(s['lists-page-count-shelves'] || 18),
  'setting-lists-page-count-books': String(s['lists-page-count-books'] || 18),
  'setting-lists-page-count-search': String(s['lists-page-count-search'] || 20),
});

const ruleForm = useForm({
  name: props.rule?.name ?? '',
  sequence: (props.configured_ops ?? []).map((o) => o.value).filter(Boolean).join(','),
});

const selectedOps = ref<string[]>(
  (props.configured_ops ?? []).map((o) => o.value ?? '').filter(Boolean),
);

function toggleOp(val: string): void {
  if (selectedOps.value.includes(val)) {
    selectedOps.value = selectedOps.value.filter((x) => x !== val);
  } else {
    selectedOps.value = [...selectedOps.value, val];
  }
  ruleForm.sequence = selectedOps.value.join(',');
}

function savePageCounts(): void {
  pageCountsForm.post(mountUrl('/settings/sorting'));
}

function saveRule(): void {
  ruleForm.sequence = selectedOps.value.join(',');
  if (props.action === 'edit' && props.rule) {
    ruleForm.put(mountUrl(`/settings/sorting/rules/${props.rule.id}`));
  } else {
    ruleForm.post(mountUrl('/settings/sorting/rules'));
  }
}

function deleteRule(id: number): void {
  router.delete(mountUrl(`/settings/sorting/rules/${id}`), { data: { confirm: 'true' } });
}
</script>

<template>
  <SettingsLayout
    active="sorting"
    :title="props.pageTitle || 'Sorting'"
    description="Configure automatic book sort rules and list pagination sizes."
  >
    <!-- Rule create / edit -->
    <div v-if="props.action === 'create' || props.action === 'edit'" class="flex flex-col gap-5">
      <div>
        <Button variant="ghost" size="sm" as-child>
          <Link :href="mountUrl('/settings/sorting')">
            <ArrowLeft class="size-3.5" aria-hidden="true" />
            All sort rules
          </Link>
        </Button>
      </div>

      <Card>
        <CardHeader>
          <CardTitle class="text-base">
            {{ props.action === 'edit' ? `Edit sort rule: ${props.rule?.name}` : 'Create sort rule' }}
          </CardTitle>
        </CardHeader>
        <CardContent>
          <form class="flex flex-col gap-5" @submit.prevent="saveRule">
            <div class="flex max-w-md flex-col gap-1.5">
              <Label for="rule-name">Rule name</Label>
              <Input id="rule-name" v-model="ruleForm.name" required autofocus />
              <p v-if="ruleForm.errors.name" class="text-xs text-destructive">{{ ruleForm.errors.name }}</p>
            </div>

            <div class="flex flex-col gap-2">
              <Label>Operations (in execution order)</Label>
              <div class="flex flex-wrap gap-2">
                <Button
                  v-for="op in [...(props.configured_ops ?? []), ...(props.available_ops ?? [])]"
                  :key="op.value"
                  type="button"
                  size="xs"
                  :variant="selectedOps.includes(op.value || '') ? 'default' : 'outline'"
                  @click="toggleOp(op.value || '')"
                >
                  {{ op.label }}
                </Button>
              </div>
            </div>

            <div class="flex items-center justify-between pt-2">
              <Button
                v-if="props.action === 'edit' && props.rule"
                type="button"
                variant="ghost"
                size="sm"
                class="text-destructive hover:text-destructive"
                @click="deleteRule(props.rule.id)"
              >
                <Trash2 class="size-3.5" aria-hidden="true" />
                Delete rule
              </Button>
              <div v-else />
              <Button type="submit" :loading="ruleForm.processing">
                <Save class="size-4" aria-hidden="true" />
                Save rule
              </Button>
            </div>
          </form>
        </CardContent>
      </Card>
    </div>

    <!-- Index -->
    <div v-else class="flex flex-col gap-6">
      <Card>
        <CardHeader class="flex flex-row items-center justify-between">
          <CardTitle class="text-base">Sort rules</CardTitle>
          <Button size="sm" as-child>
            <Link :href="mountUrl('/settings/sorting/rules/new')">
              <Plus class="size-3.5" aria-hidden="true" />
              New rule
            </Link>
          </Button>
        </CardHeader>
        <CardContent class="p-0">
          <Table v-if="props.sort_rules?.length">
            <TableHeader>
              <TableRow>
                <TableHead>Name</TableHead>
                <TableHead>Operations</TableHead>
                <TableHead class="text-right">Action</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              <TableRow v-for="rule in props.sort_rules" :key="rule.id">
                <TableCell class="font-medium">{{ rule.name }}</TableCell>
                <TableCell>
                  <div class="flex flex-wrap gap-1">
                    <Badge v-for="(op, i) in rule.operations ?? []" :key="i" variant="outline" size="sm">
                      {{ op.label || op.value }}
                    </Badge>
                  </div>
                </TableCell>
                <TableCell class="text-right">
                  <Button variant="ghost" size="xs" as-child>
                    <Link :href="mountUrl(`/settings/sorting/rules/${rule.id}`)">Edit</Link>
                  </Button>
                </TableCell>
              </TableRow>
            </TableBody>
          </Table>
          <div v-else class="p-6">
            <EmptyState
              variant="plain"
              size="sm"
              :icon="ArrowUpDown"
              title="No sort rules defined"
              description="Create reusable sort rules for automatically ordering books."
            />
          </div>
        </CardContent>
      </Card>

      <Card>
        <CardHeader><CardTitle class="text-base">Items per page</CardTitle></CardHeader>
        <CardContent>
          <form class="flex flex-col gap-4" @submit.prevent="savePageCounts">
            <div class="grid grid-cols-1 gap-4 sm:grid-cols-3">
              <div class="flex flex-col gap-1.5">
                <Label for="cnt-shelves">Shelves</Label>
                <Input id="cnt-shelves" v-model="pageCountsForm['setting-lists-page-count-shelves']" type="number" min="1" max="500" />
              </div>
              <div class="flex flex-col gap-1.5">
                <Label for="cnt-books">Books</Label>
                <Input id="cnt-books" v-model="pageCountsForm['setting-lists-page-count-books']" type="number" min="1" max="500" />
              </div>
              <div class="flex flex-col gap-1.5">
                <Label for="cnt-search">Search results</Label>
                <Input id="cnt-search" v-model="pageCountsForm['setting-lists-page-count-search']" type="number" min="1" max="500" />
              </div>
            </div>
            <div class="flex justify-end">
              <Button type="submit" :loading="pageCountsForm.processing">
                <Save class="size-4" aria-hidden="true" />
                Save pagination
              </Button>
            </div>
          </form>
        </CardContent>
      </Card>
    </div>
  </SettingsLayout>
</template>
