<script setup lang="ts">
import { computed } from 'vue';
import {
  ArrowUpDown,
  Copy,
  Palette,
  ScrollText,
  ShieldCheck,
  ToggleRight,
  Upload,
  UserPlus,
  Users,
  Webhook,
  Wrench,
} from 'lucide-vue-next';
import { useAuth } from '@/composables/useAuth';
import type { BreadcrumbItem } from '@/types/inertia';
import SectionLayout, { type SectionNavGroup, type SectionNavItem } from './SectionLayout.vue';

/**
 * Admin area. Each entry is listed only when the viewer holds the permission
 * the server enforces for it.
 *
 *   <SettingsLayout active="users" description="Everyone with access.">…</SettingsLayout>
 */
const props = withDefaults(
  defineProps<{
    /** features | customization | registration | users | roles | audit | webhooks | maintenance | duplicates | imports */
    active?: string;
    title?: string;
    description?: string;
    breadcrumbs?: BreadcrumbItem[];
    wide?: boolean;
  }>(),
  { active: undefined, title: undefined, description: undefined, breadcrumbs: undefined },
);

const { can } = useAuth();

const groups = computed<SectionNavGroup[]>(() => {
  const settings = can('settings-manage');
  const users = can('users-manage');
  const visible = (rows: Array<SectionNavItem & { show: boolean }>): SectionNavItem[] =>
    rows.filter((row) => row.show).map(({ show: _show, ...item }) => item);

  return [
    {
      label: 'Workspace',
      items: visible([
        { key: 'features', label: 'Features', href: '/settings/features', icon: ToggleRight, show: settings },
        { key: 'customization', label: 'Customization', href: '/settings/customization', icon: Palette, show: settings },
        { key: 'registration', label: 'Registration', href: '/settings/registration', icon: UserPlus, show: settings },
        { key: 'sorting', label: 'Sorting', href: '/settings/sorting', icon: ArrowUpDown, show: settings },
      ]),
    },
    {
      label: 'People',
      items: visible([
        { key: 'users', label: 'Users', href: '/settings/users', icon: Users, show: users },
        { key: 'roles', label: 'Roles', href: '/settings/roles', icon: ShieldCheck, show: can('user-roles-manage') },
        { key: 'audit', label: 'Audit Log', href: '/settings/audit', icon: ScrollText, show: settings },
      ]),
    },
    {
      label: 'Operations',
      items: visible([
        { key: 'webhooks', label: 'Webhooks', href: '/settings/webhooks', icon: Webhook, show: settings },
        { key: 'maintenance', label: 'Maintenance', href: '/settings/maintenance', icon: Wrench, show: settings },
        { key: 'duplicates', label: 'Duplicates', href: '/settings/duplicates', icon: Copy, show: settings },
        { key: 'imports', label: 'Imports', href: '/import', icon: Upload, show: can('content-import') },
      ]),
    },
  ].filter((group) => group.items.length > 0);
});
</script>

<template>
  <SectionLayout
    section="Settings"
    section-href="/settings"
    active-nav="settings"
    :groups="groups"
    :active="props.active"
    :title="props.title"
    :description="props.description"
    :breadcrumbs="props.breadcrumbs"
    :wide="props.wide"
  >
    <template v-if="$slots.actions" #actions><slot name="actions" /></template>
    <template v-if="$slots.description" #description><slot name="description" /></template>
    <template v-if="$slots.toolbar" #toolbar><slot name="toolbar" /></template>
    <slot />
  </SectionLayout>
</template>
