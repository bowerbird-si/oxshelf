<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { cn } from '@/lib/utils';
import { badgeVariants, type BadgeVariants } from './variants';

const props = defineProps<{
  variant?: NonNullable<BadgeVariants['variant']>;
  size?: NonNullable<BadgeVariants['size']>;
  /** Shows a small status dot in the badge's own colour. */
  dot?: boolean;
  class?: HTMLAttributes['class'];
}>();
</script>

<template>
  <span
    data-slot="badge"
    :class="cn(badgeVariants({ variant: props.variant, size: props.size }), props.class)"
  >
    <span v-if="props.dot" class="size-1.5 rounded-full bg-current opacity-80" aria-hidden="true" />
    <slot />
  </span>
</template>
