<script setup lang="ts">
import { computed, onBeforeUnmount, ref } from 'vue';
import { NodeViewContent, NodeViewWrapper, nodeViewProps } from '@tiptap/vue-3';
import { Check, ChevronDown, Copy } from 'lucide-vue-next';
import { CODE_LANGUAGES } from '@/components/editor/extensions';

const props = defineProps(nodeViewProps);

const language = computed(() =>
  typeof props.node.attrs.language === 'string' ? props.node.attrs.language : '',
);
/** A language the list does not know (imported content) stays selectable. */
const custom = computed(() =>
  language.value && !CODE_LANGUAGES.some((item) => item.value === language.value)
    ? language.value
    : null,
);
const label = computed(
  () => CODE_LANGUAGES.find((item) => item.value === language.value)?.label ?? (language.value || 'Plain text'),
);

function setLanguage(event: Event): void {
  const value = (event.target as HTMLSelectElement).value;
  props.updateAttributes({ language: value || null });
}

const copied = ref(false);
let copyTimer: ReturnType<typeof setTimeout> | undefined;

async function copy(): Promise<void> {
  try {
    await navigator.clipboard.writeText(props.node.textContent);
    copied.value = true;
    clearTimeout(copyTimer);
    copyTimer = setTimeout(() => (copied.value = false), 1600);
  } catch {
    copied.value = false;
  }
}

onBeforeUnmount(() => clearTimeout(copyTimer));
</script>

<template>
  <!-- Frame, border and surface come from `.ox-prose` (app.css), shared with the reader. -->
  <NodeViewWrapper data-ox-node="code-block">
    <div
      contenteditable="false"
      data-ox-code-tools
      class="flex h-9 items-center justify-between gap-2 border-b pr-1.5 pl-3.5 select-none"
    >
      <label
        class="relative inline-flex h-[1.375rem] items-center gap-1 rounded-md border bg-card pr-1 pl-1.5 text-[0.6875rem] leading-none font-medium tracking-wide text-muted-foreground transition-[color,border-color,box-shadow] focus-within:border-ring focus-within:text-foreground focus-within:ring-[3px] focus-within:ring-ring/30 hover:border-border-strong hover:text-foreground"
      >
        <span class="pointer-events-none">{{ label }}</span>
        <ChevronDown class="pointer-events-none size-3 opacity-70" aria-hidden="true" />
        <select
          class="absolute inset-0 size-full cursor-pointer appearance-none opacity-0"
          aria-label="Code language"
          :value="language"
          @change="setLanguage"
        >
          <option v-if="custom" :value="custom">{{ custom }}</option>
          <option v-for="item in CODE_LANGUAGES" :key="item.value" :value="item.value">
            {{ item.label }}
          </option>
        </select>
      </label>
      <button
        type="button"
        class="inline-flex h-6 items-center gap-1.5 rounded-md px-2 text-xs font-medium text-muted-foreground transition-colors outline-none hover:bg-card hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40"
        :aria-label="copied ? 'Copied' : 'Copy code'"
        @click="copy"
      >
        <Check v-if="copied" class="size-3.5 text-success" aria-hidden="true" />
        <Copy v-else class="size-3.5" aria-hidden="true" />
        {{ copied ? 'Copied' : 'Copy' }}
      </button>
    </div>
    <pre spellcheck="false"><NodeViewContent as="code" class="hljs" /></pre>
  </NodeViewWrapper>
</template>
