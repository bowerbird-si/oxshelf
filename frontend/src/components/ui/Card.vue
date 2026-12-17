<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { cn } from '@/lib/utils';

const props = defineProps<{ class?: HTMLAttributes['class'] }>();
</script>

<template>
  <div data-slot="card" :class="cn('flex flex-col rounded-lg border bg-card text-card-foreground', props.class)">
    <slot />
  </div>
</template>
