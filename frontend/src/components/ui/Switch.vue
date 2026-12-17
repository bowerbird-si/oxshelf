<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import { SwitchRoot, SwitchThumb } from 'reka-ui';
import { cn } from '@/lib/utils';

const props = defineProps<{
  id?: string;
  name?: string;
  value?: string;
  disabled?: boolean;
  required?: boolean;
  size?: 'sm' | 'default';
  class?: HTMLAttributes['class'];
}>();

const model = defineModel<boolean>({ default: false });
</script>

<template>
  <SwitchRoot
    :id="props.id"
    v-model="model"
    :name="props.name"
    :value="props.value"
    :disabled="props.disabled"
    :required="props.required"
    data-slot="switch"
    :data-size="props.size ?? 'default'"
    :class="
      cn(
        'peer group/switch inline-flex shrink-0 items-center rounded-full border border-transparent bg-input transition-colors outline-none',
        'h-5 w-9 data-[size=sm]:h-4 data-[size=sm]:w-7',
        'focus-visible:ring-[3px] focus-visible:ring-ring/40 disabled:cursor-not-allowed disabled:opacity-50',
        'data-[state=checked]:bg-primary dark:data-[state=unchecked]:bg-input',
        props.class,
      )
    "
  >
    <SwitchThumb
      data-slot="switch-thumb"
      class="pointer-events-none block size-4 rounded-full bg-white shadow-[0_1px_2px_rgb(0_0_0/0.25)] ring-0 transition-transform duration-200 ease-out-quint group-data-[size=sm]/switch:size-3 data-[state=checked]:translate-x-4 data-[state=unchecked]:translate-x-0.5 group-data-[size=sm]/switch:data-[state=checked]:translate-x-3.5"
    />
  </SwitchRoot>
</template>
