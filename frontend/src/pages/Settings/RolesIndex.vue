<script setup lang="ts">
import { Link } from '@inertiajs/vue3';
import { Plus, ShieldCheck } from 'lucide-vue-next';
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

interface RoleRow {
  id: number;
  display_name: string;
  description?: string;
  system_name?: string;
  mfa_enforced?: boolean;
  users_count?: number;
}

const props = defineProps<{
  pageTitle?: string;
  roles: RoleRow[];
}>();
</script>

<template>
  <SettingsLayout
    active="roles"
    :title="props.pageTitle || 'Roles'"
    description="Define role-based permissions, MFA enforcement, and SSO role mapping."
    wide
  >
    <template #actions>
      <Button size="sm" as-child>
        <Link :href="mountUrl('/settings/roles/new')">
          <Plus class="size-3.5" aria-hidden="true" />
          Create role
        </Link>
      </Button>
    </template>

    <EmptyState
      v-if="!props.roles.length"
      :icon="ShieldCheck"
      title="No roles found"
    />

    <Card v-else class="overflow-hidden">
      <Table>
        <TableHeader>
          <TableRow>
            <TableHead>Role</TableHead>
            <TableHead class="hidden sm:table-cell text-right">Users</TableHead>
            <TableHead class="hidden md:table-cell">MFA</TableHead>
            <TableHead class="text-right">Manage</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          <TableRow v-for="role in props.roles" :key="role.id">
            <TableCell>
              <Link :href="mountUrl(`/settings/roles/${role.id}`)" class="group block">
                <div class="flex items-center gap-2">
                  <span class="font-medium text-foreground group-hover:text-primary">{{ role.display_name }}</span>
                  <Badge v-if="role.system_name" variant="outline" size="sm">System</Badge>
                </div>
                <p v-if="role.description" class="mt-0.5 text-xs text-muted-foreground">{{ role.description }}</p>
              </Link>
            </TableCell>
            <TableCell class="hidden sm:table-cell text-right tabular-nums text-muted-foreground">
              {{ role.users_count ?? 0 }}
            </TableCell>
            <TableCell class="hidden md:table-cell">
              <Badge v-if="role.mfa_enforced" variant="warning" size="sm">Required</Badge>
              <span v-else class="text-xs text-muted-foreground">Optional</span>
            </TableCell>
            <TableCell class="text-right">
              <Button variant="ghost" size="xs" as-child>
                <Link :href="mountUrl(`/settings/roles/${role.id}`)">Edit</Link>
              </Button>
            </TableCell>
          </TableRow>
        </TableBody>
      </Table>
    </Card>
  </SettingsLayout>
</template>
