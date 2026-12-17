<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { Separator } from 'reka-ui';
import { cn } from '@/lib/utils';

const props = withDefaults(
  defineProps<{
    orientation?: 'horizontal' | 'vertical';
    decorative?: boolean;
    class?: HTMLAttributes['class'];
  }>(),
  { orientation: 'horizontal', decorative: true },
);
</script>

<template>
  <Separator
    :orientation="props.orientation"
    :decorative="props.decorative"
    data-slot="separator"
    :class="
      cn(
        'shrink-0 bg-border data-[orientation=horizontal]:h-px data-[orientation=horizontal]:w-full data-[orientation=vertical]:h-full data-[orientation=vertical]:w-px',
        props.class,
      )
    "
  />
</template>
