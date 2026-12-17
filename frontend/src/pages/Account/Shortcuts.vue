<script setup lang="ts">
import { reactive, ref } from 'vue';
import { router } from '@inertiajs/vue3';
import { Keyboard, Save } from 'lucide-vue-next';
import AccountLayout from '@/layouts/AccountLayout.vue';
import { Button, Card, CardContent, CardHeader, CardTitle, Input, Switch } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle?: string;
  enabled?: boolean;
  shortcuts?: Record<string, string>;
}>();

const isEnabled = ref(Boolean(props.enabled));
const bindings = reactive<Record<string, string>>({ ...(props.shortcuts ?? {}) });
const saving = ref(false);

function save(): void {
  saving.value = true;
  const payload: Record<string, string> = {
    enabled: isEnabled.value ? 'true' : 'false',
  };
  for (const [k, v] of Object.entries(bindings)) {
    payload[`shortcut[${k}]`] = v;
  }
  router.put(mountUrl('/my-account/shortcuts'), payload, {
    onFinish: () => {
      saving.value = false;
    },
  });
}
</script>

<template>
  <AccountLayout
    active="shortcuts"
    :title="props.pageTitle || 'Keyboard Shortcuts'"
    description="Configure keyboard navigation shortcuts across OxShelf."
  >
    <div class="flex flex-col gap-6">
      <Card>
        <CardHeader>
          <div class="flex items-center justify-between gap-4">
            <div class="flex items-center gap-2">
              <Keyboard class="size-4 text-muted-foreground" aria-hidden="true" />
              <CardTitle class="text-base">Enable custom UI shortcuts</CardTitle>
            </div>
            <Switch v-model="isEnabled" aria-label="Enable UI shortcuts" />
          </div>
        </CardHeader>
        <CardContent v-if="Object.keys(bindings).length > 0" class="divide-y">
          <div
            v-for="(_, key) in bindings"
            :key="key"
            class="flex items-center justify-between gap-4 py-2.5 text-sm"
          >
            <span class="font-medium capitalize text-foreground">{{ key.replace(/_/g, ' ') }}</span>
            <Input v-model="bindings[key]" class="h-8 w-32 font-mono text-xs" :disabled="!isEnabled" />
          </div>
        </CardContent>
      </Card>

      <div class="flex justify-end">
        <Button :loading="saving" @click="save">
          <Save class="size-4" aria-hidden="true" />
          Save shortcuts
        </Button>
      </div>
    </div>
  </AccountLayout>
</template>
