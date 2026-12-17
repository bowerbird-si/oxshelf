<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { DialogTitle, type DialogTitleProps } from 'reka-ui';
import { cn } from '@/lib/utils';

const props = defineProps<DialogTitleProps & { class?: HTMLAttributes['class'] }>();
</script>

<template>
  <DialogTitle
    :as="props.as"
    :as-child="props.asChild"
    data-slot="dialog-title"
    :class="cn('text-base font-semibold leading-snug tracking-[-0.012em] text-foreground', props.class)"
  >
    <slot />
  </DialogTitle>
</template>
