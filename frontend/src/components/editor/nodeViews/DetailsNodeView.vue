<script setup lang="ts">
import { computed, ref, useId } from 'vue';
import { NodeViewContent, NodeViewWrapper, nodeViewProps } from '@tiptap/vue-3';
import { ChevronRight } from 'lucide-vue-next';
import { Switch } from '@/components/ui';
import { cn } from '@/lib/utils';

const props = defineProps(nodeViewProps);

const summary = computed(() => (typeof props.node.attrs.summary === 'string' ? props.node.attrs.summary : ''));
const openByDefault = computed(() => props.node.attrs.open === true);

/** Editing state only: authors always start with the body in view. */
const expanded = ref(true);
const switchId = useId();

function setSummary(event: Event): void {
  props.updateAttributes({ summary: (event.target as HTMLInputElement).value });
}

function setOpen(value: boolean): void {
  props.updateAttributes({ open: value });
}
</script>

<template>
  <NodeViewWrapper class="my-[1.25em] rounded-lg border bg-card" data-ox-node="details">
    <div contenteditable="false" class="flex items-center gap-1.5 py-1.5 pr-3 pl-1.5 select-none">
      <button
        type="button"
        class="inline-flex size-7 shrink-0 items-center justify-center rounded-md text-muted-foreground outline-none transition-colors hover:bg-accent hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40"
        :aria-expanded="expanded"
        :aria-label="expanded ? 'Collapse section' : 'Expand section'"
        @click="expanded = !expanded"
      >
        <ChevronRight
          :class="cn('size-4 transition-transform duration-150', expanded && 'rotate-90')"
          aria-hidden="true"
        />
      </button>
      <input
        :value="summary"
        type="text"
        maxlength="512"
        placeholder="Summary"
        aria-label="Details summary"
        class="min-w-0 flex-1 bg-transparent py-1 text-[0.9375em] font-medium text-foreground outline-none placeholder:font-normal placeholder:text-muted-foreground/70"
        @input="setSummary"
      />
      <label
        :for="switchId"
        class="flex shrink-0 items-center gap-2 text-xs whitespace-nowrap text-muted-foreground"
      >
        <span class="max-sm:sr-only">Open by default</span>
        <Switch :id="switchId" size="sm" :model-value="openByDefault" @update:model-value="setOpen" />
      </label>
    </div>
    <div :class="cn('border-t px-4 py-3', !expanded && 'hidden')">
      <NodeViewContent class="[&>:first-child]:mt-0! [&>:last-child]:mb-0!" />
    </div>
  </NodeViewWrapper>
</template>
