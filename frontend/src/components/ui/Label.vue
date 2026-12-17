<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { Label, type LabelProps } from 'reka-ui';
import { cn } from '@/lib/utils';

const props = defineProps<LabelProps & { class?: HTMLAttributes['class']; required?: boolean }>();
</script>

<template>
  <Label
    :for="props.for"
    :as="props.as"
    :as-child="props.asChild"
    data-slot="label"
    :class="
      cn(
        'flex items-center gap-1.5 text-[0.8125rem] font-medium leading-none text-foreground select-none',
        'peer-disabled:cursor-not-allowed peer-disabled:opacity-60 group-data-[disabled=true]:opacity-60',
        props.class,
      )
    "
  >
    <slot />
    <span v-if="props.required" class="text-destructive" aria-hidden="true">*</span>
  </Label>
</template>
