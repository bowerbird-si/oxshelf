<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { CollapsibleContent } from 'reka-ui';
import { cn } from '@/lib/utils';

const props = defineProps<{ forceMount?: boolean; class?: HTMLAttributes['class'] }>();
</script>

<template>
  <CollapsibleContent
    data-slot="collapsible-content"
    :force-mount="props.forceMount || undefined"
    :class="
      cn(
        'overflow-hidden data-[state=closed]:animate-collapsible-up data-[state=open]:animate-collapsible-down',
        props.class,
      )
    "
  >
    <slot />
  </CollapsibleContent>
</template>
