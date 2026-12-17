<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { NodeViewWrapper, nodeViewProps } from '@tiptap/vue-3';
import { PenTool, Shapes, Trash2 } from 'lucide-vue-next';
import { Badge } from '@/components/ui';
import { safeUrl } from '@/editor-schema.js';
import { cn } from '@/lib/utils';

const props = defineProps(nodeViewProps);

const isDrawio = computed(() => props.node.attrs.kind === 'drawio');
const kindLabel = computed(() => (isDrawio.value ? 'Draw.io' : 'Excalidraw'));
const alt = computed(() => (typeof props.node.attrs.alt === 'string' ? props.node.attrs.alt : ''));
const src = computed(() => (typeof props.node.attrs.src === 'string' ? props.node.attrs.src : ''));
const preview = computed(() => safeUrl(src.value));
const hasScene = computed(() => props.node.attrs.scene != null || typeof props.node.attrs.rawScene === 'string');

const broken = ref(false);
const invalidUrl = ref(false);
watch(preview, () => (broken.value = false));

function setAlt(event: Event): void {
  props.updateAttributes({ alt: (event.target as HTMLInputElement).value || null });
}

function setSrc(event: Event): void {
  const value = (event.target as HTMLInputElement).value.trim();
  const safe = value ? safeUrl(value) : null;
  invalidUrl.value = Boolean(value) && !safe;
  if (!invalidUrl.value) props.updateAttributes({ src: safe });
}

const fieldClass =
  'h-8 w-full min-w-0 rounded-md border border-input bg-card px-2.5 text-[0.8125rem] text-foreground outline-none transition-[border-color,box-shadow] placeholder:text-muted-foreground/70 focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/30 dark:bg-input/20';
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
    data-ox-node="drawing"
  >
    <div class="flex items-center gap-2 border-b bg-muted/40 py-1.5 pr-1.5 pl-3 select-none" data-drag-handle>
      <component
        :is="isDrawio ? Shapes : PenTool"
        class="size-3.5 shrink-0 text-muted-foreground"
        aria-hidden="true"
      />
      <span class="min-w-0 truncate text-[0.8125rem] font-medium text-foreground">
        {{ alt || `${kindLabel} drawing` }}
      </span>
      <Badge variant="outline" size="sm">{{ kindLabel }}</Badge>
      <Badge v-if="hasScene" variant="info" size="sm">Scene saved</Badge>
      <button
        type="button"
        class="ml-auto inline-flex size-7 items-center justify-center rounded-md text-muted-foreground outline-none transition-colors hover:bg-destructive/10 hover:text-destructive focus-visible:ring-[3px] focus-visible:ring-ring/40"
        aria-label="Delete drawing"
        @click="props.deleteNode()"
      >
        <Trash2 class="size-3.5" aria-hidden="true" />
      </button>
    </div>

    <div class="flex min-h-36 items-center justify-center bg-grid px-4 py-5">
      <img
        v-if="preview && !broken"
        :src="preview"
        :alt="alt"
        loading="lazy"
        draggable="false"
        class="max-h-80 rounded-md! border bg-card"
        @error="broken = true"
      />
      <div v-else class="flex max-w-xs flex-col items-center gap-1.5 text-center text-xs text-muted-foreground">
        <component :is="isDrawio ? Shapes : PenTool" class="size-5" :stroke-width="1.75" aria-hidden="true" />
        <span v-if="preview">The preview image could not be loaded.</span>
        <span v-else>Add a preview image so readers see the drawing in the page.</span>
      </div>
    </div>

    <div class="grid gap-2 border-t px-3 py-2.5 sm:grid-cols-2">
      <input
        :value="alt"
        type="text"
        maxlength="512"
        placeholder="Label"
        aria-label="Drawing label"
        :class="fieldClass"
        @input="setAlt"
      />
      <input
        :value="src"
        type="url"
        inputmode="url"
        placeholder="Preview image URL"
        aria-label="Drawing preview image URL"
        :aria-invalid="invalidUrl || undefined"
        :class="cn(fieldClass, invalidUrl && 'border-destructive')"
        @change="setSrc"
      />
    </div>
  </NodeViewWrapper>
</template>
