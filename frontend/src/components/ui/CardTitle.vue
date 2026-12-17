<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { cn } from '@/lib/utils';

const props = defineProps<{ class?: HTMLAttributes['class'] }>();
</script>

<template>
  <h3 data-slot="card-title" :class="cn('text-[0.9375rem] font-semibold leading-snug tracking-[-0.01em] text-foreground', props.class)">
    <slot />
  </h3>
</template>
