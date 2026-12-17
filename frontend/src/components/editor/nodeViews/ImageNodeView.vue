<script setup lang="ts">
import { computed, inject, nextTick, ref, watch } from 'vue';
import { NodeViewWrapper, nodeViewProps } from '@tiptap/vue-3';
import { Captions, ImageOff, Replace, Trash2 } from 'lucide-vue-next';
import { Tooltip } from '@/components/ui';
import { OX_EDITOR_HOST } from '@/components/editor/editorKit';
import { safeUrl } from '@/editor-schema.js';
import { cn } from '@/lib/utils';

const props = defineProps(nodeViewProps);
const host = inject(OX_EDITOR_HOST, null);

const src = computed(() => safeUrl(props.node.attrs.src));
const alt = computed(() => (typeof props.node.attrs.alt === 'string' ? props.node.attrs.alt : ''));
const inline = computed(() => props.node.type.name === 'image');

const broken = ref(false);
watch(src, () => (broken.value = false));

const editingAlt = ref(false);
const altInput = ref<HTMLInputElement | null>(null);

function editAlt(): void {
  editingAlt.value = true;
  void nextTick(() => altInput.value?.focus());
}

function setAlt(event: Event): void {
  props.updateAttributes({ alt: (event.target as HTMLInputElement).value || null });
}

function change(): void {
  host?.pickImage((image) => {
    props.updateAttributes({ src: image.src, alt: alt.value || image.alt || null });
  });
}

const actionClass =
  'inline-flex size-7 items-center justify-center rounded-md text-background/80 outline-none transition-colors hover:bg-background/15 hover:text-background focus-visible:ring-[3px] focus-visible:ring-ring/60 dark:text-popover-foreground/80 dark:hover:bg-accent dark:hover:text-popover-foreground';
</script>

<template>
  <NodeViewWrapper
    :as="inline ? 'span' : 'div'"
    :class="cn('group/image relative', inline ? 'inline-block max-w-full align-bottom' : 'my-[1.5em]')"
    contenteditable="false"
    data-ox-node="image"
  >
    <span
      :class="
        cn(
          'relative block w-fit max-w-full overflow-hidden rounded-lg border bg-muted/30 transition-shadow',
          !inline && 'mx-auto',
          props.selected && 'ring-2 ring-ring/60',
        )
      "
      data-drag-handle
    >
      <img
        v-if="src && !broken"
        :src="src"
        :alt="alt"
        loading="lazy"
        draggable="false"
        class="block max-h-[70vh] rounded-none!"
        @error="broken = true"
      />
      <span
        v-else
        class="flex min-h-28 min-w-56 flex-col items-center justify-center gap-2 px-6 py-8 text-xs text-muted-foreground"
      >
        <ImageOff class="size-5" :stroke-width="1.75" aria-hidden="true" />
        {{ src ? 'This image could not be loaded' : 'No image selected' }}
      </span>

      <span
        class="absolute top-2 right-2 flex items-center gap-0.5 rounded-lg bg-foreground/90 p-0.5 opacity-0 shadow-overlay backdrop-blur-sm transition-opacity group-focus-within/image:opacity-100 group-hover/image:opacity-100 dark:bg-popover"
      >
        <Tooltip v-if="host" content="Change image" side="top">
          <button type="button" :class="actionClass" aria-label="Change image" @click="change">
            <Replace class="size-3.5" aria-hidden="true" />
          </button>
        </Tooltip>
        <Tooltip content="Edit alt text" side="top">
          <button type="button" :class="actionClass" aria-label="Edit alt text" @click="editAlt">
            <Captions class="size-3.5" aria-hidden="true" />
          </button>
        </Tooltip>
        <Tooltip content="Delete" side="top">
          <button type="button" :class="actionClass" aria-label="Delete image" @click="props.deleteNode()">
            <Trash2 class="size-3.5" aria-hidden="true" />
          </button>
        </Tooltip>
      </span>
    </span>

    <input
      v-if="!inline && (alt || editingAlt || props.selected)"
      ref="altInput"
      :value="alt"
      type="text"
      maxlength="512"
      placeholder="Describe this image for people who can’t see it"
      aria-label="Alt text"
      class="mx-auto mt-2 block w-full max-w-md bg-transparent text-center text-[0.8125rem] text-muted-foreground outline-none placeholder:text-muted-foreground/60 focus:text-foreground"
      @input="setAlt"
      @blur="editingAlt = false"
    />
  </NodeViewWrapper>
</template>
