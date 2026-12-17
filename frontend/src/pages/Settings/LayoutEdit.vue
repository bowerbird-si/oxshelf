<script setup lang="ts">
import { Link } from '@inertiajs/vue3';
import { ArrowLeft, Layout } from 'lucide-vue-next';
import SettingsLayout from '@/layouts/SettingsLayout.vue';
import { Badge, Button, Card, CardContent, CardHeader, CardTitle } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle?: string;
  location?: string;
  location_name?: string;
  blocks?: Record<string, Array<{ id: string; name?: string; title?: string }>>;
}>();
</script>

<template>
  <SettingsLayout
    active="customization"
    :title="props.pageTitle || `Layout: ${props.location_name || props.location}`"
    description="Inspect layout block slots configured for this view."
  >
    <div class="flex flex-col gap-5">
      <div>
        <Button variant="ghost" size="sm" as-child>
          <Link :href="mountUrl('/my-account/interface')">
            <ArrowLeft class="size-3.5" aria-hidden="true" />
            Back to Interface
          </Link>
        </Button>
      </div>

      <div class="grid grid-cols-1 gap-4 md:grid-cols-3">
        <Card v-for="(slotBlocks, position) in props.blocks ?? {}" :key="position">
          <CardHeader class="pb-3">
            <CardTitle class="flex items-center gap-2 text-sm capitalize">
              <Layout class="size-4 text-muted-foreground" aria-hidden="true" />
              {{ position }}
            </CardTitle>
          </CardHeader>
          <CardContent class="flex flex-col gap-2 pt-0">
            <div
              v-for="blk in slotBlocks"
              :key="blk.id"
              class="flex items-center justify-between rounded-md border bg-muted/30 px-3 py-2 text-xs"
            >
              <span class="font-medium">{{ blk.name || blk.title || blk.id }}</span>
              <Badge variant="outline" size="sm" class="font-mono">block</Badge>
            </div>
            <p v-if="!slotBlocks.length" class="text-xs text-muted-foreground">No blocks assigned.</p>
          </CardContent>
        </Card>
      </div>
    </div>
  </SettingsLayout>
</template>
