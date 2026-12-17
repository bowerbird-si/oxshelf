<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { DropdownMenuLabel } from 'reka-ui';
import { cn } from '@/lib/utils';

const props = defineProps<{ inset?: boolean; class?: HTMLAttributes['class'] }>();
</script>

<template>
  <DropdownMenuLabel
    data-slot="dropdown-menu-label"
    :class="
      cn(
        'px-2 pt-1.5 pb-1 text-[0.6875rem] font-medium tracking-wide text-muted-foreground uppercase',
        props.inset && 'pl-8',
        props.class,
      )
    "
  >
    <slot />
  </DropdownMenuLabel>
</template>
