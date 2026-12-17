<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { cn } from '@/lib/utils';

const props = defineProps<{
  class?: HTMLAttributes['class'];
  invalid?: boolean;
}>();

const model = defineModel<string | null>();
</script>

<template>
  <textarea
    v-model="model"
    :aria-invalid="props.invalid || undefined"
    data-slot="textarea"
    :class="
      cn(
        'flex field-sizing-content min-h-20 w-full rounded-md border border-input bg-card px-3 py-2 text-sm leading-relaxed text-foreground shadow-xs',
        'transition-[color,border-color,box-shadow] duration-150 placeholder:text-muted-foreground/70',
        'selection:bg-primary/25 dark:bg-input/20',
        'outline-none focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/30',
        'disabled:cursor-not-allowed disabled:opacity-50 read-only:bg-muted/60',
        'aria-invalid:border-destructive aria-invalid:ring-destructive/20',
        props.class,
      )
    "
  />
</template>
