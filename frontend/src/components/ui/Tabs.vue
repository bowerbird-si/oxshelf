<script setup lang="ts">
import { computed, type HTMLAttributes } from 'vue';
import { TabsRoot, useForwardPropsEmits, type TabsRootEmits, type TabsRootProps } from 'reka-ui';
import { cn } from '@/lib/utils';

const props = defineProps<TabsRootProps<string> & { class?: HTMLAttributes['class'] }>();
const emits = defineEmits<TabsRootEmits<string>>();

const delegated = computed(() => {
  const { class: _c, ...rest } = props;
  return rest;
});
const forwarded = useForwardPropsEmits(delegated, emits);
</script>

<template>
  <TabsRoot data-slot="tabs" v-bind="forwarded" :class="cn('flex flex-col gap-4', props.class)">
    <slot />
  </TabsRoot>
</template>
