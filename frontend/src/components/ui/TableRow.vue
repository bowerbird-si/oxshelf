<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { cn } from '@/lib/utils';

const props = defineProps<{
  selected?: boolean;
  /** Section row that groups the rows beneath it (e.g. a shelf heading). */
  group?: boolean;
  class?: HTMLAttributes['class'];
}>();
</script>

<template>
  <tr
    data-slot="table-row"
    :data-state="props.selected ? 'selected' : undefined"
    :data-group="props.group || undefined"
    :class="
      cn(
        'group/row transition-colors hover:bg-muted/50 data-[state=selected]:bg-primary/6',
        'data-[group]:bg-muted/40 data-[group]:hover:bg-muted/40',
        props.class,
      )
    "
  >
    <slot />
  </tr>
</template>
