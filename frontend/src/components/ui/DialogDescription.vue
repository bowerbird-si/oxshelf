<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { DialogDescription, type DialogDescriptionProps } from 'reka-ui';
import { cn } from '@/lib/utils';

const props = defineProps<DialogDescriptionProps & { class?: HTMLAttributes['class'] }>();
</script>

<template>
  <DialogDescription
    :as="props.as"
    :as-child="props.asChild"
    data-slot="dialog-description"
    :class="cn('text-[0.8125rem] leading-relaxed text-muted-foreground', props.class)"
  >
    <slot />
  </DialogDescription>
</template>
