<script setup lang="ts">
import type { Component } from 'vue';
import { CircleAlert, CircleCheck, Info, TriangleAlert, X } from 'lucide-vue-next';
import { useToast, type ToastVariant } from '@/composables/useToast';

const { toasts, dismiss } = useToast();

const VARIANTS: Record<ToastVariant, { icon: Component; tone: string }> = {
  default: { icon: Info, tone: 'text-info' },
  success: { icon: CircleCheck, tone: 'text-success' },
  warning: { icon: TriangleAlert, tone: 'text-warning' },
  error: { icon: CircleAlert, tone: 'text-destructive' },
};
</script>

<template>
  <!-- Rows collapse with `grid-template-rows`, so the stack closes up smoothly
       when a toast leaves, with no inline styles involved. -->
  <TransitionGroup
    tag="ol"
    aria-label="Notifications"
    class="pointer-events-none fixed right-0 bottom-0 z-[80] flex w-full flex-col items-end p-4 pb-1 sm:max-w-[25.5rem] print:hidden"
    enter-active-class="transition-[grid-template-rows,opacity] duration-300 ease-out-quint"
    enter-from-class="grid-rows-[0fr] opacity-0"
    enter-to-class="grid-rows-[1fr] opacity-100"
    leave-active-class="transition-[grid-template-rows,opacity] duration-200 ease-in"
    leave-from-class="grid-rows-[1fr] opacity-100"
    leave-to-class="grid-rows-[0fr] opacity-0"
  >
    <li v-for="toast in toasts" :key="toast.id" class="grid w-full grid-rows-[1fr]">
      <div class="-mx-3 min-h-0 overflow-hidden px-3 pt-1 pb-3">
        <div
          :role="toast.variant === 'error' ? 'alert' : 'status'"
          :aria-live="toast.variant === 'error' ? 'assertive' : 'polite'"
          class="pointer-events-auto relative flex w-full animate-toast-in items-start gap-2.5 rounded-lg bg-popover py-3 pr-10 pl-3 text-popover-foreground shadow-[0_0_0_1px_var(--border),0_6px_14px_-6px_rgb(0_0_0/0.22)]"
        >
          <component
            :is="VARIANTS[toast.variant].icon"
            :class="['mt-px size-[1.125rem] shrink-0', VARIANTS[toast.variant].tone]"
            aria-hidden="true"
          />
          <div class="flex min-w-0 flex-col gap-0.5">
            <p class="text-[0.8125rem] leading-5 font-medium text-pretty text-foreground">{{ toast.title }}</p>
            <p v-if="toast.description" class="text-[0.8125rem] leading-5 text-pretty text-muted-foreground">
              {{ toast.description }}
            </p>
          </div>
          <button
            type="button"
            class="absolute top-2 right-2 inline-flex size-6 items-center justify-center rounded-md text-muted-foreground outline-none transition-colors hover:bg-accent hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40"
            aria-label="Dismiss notification"
            @click="dismiss(toast.id)"
          >
            <X class="size-3.5" aria-hidden="true" />
          </button>
        </div>
      </div>
    </li>
  </TransitionGroup>
</template>
