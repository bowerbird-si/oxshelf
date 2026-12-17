<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { CheckboxIndicator, CheckboxRoot } from 'reka-ui';
import { Check, Minus } from 'lucide-vue-next';
import { cn } from '@/lib/utils';

const props = defineProps<{
  id?: string;
  name?: string;
  value?: string;
  disabled?: boolean;
  required?: boolean;
  class?: HTMLAttributes['class'];
}>();

const model = defineModel<boolean | 'indeterminate'>({ default: false });
</script>

<template>
  <CheckboxRoot
    :id="props.id"
    v-model="model"
    :name="props.name"
    :value="props.value"
    :disabled="props.disabled"
    :required="props.required"
    data-slot="checkbox"
    :class="
      cn(
        'peer inline-flex size-4 shrink-0 items-center justify-center rounded-[5px] border border-input bg-card shadow-xs transition-[background-color,border-color,box-shadow] outline-none dark:bg-input/20',
        'focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/35 disabled:cursor-not-allowed disabled:opacity-50',
        'data-[state=checked]:border-primary data-[state=checked]:bg-primary data-[state=checked]:text-primary-foreground',
        'data-[state=indeterminate]:border-primary data-[state=indeterminate]:bg-primary data-[state=indeterminate]:text-primary-foreground',
        props.class,
      )
    "
  >
    <CheckboxIndicator class="flex items-center justify-center text-current">
      <Minus v-if="model === 'indeterminate'" class="size-3" :stroke-width="3" aria-hidden="true" />
      <Check v-else class="size-3" :stroke-width="3" aria-hidden="true" />
    </CheckboxIndicator>
  </CheckboxRoot>
</template>
