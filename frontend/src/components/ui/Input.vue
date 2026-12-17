<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { cn } from '@/lib/utils';

const props = defineProps<{
  class?: HTMLAttributes['class'];
  invalid?: boolean;
}>();

const model = defineModel<string | number | null>();
</script>

<template>
  <input
    v-model="model"
    :aria-invalid="props.invalid || undefined"
    data-slot="input"
    :class="
      cn(
        'flex h-9 w-full min-w-0 rounded-md border border-input bg-card px-3 py-1 text-sm text-foreground shadow-xs',
        'transition-[color,border-color,box-shadow] duration-150 placeholder:text-muted-foreground/70',
        'selection:bg-primary/25 dark:bg-input/20',
        'outline-none focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/30',
        'disabled:cursor-not-allowed disabled:opacity-50 read-only:bg-muted/60',
        'aria-invalid:border-destructive aria-invalid:ring-destructive/20',
        'file:mr-3 file:inline-flex file:h-7 file:border-0 file:bg-transparent file:text-sm file:font-medium file:text-foreground',
        props.class,
      )
    "
  />
</template>
