<script setup lang="ts">
import { ref } from 'vue';
import { Link, router } from '@inertiajs/vue3';
import { ImageOff, Link2, Mail, Trash2 } from 'lucide-vue-next';
import SettingsLayout from '@/layouts/SettingsLayout.vue';
import { Badge, Button, Card, CardContent, CardHeader, CardTitle, Checkbox } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle?: string;
  version?: string;
  recycle_stats?: { shelves?: number; books?: number; chapters?: number; pages?: number };
  cleanup_images_warning?: string | null;
}>();

const ignoreRevisions = ref(false);
const busy = ref<string | null>(null);

function runCleanup(confirm: boolean): void {
  busy.value = 'images';
  router.delete(mountUrl('/settings/maintenance/cleanup-images'), {
    data: {
      ignore_revisions: ignoreRevisions.value ? 'true' : 'false',
      ...(confirm ? { confirm: 'true' } : {}),
    },
    onFinish: () => {
      busy.value = null;
    },
  });
}

function sendTestEmail(): void {
  busy.value = 'email';
  router.post(
    mountUrl('/settings/maintenance/send-test-email'),
    {},
    {
      onFinish: () => {
        busy.value = null;
      },
    },
  );
}

function regenerateRefs(): void {
  busy.value = 'refs';
  router.post(
    mountUrl('/settings/maintenance/regenerate-references'),
    {},
    {
      onFinish: () => {
        busy.value = null;
      },
    },
  );
}
</script>

<template>
  <SettingsLayout
    active="maintenance"
    :title="props.pageTitle || 'Maintenance'"
    description="Run cleanup tasks, rebuild cross-page references, and test outbound email."
  >
    <div class="flex flex-col gap-5">
      <Card>
        <CardHeader class="flex flex-row items-center justify-between">
          <CardTitle class="flex items-center gap-2 text-base">
            <Trash2 class="size-4 text-muted-foreground" aria-hidden="true" />
            Recycle Bin
          </CardTitle>
          <Button variant="outline" size="sm" as-child>
            <Link :href="mountUrl('/settings/recycle-bin')">Open Recycle Bin</Link>
          </Button>
        </CardHeader>
        <CardContent class="flex flex-wrap gap-2">
          <Badge variant="secondary">{{ props.recycle_stats?.shelves ?? 0 }} shelves</Badge>
          <Badge variant="secondary">{{ props.recycle_stats?.books ?? 0 }} books</Badge>
          <Badge variant="secondary">{{ props.recycle_stats?.chapters ?? 0 }} chapters</Badge>
          <Badge variant="secondary">{{ props.recycle_stats?.pages ?? 0 }} pages</Badge>
        </CardContent>
      </Card>

      <Card id="image-cleanup">
        <CardHeader>
          <CardTitle class="flex items-center gap-2 text-base">
            <ImageOff class="size-4 text-muted-foreground" aria-hidden="true" />
            Clean up unused images
          </CardTitle>
        </CardHeader>
        <CardContent class="flex flex-col gap-4">
          <div
            v-if="props.cleanup_images_warning"
            role="status"
            class="rounded-md border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-sm text-amber-800 dark:text-amber-300"
          >
            {{ props.cleanup_images_warning }}
          </div>
          <p class="text-sm text-muted-foreground">
            Scan uploaded gallery images that are no longer referenced by any page.
          </p>
          <label class="inline-flex items-center gap-2 text-sm">
            <Checkbox v-model="ignoreRevisions" />
            Ignore images only referenced in old page revisions
          </label>
          <div class="flex flex-wrap gap-2">
            <Button variant="outline" size="sm" :loading="busy === 'images'" @click="runCleanup(false)">
              Dry-run scan
            </Button>
            <Button variant="destructive" size="sm" :loading="busy === 'images'" @click="runCleanup(true)">
              Delete unused images
            </Button>
          </div>
        </CardContent>
      </Card>

      <Card id="regenerate-references">
        <CardHeader>
          <CardTitle class="flex items-center gap-2 text-base">
            <Link2 class="size-4 text-muted-foreground" aria-hidden="true" />
            Regenerate page references
          </CardTitle>
        </CardHeader>
        <CardContent class="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
          <p class="text-sm text-muted-foreground">
            Rebuild the backlink &amp; cross-reference index across all pages.
          </p>
          <Button variant="outline" size="sm" :loading="busy === 'refs'" @click="regenerateRefs">
            Regenerate references
          </Button>
        </CardContent>
      </Card>

      <Card id="send-test-email">
        <CardHeader>
          <CardTitle class="flex items-center gap-2 text-base">
            <Mail class="size-4 text-muted-foreground" aria-hidden="true" />
            Send test email
          </CardTitle>
        </CardHeader>
        <CardContent class="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
          <p class="text-sm text-muted-foreground">
            Send a diagnostic email to your account address using the configured mail transport.
          </p>
          <Button variant="outline" size="sm" :loading="busy === 'email'" @click="sendTestEmail">
            Send test email
          </Button>
        </CardContent>
      </Card>
    </div>
  </SettingsLayout>
</template>
