<script setup lang="ts">
import { useForm } from '@inertiajs/vue3';
import { Save } from 'lucide-vue-next';
import SettingsLayout from '@/layouts/SettingsLayout.vue';
import { Button, Card, CardContent, CardHeader, CardTitle, Switch } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle?: string;
  version?: string;
  settings?: Record<string, unknown>;
}>();

const s = props.settings ?? {};
const form = useForm({
  'setting-app-public': Boolean(s['app-public']),
  'setting-app-secure-images': Boolean(s['app-secure-images']),
  'setting-app-disable-comments': Boolean(s['app-disable-comments']),
});

function submit(): void {
  const payload = form.transform((d) => ({
    'setting-app-public': d['setting-app-public'] ? 'true' : 'false',
    'setting-app-secure-images': d['setting-app-secure-images'] ? 'true' : 'false',
    'setting-app-disable-comments': d['setting-app-disable-comments'] ? 'true' : 'false',
  }));
  payload.post(mountUrl('/settings/features'));
}
</script>

<template>
  <SettingsLayout
    active="features"
    :title="props.pageTitle || 'Features & Security'"
    description="Control public visibility, image protection, and workspace comments."
  >
    <form class="flex flex-col gap-6" @submit.prevent="submit">
      <Card>
        <CardHeader><CardTitle class="text-base">Access &amp; Security</CardTitle></CardHeader>
        <CardContent class="flex flex-col gap-5">
          <div class="flex items-start justify-between gap-4">
            <div>
              <div class="text-sm font-medium">Public workspace access</div>
              <p class="mt-0.5 text-xs text-muted-foreground">
                Allow unauthenticated visitors to view content permitted by the Public role.
              </p>
            </div>
            <Switch v-model="form['setting-app-public']" />
          </div>

          <div class="flex items-start justify-between gap-4 border-t pt-5">
            <div>
              <div class="text-sm font-medium">Restrict image access to page permissions</div>
              <p class="mt-0.5 text-xs text-muted-foreground">
                Require page view permission to load uploaded gallery images instead of serving them publicly.
              </p>
            </div>
            <Switch v-model="form['setting-app-secure-images']" />
          </div>

          <div class="flex items-start justify-between gap-4 border-t pt-5">
            <div>
              <div class="text-sm font-medium">Disable comments workspace-wide</div>
              <p class="mt-0.5 text-xs text-muted-foreground">
                Hide the discussion and comments UI across all pages.
              </p>
            </div>
            <Switch v-model="form['setting-app-disable-comments']" />
          </div>
        </CardContent>
      </Card>

      <div class="flex items-center justify-between">
        <span v-if="props.version" class="text-xs text-muted-foreground">OxShelf {{ props.version }}</span>
        <Button type="submit" :loading="form.processing">
          <Save class="size-4" aria-hidden="true" />
          Save settings
        </Button>
      </div>
    </form>
  </SettingsLayout>
</template>
