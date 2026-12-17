<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { TabsList } from 'reka-ui';
import { cn } from '@/lib/utils';

const props = withDefaults(
  defineProps<{
    /** `pill`: segmented control. `line`: underlined tabs on a hairline. */
    variant?: 'pill' | 'line';
    loop?: boolean;
    class?: HTMLAttributes['class'];
  }>(),
  { variant: 'pill', loop: true },
);
</script>

<template>
  <TabsList
    data-slot="tabs-list"
    :data-variant="props.variant"
    :loop="props.loop"
    :class="
      cn(
        'group/tabs-list scrollbar-none inline-flex max-w-full items-center overflow-x-auto text-muted-foreground',
        props.variant === 'pill'
          ? 'h-9 w-fit gap-0.5 rounded-lg bg-muted p-[3px]'
          : 'w-full gap-5 border-b',
        props.class,
      )
    "
  >
    <slot />
  </TabsList>
</template>
