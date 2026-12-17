<script setup lang="ts">
import { computed, type HTMLAttributes } from 'vue';
import {
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogOverlay,
  AlertDialogPortal,
  AlertDialogRoot,
  AlertDialogTitle,
  AlertDialogTrigger,
} from 'reka-ui';
import { TriangleAlert } from 'lucide-vue-next';
import { cn } from '@/lib/utils';
import Button from './Button.vue';

/**
 * Confirmation modal.
 *
 *   <AlertDialog v-model:open="open" title="Delete page?" destructive @confirm="destroy" />
 *
 * `#trigger` renders an optional opener; the default slot adds body content
 * under the description. Set `:close-on-confirm="false"` with `loading` to
 * keep the dialog up while a request is in flight.
 */
const props = withDefaults(
  defineProps<{
    title: string;
    description?: string;
    confirmLabel?: string;
    cancelLabel?: string;
    destructive?: boolean;
    loading?: boolean;
    closeOnConfirm?: boolean;
    class?: HTMLAttributes['class'];
  }>(),
  {
    confirmLabel: 'Confirm',
    cancelLabel: 'Cancel',
    closeOnConfirm: true,
  },
);

const emit = defineEmits<{
  confirm: [];
  cancel: [];
}>();

const open = defineModel<boolean>('open', { default: false });

const confirmText = computed(() => props.confirmLabel);

function onConfirm(): void {
  emit('confirm');
  if (props.closeOnConfirm) open.value = false;
}

function onOpenChange(next: boolean): void {
  if (!next && props.loading) return;
  if (!next && open.value) emit('cancel');
  open.value = next;
}
</script>

<template>
  <AlertDialogRoot :open="open" @update:open="onOpenChange">
    <AlertDialogTrigger v-if="$slots.trigger" as-child>
      <slot name="trigger" />
    </AlertDialogTrigger>
    <AlertDialogPortal>
      <AlertDialogOverlay
        class="fixed inset-0 z-50 bg-scrim backdrop-blur-[2px] duration-200 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:animate-in data-[state=open]:fade-in-0"
      />
      <AlertDialogContent
        data-slot="alert-dialog-content"
        :class="
          cn(
            'fixed top-1/2 left-1/2 z-50 flex w-[calc(100%-2rem)] -translate-x-1/2 -translate-y-1/2 flex-col gap-4 rounded-xl bg-popover p-5 text-popover-foreground shadow-modal outline-none duration-200 sm:max-w-md',
            'data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-[0.97] data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-[0.97]',
            props.class,
          )
        "
      >
        <div class="flex gap-3.5">
          <div
            v-if="props.destructive"
            class="flex size-9 shrink-0 items-center justify-center rounded-full bg-destructive/10 text-destructive"
            aria-hidden="true"
          >
            <TriangleAlert class="size-[1.125rem]" />
          </div>
          <div class="flex min-w-0 flex-col gap-1.5">
            <AlertDialogTitle class="text-base font-semibold leading-snug tracking-[-0.012em] text-foreground">
              {{ props.title }}
            </AlertDialogTitle>
            <AlertDialogDescription
              :class="
                props.description || $slots.description
                  ? 'text-[0.8125rem] leading-relaxed text-muted-foreground'
                  : 'sr-only'
              "
            >
              <slot name="description">{{ props.description || props.title }}</slot>
            </AlertDialogDescription>
            <div v-if="$slots.default" class="pt-1 text-sm">
              <slot />
            </div>
          </div>
        </div>
        <div class="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          <AlertDialogCancel as-child>
            <Button variant="outline" :disabled="props.loading">{{ props.cancelLabel }}</Button>
          </AlertDialogCancel>
          <Button
            :variant="props.destructive ? 'destructive' : 'default'"
            :loading="props.loading"
            @click="onConfirm"
          >
            {{ confirmText }}
          </Button>
        </div>
      </AlertDialogContent>
    </AlertDialogPortal>
  </AlertDialogRoot>
</template>
