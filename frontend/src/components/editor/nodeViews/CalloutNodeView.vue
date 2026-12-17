<script setup lang="ts">
import { computed, type Component } from 'vue';
import { NodeViewContent, NodeViewWrapper, nodeViewProps } from '@tiptap/vue-3';
import { CircleCheck, Info, OctagonAlert, TriangleAlert } from 'lucide-vue-next';
import { cn } from '@/lib/utils';

const props = defineProps(nodeViewProps);

type Kind = 'info' | 'success' | 'warning' | 'danger';

const KINDS: Record<Kind, { label: string; icon: Component; frame: string; bar: string; tone: string; dot: string }> = {
  info: {
    label: 'Info',
    icon: Info,
    frame: 'border-info/25 bg-info/6',
    bar: 'bg-info',
    tone: 'text-info',
    dot: 'bg-info',
  },
  success: {
    label: 'Success',
    icon: CircleCheck,
    frame: 'border-success/25 bg-success/6',
    bar: 'bg-success',
    tone: 'text-success',
    dot: 'bg-success',
  },
  warning: {
    label: 'Warning',
    icon: TriangleAlert,
    frame: 'border-warning/30 bg-warning/8',
    bar: 'bg-warning',
    tone: 'text-warning',
    dot: 'bg-warning',
  },
  danger: {
    label: 'Danger',
    icon: OctagonAlert,
    frame: 'border-destructive/25 bg-destructive/6',
    bar: 'bg-destructive',
    tone: 'text-destructive',
    dot: 'bg-destructive',
  },
};
const ORDER: Kind[] = ['info', 'success', 'warning', 'danger'];

const kind = computed<Kind>(() => {
  const value = props.node.attrs.kind;
  return value === 'success' || value === 'warning' || value === 'danger' ? value : 'info';
});
const current = computed(() => KINDS[kind.value]);

function setKind(next: Kind): void {
  if (next !== kind.value) props.updateAttributes({ kind: next });
}
</script>

<template>
  <NodeViewWrapper
    :class="
      cn(
        'group/callout relative my-[1.25em] flex gap-3 overflow-visible rounded-lg border py-3 pr-4 pl-4 text-[0.9375em] leading-[1.6]',
        current.frame,
      )
    "
    data-ox-node="callout"
    :data-kind="kind"
  >
    <span
      contenteditable="false"
      :class="cn('absolute inset-y-[-1px] left-[-1px] w-[3px] rounded-l-lg', current.bar)"
      aria-hidden="true"
    />
    <span contenteditable="false" :class="cn('mt-[0.2em] flex shrink-0 select-none', current.tone)">
      <component :is="current.icon" class="size-[1.15em]" :stroke-width="2" aria-hidden="true" />
    </span>
    <NodeViewContent class="min-w-0 flex-1 [&>:first-child]:mt-0! [&>:last-child]:mb-0!" />

    <div
      contenteditable="false"
      role="radiogroup"
      aria-label="Callout kind"
      class="absolute -top-3 right-3 flex items-center gap-0.5 rounded-full border bg-popover p-0.5 opacity-0 shadow-overlay transition-opacity select-none group-focus-within/callout:opacity-100 group-hover/callout:opacity-100"
    >
      <button
        v-for="item in ORDER"
        :key="item"
        type="button"
        role="radio"
        :aria-checked="item === kind"
        :class="
          cn(
            'inline-flex h-5 items-center gap-1 rounded-full px-1.5 text-[0.6875rem] font-medium text-muted-foreground outline-none transition-colors hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40',
            item === kind && 'bg-accent text-foreground',
          )
        "
        @click="setKind(item)"
      >
        <span :class="cn('size-1.5 rounded-full', KINDS[item].dot)" aria-hidden="true" />
        {{ KINDS[item].label }}
      </button>
    </div>
  </NodeViewWrapper>
</template>
