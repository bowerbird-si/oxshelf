<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { TooltipContent, TooltipPortal, TooltipRoot, TooltipTrigger } from 'reka-ui';
import { cn } from '@/lib/utils';

/**
 * One-piece tooltip. The default slot is the trigger (a single element):
 *
 *   <Tooltip content="Toggle sidebar" :keys="['⌘', '\\']"><Button …/></Tooltip>
 *
 * Needs a `<TooltipProvider>` ancestor (the layouts provide one).
 */
const props = withDefaults(
  defineProps<{
    content?: string;
    /** Shortcut hint rendered after the label. */
    keys?: string[];
    side?: 'top' | 'right' | 'bottom' | 'left';
    align?: 'start' | 'center' | 'end';
    sideOffset?: number;
    delayDuration?: number;
    disabled?: boolean;
    class?: HTMLAttributes['class'];
  }>(),
  { side: 'bottom', align: 'center', sideOffset: 6 },
);
</script>

<template>
  <TooltipRoot :delay-duration="props.delayDuration" :disabled="props.disabled">
    <TooltipTrigger as-child>
      <slot />
    </TooltipTrigger>
    <TooltipPortal>
      <TooltipContent
        data-slot="tooltip-content"
        :side="props.side"
        :align="props.align"
        :side-offset="props.sideOffset"
        :collision-padding="8"
        :class="
          cn(
            'z-50 flex w-fit max-w-64 origin-(--reka-tooltip-content-transform-origin) items-center gap-2 rounded-md bg-foreground px-2 py-1 text-xs font-medium text-balance text-background shadow-overlay select-none',
            'animate-in fade-in-0 zoom-in-95 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-95',
            props.class,
          )
        "
      >
        <slot name="content">{{ props.content }}</slot>
        <span v-if="props.keys?.length" class="flex items-center gap-0.5" aria-hidden="true">
          <kbd
            v-for="key in props.keys"
            :key="key"
            class="inline-flex h-4 min-w-4 items-center justify-center rounded-[4px] bg-background/18 px-1 font-sans text-[0.625rem] leading-none"
          >
            {{ key }}
          </kbd>
        </span>
      </TooltipContent>
    </TooltipPortal>
  </TooltipRoot>
</template>
