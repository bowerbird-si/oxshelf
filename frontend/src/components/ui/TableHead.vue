<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { cn } from '@/lib/utils';

const props = defineProps<{
  align?: 'left' | 'center' | 'right';
  class?: HTMLAttributes['class'];
}>();
</script>

<template>
  <th
    data-slot="table-head"
    scope="col"
    :class="
      cn(
        'h-9 border-b px-3 text-left align-middle text-xs font-medium whitespace-nowrap text-muted-foreground first:pl-4 last:pr-4',
        props.align === 'right' && 'text-right',
        props.align === 'center' && 'text-center',
        props.class,
      )
    "
  >
    <slot />
  </th>
</template>
