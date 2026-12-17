<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { cn } from '@/lib/utils';

const props = defineProps<{ sticky?: boolean; class?: HTMLAttributes['class'] }>();
</script>

<template>
  <thead
    data-slot="table-header"
    :class="cn(props.sticky && 'sticky top-0 z-10 bg-background/90 backdrop-blur-sm', props.class)"
  >
    <slot />
  </thead>
</template>
