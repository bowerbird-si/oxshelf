<script setup lang="ts">
import { ref } from 'vue';
import { Link, router } from '@inertiajs/vue3';
import { Plus, Search, ShieldCheck, Users } from 'lucide-vue-next';
import SettingsLayout from '@/layouts/SettingsLayout.vue';
import {
  Avatar,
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

interface UserRow {
  id: number;
  name: string;
  email: string;
  slug: string;
  avatar_url?: string | null;
  roles?: Array<{ id: number; display_name: string }>;
  mfa_values_count?: number;
  last_activity_at_relative?: string;
}

const props = defineProps<{
  pageTitle?: string;
  users: UserRow[];
  list_options?: { search?: string };
}>();

const search = ref(props.list_options?.search ?? '');

function filterUsers(): void {
  const qs = search.value.trim() ? `?search=${encodeURIComponent(search.value.trim())}` : '';
  router.visit(mountUrl(`/settings/users${qs}`));
}
</script>

<template>
  <SettingsLayout
    active="users"
    :title="props.pageTitle || 'Users'"
    description="Manage member accounts, role assignments, and authentication methods."
    wide
  >
    <template #actions>
      <Button size="sm" as-child>
        <Link :href="mountUrl('/settings/users/create')">
          <Plus class="size-3.5" aria-hidden="true" />
          Create user
        </Link>
      </Button>
    </template>

    <div class="flex flex-col gap-5">
      <form class="flex items-center gap-2" @submit.prevent="filterUsers">
        <div class="relative max-w-xs flex-1">
          <Search
            class="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground"
            aria-hidden="true"
          />
          <Input v-model="search" type="search" placeholder="Search name or email…" class="h-8 pl-8 text-xs" />
        </div>
        <Button type="submit" variant="outline" size="sm">Search</Button>
      </form>

      <EmptyState
        v-if="!props.users.length"
        :icon="Users"
        title="No users found"
        description="Try adjusting your search query or create a new user."
      />

      <Card v-else class="overflow-hidden">
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>User</TableHead>
              <TableHead class="hidden md:table-cell">Roles</TableHead>
              <TableHead class="hidden sm:table-cell">MFA</TableHead>
              <TableHead class="text-right">Manage</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="u in props.users" :key="u.id">
              <TableCell>
                <Link :href="mountUrl(`/settings/users/${u.id}`)" class="flex items-center gap-3 group">
                  <Avatar :src="u.avatar_url" :name="u.name" :hue="u.id % 6" size="sm" />
                  <div class="min-w-0">
                    <div class="truncate font-medium text-foreground group-hover:text-primary">{{ u.name }}</div>
                    <div class="truncate text-xs text-muted-foreground">{{ u.email }}</div>
                  </div>
                </Link>
              </TableCell>
              <TableCell class="hidden md:table-cell">
                <div class="flex flex-wrap gap-1">
                  <Badge v-for="r in u.roles ?? []" :key="r.id" variant="secondary" size="sm">
                    {{ r.display_name }}
                  </Badge>
                </div>
              </TableCell>
              <TableCell class="hidden sm:table-cell">
                <Badge v-if="(u.mfa_values_count ?? 0) > 0" variant="success" size="sm">
                  <ShieldCheck class="size-3" aria-hidden="true" />
                  Enabled
                </Badge>
                <span v-else class="text-xs text-muted-foreground">Off</span>
              </TableCell>
              <TableCell class="text-right">
                <Button variant="ghost" size="xs" as-child>
                  <Link :href="mountUrl(`/settings/users/${u.id}`)">Edit</Link>
                </Button>
              </TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </Card>
    </div>
  </SettingsLayout>
</template>
