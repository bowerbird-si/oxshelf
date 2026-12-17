<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { cn } from '@/lib/utils';

const props = defineProps<{
  /** Wrap in a bordered, rounded frame (standalone tables). */
  framed?: boolean;
  class?: HTMLAttributes['class'];
  wrapperClass?: HTMLAttributes['class'];
}>();
</script>

<template>
  <div
    data-slot="table-wrapper"
    :class="
      cn(
        'relative w-full overflow-x-auto overscroll-x-contain',
        props.framed && 'rounded-lg border bg-card',
        props.wrapperClass,
      )
    "
  >
    <table
      data-slot="table"
      :class="cn('w-full caption-bottom border-separate border-spacing-0 text-[0.8125rem]', props.class)"
    >
      <slot />
    </table>
  </div>
</template>
