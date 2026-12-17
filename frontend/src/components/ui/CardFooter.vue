<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { cn } from '@/lib/utils';

const props = defineProps<{ class?: HTMLAttributes['class'] }>();
</script>

<template>
  <div data-slot="card-footer" :class="cn('mt-auto flex items-center gap-2 rounded-b-lg border-t bg-muted/40 px-5 py-3', props.class)">
    <slot />
  </div>
</template>
