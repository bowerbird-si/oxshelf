<script setup lang="ts">
import { Link, router } from '@inertiajs/vue3';
import { ArrowLeft, RotateCcw } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import { Badge, Button, Card, CardContent } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle?: string;
  page: { id: number; name: string; url: string; html?: string };
  revision: {
    id: number;
    revision_number: number;
    name: string;
    summary?: string;
    created_at_relative?: string;
    created_by?: { name?: string } | null;
    html?: string;
  };
  diff?: string | null;
}>();

function restore(): void {
  router.put(mountUrl(`${props.page.url}/revisions/${props.revision.id}/restore`));
}
</script>

<template>
  <AppLayout :title="props.pageTitle || `Revision #${props.revision.revision_number}`">
    <template #actions>
      <Button variant="outline" size="sm" as-child>
        <Link :href="mountUrl(`${props.page.url}/revisions`)">
          <ArrowLeft class="size-3.5" aria-hidden="true" />
          All revisions
        </Link>
      </Button>
      <Button size="sm" @click="restore">
        <RotateCcw class="size-3.5" aria-hidden="true" />
        Restore this revision
      </Button>
    </template>

    <div class="mx-auto flex w-full max-w-4xl flex-col gap-6">
      <header class="flex flex-col gap-2 border-b pb-5">
        <div class="flex items-center gap-2">
          <Badge variant="secondary" class="font-mono">Revision #{{ props.revision.revision_number }}</Badge>
          <Badge v-if="props.diff" variant="info">Diff view</Badge>
        </div>
        <h1 class="text-2xl font-semibold tracking-[-0.025em]">{{ props.revision.name }}</h1>
        <p class="text-xs text-muted-foreground">
          <span v-if="props.revision.created_by?.name">{{ props.revision.created_by.name }} · </span>
          <span>{{ props.revision.created_at_relative }}</span>
          <span v-if="props.revision.summary"> — {{ props.revision.summary }}</span>
        </p>
      </header>

      <Card>
        <CardContent class="p-6 sm:p-8">
          <article
            v-if="props.diff"
            class="ox-prose max-w-none [&_del]:rounded [&_del]:bg-destructive/15 [&_del]:px-0.5 [&_del]:text-destructive [&_ins]:rounded [&_ins]:bg-success/15 [&_ins]:px-0.5 [&_ins]:text-success [&_ins]:no-underline"
            v-html="props.diff"
          />
          <article
            v-else
            class="ox-prose max-w-none"
            v-html="props.revision.html || props.page.html || ''"
          />
        </CardContent>
      </Card>
    </div>
  </AppLayout>
</template>
