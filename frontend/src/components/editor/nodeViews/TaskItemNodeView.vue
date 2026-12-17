<script setup lang="ts">
import { computed } from 'vue';
import { NodeViewContent, NodeViewWrapper, nodeViewProps } from '@tiptap/vue-3';

const props = defineProps(nodeViewProps);

const checked = computed(() => props.node.attrs.checked === true);

function toggle(event: Event): void {
  props.updateAttributes({ checked: (event.target as HTMLInputElement).checked });
}
</script>

<template>
  <!-- Layout lives in `.ox-prose` (app.css), shared with the reader. -->
  <NodeViewWrapper as="li" :data-checked="String(checked)">
    <input
      type="checkbox"
      contenteditable="false"
      aria-label="Task complete"
      :checked="checked"
      :disabled="!props.editor.isEditable"
      @change="toggle"
    />
    <NodeViewContent />
  </NodeViewWrapper>
</template>
