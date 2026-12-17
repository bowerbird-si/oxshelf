<script setup lang="ts">
import { computed, ref } from 'vue';
import { Link, router } from '@inertiajs/vue3';
import { ArrowLeft, Plus, Save, Shield, Trash2 } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import {
  Button,
  Card,
  CardContent,
  CardHeader,
  CardTitle,
  Checkbox,
  Select,
  Switch,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui';
import { mountUrl } from '@/lib/utils';

interface RoleInfo {
  id: number;
  display_name: string;
  description?: string;
}

interface RolePermRule {
  role: RoleInfo;
  view: boolean;
  create: boolean;
  update: boolean;
  delete: boolean;
}

interface EntityTarget {
  id: number;
  name: string;
  url: string;
}

const props = defineProps<{
  pageTitle?: string;
  entityKind: 'shelf' | 'book' | 'chapter' | 'page';
  shelf?: EntityTarget;
  book?: EntityTarget;
  chapter?: EntityTarget;
  page?: EntityTarget;
  data: {
    permissions_with_roles: RolePermRule[];
    roles_not_assigned: RoleInfo[];
    everyone_else_permission: { view: boolean; create: boolean; update: boolean; delete: boolean };
    everyone_else_inheriting: boolean;
  };
}>();

const entity = computed(() => props.page ?? props.chapter ?? props.book ?? props.shelf);
const rules = ref<RolePermRule[]>(props.data.permissions_with_roles.map((r) => ({ ...r })));
const unassigned = ref<RoleInfo[]>([...props.data.roles_not_assigned]);
const everyoneInheriting = ref<boolean>(props.data.everyone_else_inheriting);
const everyoneRule = ref({ ...props.data.everyone_else_permission });
const roleToAdd = ref<string | null>(null);
const saving = ref(false);

const addRoleOptions = computed(() =>
  unassigned.value.map((r) => ({ value: String(r.id), label: r.display_name })),
);

function addRole(): void {
  if (!roleToAdd.value) return;
  const id = Number(roleToAdd.value);
  const role = unassigned.value.find((r) => r.id === id);
  if (!role) return;
  rules.value = [...rules.value, { role, view: true, create: false, update: false, delete: false }];
  unassigned.value = unassigned.value.filter((r) => r.id !== id);
  roleToAdd.value = null;
}

function removeRole(id: number): void {
  const found = rules.value.find((r) => r.role.id === id);
  if (!found) return;
  rules.value = rules.value.filter((r) => r.role.id !== id);
  unassigned.value = [...unassigned.value, found.role].sort((a, b) =>
    a.display_name.localeCompare(b.display_name),
  );
}

function savePermissions(): void {
  if (!entity.value) return;
  saving.value = true;
  const payload: Record<string, string> = {};
  if (everyoneInheriting.value) {
    payload['entity-permissions-inherit'] = '1';
  } else {
    payload['permissions[0][active]'] = '1';
    if (everyoneRule.value.view) payload['permissions[0][view]'] = '1';
    if (everyoneRule.value.create) payload['permissions[0][create]'] = '1';
    if (everyoneRule.value.update) payload['permissions[0][update]'] = '1';
    if (everyoneRule.value.delete) payload['permissions[0][delete]'] = '1';
  }
  for (const r of rules.value) {
    const id = r.role.id;
    payload[`permissions[${id}][active]`] = '1';
    if (r.view) payload[`permissions[${id}][view]`] = '1';
    if (r.create) payload[`permissions[${id}][create]`] = '1';
    if (r.update) payload[`permissions[${id}][update]`] = '1';
    if (r.delete) payload[`permissions[${id}][delete]`] = '1';
  }
  router.put(mountUrl(`${entity.value.url}/permissions`), payload, {
    onFinish: () => {
      saving.value = false;
    },
  });
}
</script>

<template>
  <AppLayout :title="props.pageTitle || 'Permissions'">
    <div v-if="entity" class="mx-auto flex w-full max-w-4xl flex-col gap-6">
      <div class="flex items-center justify-between gap-2">
        <div>
          <div class="flex items-center gap-2">
            <Shield class="size-5 text-primary" aria-hidden="true" />
            <h1 class="text-2xl font-semibold tracking-[-0.025em]">Permissions</h1>
          </div>
          <p class="mt-1 text-sm text-muted-foreground">{{ entity.name }}</p>
        </div>
        <Button variant="ghost" size="sm" as-child>
          <Link :href="mountUrl(entity.url)">
            <ArrowLeft class="size-3.5" aria-hidden="true" />
            Back
          </Link>
        </Button>
      </div>

      <Card>
        <CardHeader class="flex flex-row items-center justify-between gap-4">
          <CardTitle class="text-base">Role overrides</CardTitle>
          <div v-if="addRoleOptions.length > 0" class="flex items-center gap-2">
            <Select v-model="roleToAdd" :options="addRoleOptions" placeholder="Add role override…" size="sm" class="w-48" />
            <Button type="button" variant="outline" size="sm" :disabled="!roleToAdd" @click="addRole">
              <Plus class="size-3.5" aria-hidden="true" />
              Add
            </Button>
          </div>
        </CardHeader>
        <CardContent class="p-0">
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>Role</TableHead>
                <TableHead class="text-center">View</TableHead>
                <TableHead class="text-center">Create</TableHead>
                <TableHead class="text-center">Update</TableHead>
                <TableHead class="text-center">Delete</TableHead>
                <TableHead class="w-12" />
              </TableRow>
            </TableHeader>
            <TableBody>
              <TableRow v-for="rule in rules" :key="rule.role.id">
                <TableCell class="font-medium">{{ rule.role.display_name }}</TableCell>
                <TableCell class="text-center"><Checkbox v-model="rule.view" /></TableCell>
                <TableCell class="text-center"><Checkbox v-model="rule.create" /></TableCell>
                <TableCell class="text-center"><Checkbox v-model="rule.update" /></TableCell>
                <TableCell class="text-center"><Checkbox v-model="rule.delete" /></TableCell>
                <TableCell class="text-right">
                  <Button variant="ghost" size="icon-xs" aria-label="Remove role override" @click="removeRole(rule.role.id)">
                    <Trash2 class="size-3.5 text-muted-foreground" aria-hidden="true" />
                  </Button>
                </TableCell>
              </TableRow>

              <TableRow class="bg-muted/30">
                <TableCell>
                  <div class="font-medium">Everyone else</div>
                  <label class="mt-1 flex items-center gap-2 text-xs text-muted-foreground">
                    <Switch v-model="everyoneInheriting" size="sm" />
                    Inherit defaults
                  </label>
                </TableCell>
                <TableCell class="text-center"><Checkbox v-model="everyoneRule.view" :disabled="everyoneInheriting" /></TableCell>
                <TableCell class="text-center"><Checkbox v-model="everyoneRule.create" :disabled="everyoneInheriting" /></TableCell>
                <TableCell class="text-center"><Checkbox v-model="everyoneRule.update" :disabled="everyoneInheriting" /></TableCell>
                <TableCell class="text-center"><Checkbox v-model="everyoneRule.delete" :disabled="everyoneInheriting" /></TableCell>
                <TableCell />
              </TableRow>
            </TableBody>
          </Table>
        </CardContent>
      </Card>

      <div class="flex items-center justify-end gap-2">
        <Button variant="outline" as-child>
          <Link :href="mountUrl(entity.url)">Cancel</Link>
        </Button>
        <Button :loading="saving" @click="savePermissions">
          <Save class="size-4" aria-hidden="true" />
          Save permissions
        </Button>
      </div>
    </div>
  </AppLayout>
</template>
