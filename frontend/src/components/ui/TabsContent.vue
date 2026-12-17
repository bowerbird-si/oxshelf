<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { TabsContent } from 'reka-ui';
import { cn } from '@/lib/utils';

const props = defineProps<{
  value: string;
  forceMount?: boolean;
  class?: HTMLAttributes['class'];
}>();
</script>

<template>
  <TabsContent
    data-slot="tabs-content"
    :value="props.value"
    :force-mount="props.forceMount || undefined"
    :class="cn('flex-1 rounded-md outline-none focus-visible:ring-[3px] focus-visible:ring-ring/40', props.class)"
  >
    <slot />
  </TabsContent>
</template>
