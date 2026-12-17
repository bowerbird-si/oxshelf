<script setup lang="ts">
import type { Component, HTMLAttributes } from 'vue';
import { cn } from '@/lib/utils';

const props = withDefaults(
  defineProps<{
    icon?: Component;
    title: string;
    description?: string;
    /** `card`: dashed frame for empty regions. `plain`: sits on the page. */
    variant?: 'card' | 'plain';
    size?: 'sm' | 'default';
    class?: HTMLAttributes['class'];
  }>(),
  { variant: 'card', size: 'default' },
);
</script>

<template>
  <div
    data-slot="empty-state"
    :class="
      cn(
        'flex flex-col items-center justify-center text-center',
        props.size === 'sm' ? 'gap-2.5 px-4 py-8' : 'gap-3.5 px-6 py-14',
        props.variant === 'card' && 'rounded-lg border border-dashed border-border-strong/80 bg-muted/25',
        props.class,
      )
    "
  >
    <div
      v-if="props.icon || $slots.icon"
      :class="
        cn(
          'flex items-center justify-center rounded-lg border bg-card text-muted-foreground shadow-xs',
          props.size === 'sm' ? 'size-9 [&_svg]:size-4' : 'size-11 [&_svg]:size-5',
        )
      "
      aria-hidden="true"
    >
      <slot name="icon">
        <component :is="props.icon" :stroke-width="1.75" />
      </slot>
    </div>
    <div class="flex max-w-sm flex-col gap-1">
      <h3 class="text-sm font-semibold tracking-[-0.006em] text-foreground">{{ props.title }}</h3>
      <p
        v-if="props.description || $slots.description"
        class="text-[0.8125rem] leading-relaxed text-pretty text-muted-foreground"
      >
        <slot name="description">{{ props.description }}</slot>
      </p>
    </div>
    <div v-if="$slots.default" class="mt-1 flex flex-wrap items-center justify-center gap-2">
      <slot />
    </div>
  </div>
</template>
