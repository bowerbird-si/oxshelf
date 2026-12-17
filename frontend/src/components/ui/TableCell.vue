<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { cn } from '@/lib/utils';

const props = defineProps<{
  align?: 'left' | 'center' | 'right';
  /** Quieter text with tabular figures: dates, counts, metadata. */
  muted?: boolean;
  class?: HTMLAttributes['class'];
}>();
</script>

<template>
  <td
    data-slot="table-cell"
    :class="
      cn(
        'h-10 border-b px-3 py-2 align-middle first:pl-4 last:pr-4',
        props.align === 'right' && 'text-right',
        props.align === 'center' && 'text-center',
        props.muted && 'text-muted-foreground tabular-nums',
        props.class,
      )
    "
  >
    <slot />
  </td>
</template>
