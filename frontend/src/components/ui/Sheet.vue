<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import {
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogOverlay,
  DialogPortal,
  DialogRoot,
  DialogTitle,
  DialogTrigger,
} from 'reka-ui';
import { X } from 'lucide-vue-next';
import { cn } from '@/lib/utils';

/**
 * Slide-over drawer.
 *
 *   <Sheet v-model:open="open" side="left" title="Navigation" hide-header>…</Sheet>
 *
 * Slots: `trigger`, `header` (replaces the title row), default, `footer`.
 * A title is always rendered for assistive tech; `hide-header` only hides it
 * visually.
 */
const props = withDefaults(
  defineProps<{
    side?: 'left' | 'right';
    title: string;
    description?: string;
    hideHeader?: boolean;
    showClose?: boolean;
    class?: HTMLAttributes['class'];
    bodyClass?: HTMLAttributes['class'];
  }>(),
  { side: 'right', showClose: true },
);

const open = defineModel<boolean>('open', { default: false });
</script>

<template>
  <DialogRoot v-model:open="open">
    <DialogTrigger v-if="$slots.trigger" as-child>
      <slot name="trigger" />
    </DialogTrigger>
    <DialogPortal>
      <DialogOverlay
        class="fixed inset-0 z-50 bg-scrim duration-300 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:animate-in data-[state=open]:fade-in-0"
      />
      <DialogContent
        data-slot="sheet-content"
        :data-side="props.side"
        :class="
          cn(
            'fixed inset-y-0 z-50 flex w-[min(22rem,calc(100vw-3rem))] flex-col bg-background text-foreground shadow-modal outline-none ease-out-quint',
            'data-[state=closed]:animate-out data-[state=closed]:duration-200 data-[state=open]:animate-in data-[state=open]:duration-300',
            props.side === 'left'
              ? 'left-0 border-r data-[state=closed]:slide-out-to-left data-[state=open]:slide-in-from-left'
              : 'right-0 border-l data-[state=closed]:slide-out-to-right data-[state=open]:slide-in-from-right',
            props.class,
          )
        "
      >
        <div
          :class="
            props.hideHeader
              ? 'sr-only'
              : 'flex min-h-13 shrink-0 items-start justify-between gap-3 border-b px-4 py-3'
          "
        >
          <template v-if="$slots.header">
            <DialogTitle class="sr-only">{{ props.title }}</DialogTitle>
            <DialogDescription class="sr-only">{{ props.description || props.title }}</DialogDescription>
            <slot name="header" />
          </template>
          <div v-else class="flex min-w-0 flex-col gap-0.5">
            <DialogTitle class="truncate text-sm font-semibold leading-6 text-foreground">
              {{ props.title }}
            </DialogTitle>
            <DialogDescription
              :class="props.description ? 'text-[0.8125rem] text-muted-foreground' : 'sr-only'"
            >
              {{ props.description || props.title }}
            </DialogDescription>
          </div>
          <DialogClose
            v-if="props.showClose && !props.hideHeader"
            class="-mr-1 inline-flex size-7 shrink-0 items-center justify-center rounded-md text-muted-foreground transition-colors outline-none hover:bg-accent hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40"
          >
            <X class="size-4" aria-hidden="true" />
            <span class="sr-only">Close</span>
          </DialogClose>
        </div>
        <div :class="cn('min-h-0 flex-1 overflow-y-auto', props.bodyClass)">
          <slot />
        </div>
        <div v-if="$slots.footer" class="flex shrink-0 items-center justify-end gap-2 border-t px-4 py-3">
          <slot name="footer" />
        </div>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>
</template>
