<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { NodeViewWrapper, nodeViewProps } from '@tiptap/vue-3';
import { Trash2, TriangleAlert, Workflow } from 'lucide-vue-next';
import { Badge } from '@/components/ui';
import { renderMermaidSvg } from '@/lib/mermaid';
import { cn } from '@/lib/utils';

const props = defineProps(nodeViewProps);

type View = 'edit' | 'split' | 'preview';
const VIEWS: { value: View; label: string }[] = [
  { value: 'edit', label: 'Edit' },
  { value: 'split', label: 'Split' },
  { value: 'preview', label: 'Preview' },
];

const code = computed(() => (typeof props.node.attrs.code === 'string' ? props.node.attrs.code : ''));
const view = ref<View>(code.value.trim() ? 'split' : 'edit');
const output = ref<HTMLElement | null>(null);
const error = ref(false);
const rendered = ref(false);

let generation = 0;
let timer: ReturnType<typeof setTimeout> | undefined;

function schedule(delay: number): void {
  clearTimeout(timer);
  const run = ++generation;
  timer = setTimeout(async () => {
    const source = code.value;
    if (!source.trim()) {
      output.value?.replaceChildren();
      rendered.value = false;
      error.value = false;
      return;
    }
    try {
      const svg = await renderMermaidSvg(source);
      if (run !== generation) return;
      output.value?.replaceChildren(svg);
      rendered.value = true;
      error.value = false;
    } catch {
      // Keep the last good render on screen while the source is mid-edit.
      if (run === generation) error.value = true;
    }
  }, delay);
}

function setCode(event: Event): void {
  props.updateAttributes({ code: (event.target as HTMLTextAreaElement).value });
}

watch(code, () => schedule(350));
onMounted(() => schedule(0));
onBeforeUnmount(() => {
  generation += 1;
  clearTimeout(timer);
});
</script>

<template>
  <NodeViewWrapper
    :class="
      cn(
        'my-[1.25em] overflow-hidden rounded-lg border bg-card transition-shadow',
        props.selected && 'ring-2 ring-ring/50',
      )
    "
    contenteditable="false"
    data-ox-node="mermaid"
  >
    <div class="flex items-center gap-2 border-b bg-muted/40 py-1.5 pr-1.5 pl-3 select-none" data-drag-handle>
      <Workflow class="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
      <Badge variant="outline" size="sm">Diagram</Badge>
      <span class="truncate text-xs text-muted-foreground max-sm:hidden">Mermaid</span>
      <div class="ml-auto flex items-center gap-1">
        <div role="radiogroup" aria-label="Diagram view" class="flex h-7 items-center gap-0.5 rounded-md bg-muted p-0.5">
          <button
            v-for="item in VIEWS"
            :key="item.value"
            type="button"
            role="radio"
            :aria-checked="view === item.value"
            :class="
              cn(
                'h-full rounded-[5px] px-2 text-xs font-medium text-muted-foreground outline-none transition-colors hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40',
                view === item.value && 'bg-card text-foreground shadow-xs dark:bg-accent',
              )
            "
            @click="view = item.value"
          >
            {{ item.label }}
          </button>
        </div>
        <button
          type="button"
          class="inline-flex size-7 items-center justify-center rounded-md text-muted-foreground outline-none transition-colors hover:bg-destructive/10 hover:text-destructive focus-visible:ring-[3px] focus-visible:ring-ring/40"
          aria-label="Delete diagram"
          @click="props.deleteNode()"
        >
          <Trash2 class="size-3.5" aria-hidden="true" />
        </button>
      </div>
    </div>

    <div :class="cn('grid', view === 'split' && 'md:grid-cols-2')">
      <textarea
        :value="code"
        :class="
          cn(
            'field-sizing-content max-h-96 min-h-32 w-full resize-none bg-transparent px-3.5 py-3 font-mono text-[0.8125rem] leading-[1.65] text-foreground outline-none placeholder:text-muted-foreground/70',
            view === 'preview' && 'hidden',
            view === 'split' && 'border-b md:border-r md:border-b-0',
          )
        "
        aria-label="Mermaid source"
        placeholder="flowchart LR&#10;  A[Start] --> B[Finish]"
        spellcheck="false"
        autocapitalize="off"
        autocomplete="off"
        @input="setCode"
      />
      <div :class="cn('relative flex min-h-32 flex-col', view === 'edit' && 'hidden')">
        <div
          ref="output"
          :class="
            cn(
              'ox-mermaid-output my-0! flex-1 items-center rounded-none! border-0! bg-transparent! transition-opacity',
              error && 'opacity-35',
              !rendered && 'hidden!',
            )
          "
        />
        <div
          v-if="!rendered && !error"
          class="flex flex-1 items-center justify-center px-4 py-6 text-xs text-muted-foreground"
        >
          {{ code.trim() ? 'Rendering diagram…' : 'The diagram appears here as you type.' }}
        </div>
        <div
          v-if="error"
          role="status"
          class="m-2 flex items-start gap-2 rounded-md border border-warning/30 bg-warning/8 px-2.5 py-2 text-xs text-foreground"
        >
          <TriangleAlert class="mt-px size-3.5 shrink-0 text-warning" aria-hidden="true" />
          <span>This diagram can’t be drawn yet. Check the Mermaid syntax.</span>
        </div>
      </div>
    </div>
  </NodeViewWrapper>
</template>
