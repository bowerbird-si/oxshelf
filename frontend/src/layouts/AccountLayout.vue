<script setup lang="ts">
import { computed } from 'vue';
import { Bell, Keyboard, KeyRound, MonitorCog, Plug, ShieldCheck, Trash2, UserRound } from 'lucide-vue-next';
import { useAuth } from '@/composables/useAuth';
import type { BreadcrumbItem } from '@/types/inertia';
import SectionLayout, { type SectionNavGroup, type SectionNavItem } from './SectionLayout.vue';

/**
 * The signed-in user's own account area.
 *
 *   <AccountLayout active="profile" description="How you appear to others.">…</AccountLayout>
 */
const props = withDefaults(
  defineProps<{
    /** profile | auth | interface | notifications | shortcuts | api-tokens | mcp | delete */
    active?: string;
    title?: string;
    description?: string;
    breadcrumbs?: BreadcrumbItem[];
    wide?: boolean;
  }>(),
  { active: undefined, title: undefined, description: undefined, breadcrumbs: undefined },
);

const { app, can } = useAuth();

const groups = computed<SectionNavGroup[]>(() => {
  const account: SectionNavItem[] = [
    { key: 'profile', label: 'Profile', href: '/my-account/profile', icon: UserRound },
    { key: 'auth', label: 'Access & Security', href: '/my-account/auth', icon: ShieldCheck },
  ];
  const preferences: SectionNavItem[] = [
    { key: 'interface', label: 'Interface', href: '/my-account/interface', icon: MonitorCog },
  ];
  if (can('receive-notifications')) {
    preferences.push({ key: 'notifications', label: 'Notifications', href: '/my-account/notifications', icon: Bell });
  }
  preferences.push({ key: 'shortcuts', label: 'Shortcuts', href: '/my-account/shortcuts', icon: Keyboard });

  const advanced: SectionNavItem[] = [];
  if (can('access-api')) {
    // Tokens are managed on the Access & Security page.
    advanced.push({ key: 'api-tokens', label: 'API Tokens', href: '/my-account/auth#api-tokens', icon: KeyRound });
  }
  if (app.value?.mcpEnabled) {
    advanced.push({ key: 'mcp', label: 'MCP Server', href: '/my-account/auth#mcp-connections', icon: Plug });
  }
  advanced.push({
    key: 'delete',
    label: 'Delete Account',
    href: '/my-account/delete',
    icon: Trash2,
    tone: 'destructive',
  });

  return [
    { label: 'Account', items: account },
    { label: 'Preferences', items: preferences },
    { label: 'Advanced', items: advanced },
  ];
});
</script>

<template>
  <SectionLayout
    section="My Account"
    section-href="/my-account/profile"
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
