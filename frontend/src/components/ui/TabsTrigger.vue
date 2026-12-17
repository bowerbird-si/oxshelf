<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { TabsTrigger } from 'reka-ui';
import { cn } from '@/lib/utils';

const props = defineProps<{
  value: string;
  disabled?: boolean;
  class?: HTMLAttributes['class'];
}>();
</script>

<template>
  <TabsTrigger
    data-slot="tabs-trigger"
    :value="props.value"
    :disabled="props.disabled"
    :class="
      cn(
        'inline-flex shrink-0 items-center justify-center gap-1.5 text-[0.8125rem] font-medium whitespace-nowrap transition-[color,background-color,box-shadow] outline-none select-none',
        'hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40 disabled:pointer-events-none disabled:opacity-50 data-[state=active]:text-foreground',
        '[&_svg]:pointer-events-none [&_svg]:size-4 [&_svg]:shrink-0',
        'group-data-[variant=pill]/tabs-list:h-full group-data-[variant=pill]/tabs-list:rounded-md group-data-[variant=pill]/tabs-list:px-3',
        'group-data-[variant=pill]/tabs-list:data-[state=active]:bg-card group-data-[variant=pill]/tabs-list:data-[state=active]:shadow-xs dark:group-data-[variant=pill]/tabs-list:data-[state=active]:bg-accent',
        'group-data-[variant=line]/tabs-list:-mb-px group-data-[variant=line]/tabs-list:h-10 group-data-[variant=line]/tabs-list:rounded-t-sm group-data-[variant=line]/tabs-list:border-b-2 group-data-[variant=line]/tabs-list:border-transparent',
        'group-data-[variant=line]/tabs-list:data-[state=active]:border-primary',
        props.class,
      )
    "
  >
    <slot />
  </TabsTrigger>
</template>
