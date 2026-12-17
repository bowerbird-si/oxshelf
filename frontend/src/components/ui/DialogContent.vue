<script setup lang="ts">
import { computed, type HTMLAttributes } from 'vue';
import {
  DialogClose,
  DialogContent,
  DialogOverlay,
  DialogPortal,
  useForwardPropsEmits,
  type DialogContentEmits,
  type DialogContentProps,
} from 'reka-ui';
import { X } from 'lucide-vue-next';
import { cn } from '@/lib/utils';

defineOptions({ inheritAttrs: false });

const props = withDefaults(
  defineProps<
    DialogContentProps & {
      class?: HTMLAttributes['class'];
      overlayClass?: HTMLAttributes['class'];
      size?: 'sm' | 'default' | 'lg' | 'xl';
      /** Anchor near the top of the viewport (command palettes, search). */
      position?: 'center' | 'top';
      showClose?: boolean;
    }
  >(),
  { size: 'default', position: 'center', showClose: true },
);
const emits = defineEmits<DialogContentEmits>();

const delegated = computed(() => {
  const { class: _c, overlayClass: _o, size: _s, position: _p, showClose: _x, ...rest } = props;
  return rest;
});
const forwarded = useForwardPropsEmits(delegated, emits);

const sizes: Record<NonNullable<typeof props.size>, string> = {
  sm: 'sm:max-w-sm',
  default: 'sm:max-w-md',
  lg: 'sm:max-w-xl',
  xl: 'sm:max-w-3xl',
};
</script>

<template>
  <DialogPortal>
    <DialogOverlay
      data-slot="dialog-overlay"
      :class="
        cn(
          'fixed inset-0 z-50 bg-scrim backdrop-blur-[2px] duration-200 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:animate-in data-[state=open]:fade-in-0',
          props.overlayClass,
        )
      "
    />
    <DialogContent
      data-slot="dialog-content"
      v-bind="{ ...$attrs, ...forwarded }"
      :class="
        cn(
          'fixed left-1/2 z-50 flex max-h-[calc(100dvh-2rem)] w-[calc(100%-2rem)] -translate-x-1/2 flex-col gap-4 overflow-y-auto rounded-xl bg-popover p-5 text-popover-foreground shadow-modal outline-none duration-200',
          'data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-[0.97] data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-[0.97]',
          props.position === 'top'
            ? 'top-[12dvh] data-[state=open]:slide-in-from-top-2'
            : 'top-1/2 -translate-y-1/2',
          sizes[props.size],
          props.class,
        )
      "
    >
      <slot />
      <DialogClose
        v-if="props.showClose"
        class="absolute top-3.5 right-3.5 inline-flex size-7 items-center justify-center rounded-md text-muted-foreground transition-colors outline-none hover:bg-accent hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40"
      >
        <X class="size-4" aria-hidden="true" />
        <span class="sr-only">Close</span>
      </DialogClose>
    </DialogContent>
  </DialogPortal>
</template>
