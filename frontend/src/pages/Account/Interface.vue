<script setup lang="ts">
import { Link } from '@inertiajs/vue3';
import { Moon, SlidersHorizontal, Sun } from 'lucide-vue-next';
import AccountLayout from '@/layouts/AccountLayout.vue';
import { Button, Card, CardContent, CardHeader, CardTitle, Switch } from '@/components/ui';
import { useTheme } from '@/composables/useTheme';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle?: string;
  named_locations?: Record<string, string>;
}>();

const { isDark, toggleTheme } = useTheme();
</script>

<template>
  <AccountLayout
    active="interface"
    :title="props.pageTitle || 'Interface Preferences'"
    description="Customize theme appearance and workspace defaults."
  >
    <div class="flex flex-col gap-6">
      <Card>
        <CardHeader><CardTitle class="text-base">Appearance</CardTitle></CardHeader>
        <CardContent>
          <div class="flex items-center justify-between gap-4">
            <div class="flex items-center gap-3">
              <div class="flex size-9 items-center justify-center rounded-md bg-muted text-foreground">
                <Moon v-if="isDark" class="size-4" aria-hidden="true" />
                <Sun v-else class="size-4" aria-hidden="true" />
              </div>
              <div>
                <div class="text-sm font-medium">Dark mode</div>
                <p class="text-xs text-muted-foreground">
                  Switch between the warm light palette and obsidian dark theme.
                </p>
              </div>
            </div>
            <Switch :model-value="isDark" aria-label="Toggle dark mode" @update:model-value="() => toggleTheme()" />
          </div>
        </CardContent>
      </Card>

      <Card v-if="props.named_locations && Object.keys(props.named_locations).length > 0">
        <CardHeader>
          <CardTitle class="flex items-center gap-2 text-base">
            <SlidersHorizontal class="size-4 text-muted-foreground" aria-hidden="true" />
            Custom view layouts
          </CardTitle>
        </CardHeader>
        <CardContent class="divide-y p-0">
          <div
            v-for="(label, key) in props.named_locations"
            :key="key"
            class="flex items-center justify-between px-6 py-3 text-sm"
          >
            <span>{{ label }}</span>
            <Button variant="outline" size="xs" as-child>
              <Link :href="mountUrl(`/layouts/${key}`)">Customize</Link>
            </Button>
          </div>
        </CardContent>
      </Card>
    </div>
  </AccountLayout>
</template>
