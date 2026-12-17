<script setup lang="ts">
import type { HTMLAttributes } from 'vue';
import {
  SelectContent,
  SelectGroup,
  SelectIcon,
  SelectItem,
  SelectItemIndicator,
  SelectItemText,
  SelectLabel,
  SelectPortal,
  SelectRoot,
  SelectTrigger,
  SelectValue,
  SelectViewport,
} from 'reka-ui';
import { Check, ChevronsUpDown } from 'lucide-vue-next';
import { cn } from '@/lib/utils';
import { cspNonce } from './variants';

export interface SelectOption {
  /** Must not be an empty string (a Reka constraint); use `placeholder` for "none". */
  value: string | number;
  label: string;
  description?: string;
  disabled?: boolean;
}

export interface SelectOptionGroup {
  label: string;
  options: SelectOption[];
}

/**
 * One-piece select:
 *
 *   <Select v-model="view" :options="[{ value: 'grid', label: 'Grid' }, …]" placeholder="View" />
 *
 * `groups` renders labelled sections instead of a flat list.
 */
const props = withDefaults(
  defineProps<{
    options?: SelectOption[];
    groups?: SelectOptionGroup[];
    placeholder?: string;
    id?: string;
    name?: string;
    disabled?: boolean;
    required?: boolean;
    invalid?: boolean;
    size?: 'sm' | 'default';
    align?: 'start' | 'center' | 'end';
    class?: HTMLAttributes['class'];
    contentClass?: HTMLAttributes['class'];
  }>(),
  { options: () => [], size: 'default', align: 'start' },
);

const model = defineModel<string | number | null>({ default: null });
const nonce = cspNonce();

const itemClass =
  'relative flex min-h-8 w-full cursor-default items-center gap-2 rounded-md py-1.5 pr-8 pl-2 text-[0.8125rem] outline-none select-none data-[disabled]:pointer-events-none data-[disabled]:opacity-50 data-[highlighted]:bg-accent data-[highlighted]:text-accent-foreground';
</script>

<template>
  <SelectRoot
    v-model="model"
    :name="props.name"
    :disabled="props.disabled"
    :required="props.required"
  >
    <SelectTrigger
      :id="props.id"
      data-slot="select-trigger"
      :data-size="props.size"
      :aria-invalid="props.invalid || undefined"
      :class="
        cn(
          'flex w-full min-w-0 items-center justify-between gap-2 rounded-md border border-input bg-card px-3 text-sm whitespace-nowrap text-foreground shadow-xs transition-[color,border-color,box-shadow] outline-none dark:bg-input/20',
          'h-9 data-[size=sm]:h-8 data-[size=sm]:px-2.5 data-[size=sm]:text-[0.8125rem]',
          'focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/30 disabled:cursor-not-allowed disabled:opacity-50',
          'data-[placeholder]:text-muted-foreground/80 aria-invalid:border-destructive aria-invalid:ring-destructive/20',
          '[&>span]:truncate',
          props.class,
        )
      "
    >
      <SelectValue :placeholder="props.placeholder" />
      <SelectIcon as-child>
        <ChevronsUpDown class="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
      </SelectIcon>
    </SelectTrigger>
    <SelectPortal>
      <SelectContent
        data-slot="select-content"
        position="popper"
        :align="props.align"
        :side-offset="6"
        :collision-padding="8"
        :class="
          cn(
            'relative z-50 max-h-(--reka-select-content-available-height) min-w-(--reka-select-trigger-width) origin-(--reka-select-content-transform-origin) overflow-hidden rounded-lg bg-popover text-popover-foreground shadow-overlay',
            'data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-95 data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-95',
            'data-[side=bottom]:slide-in-from-top-1 data-[side=top]:slide-in-from-bottom-1',
            props.contentClass,
          )
        "
      >
        <SelectViewport :nonce="nonce" class="max-h-72 overflow-y-auto p-1">
          <template v-if="props.groups?.length">
            <SelectGroup v-for="group in props.groups" :key="group.label">
              <SelectLabel
                class="px-2 pt-1.5 pb-1 text-[0.6875rem] font-medium tracking-wide text-muted-foreground uppercase"
              >
                {{ group.label }}
              </SelectLabel>
              <SelectItem
                v-for="option in group.options"
                :key="option.value"
                :value="option.value"
                :disabled="option.disabled"
                :class="itemClass"
              >
                <span class="flex min-w-0 flex-col">
                  <SelectItemText>{{ option.label }}</SelectItemText>
                  <span v-if="option.description" class="text-xs text-muted-foreground">
                    {{ option.description }}
                  </span>
                </span>
                <SelectItemIndicator class="absolute right-2 flex size-4 items-center justify-center">
                  <Check class="size-3.5 text-primary" aria-hidden="true" />
                </SelectItemIndicator>
              </SelectItem>
            </SelectGroup>
          </template>
          <template v-else>
            <SelectItem
              v-for="option in props.options"
              :key="option.value"
              :value="option.value"
              :disabled="option.disabled"
              :class="itemClass"
            >
              <span class="flex min-w-0 flex-col">
                <SelectItemText>{{ option.label }}</SelectItemText>
                <span v-if="option.description" class="text-xs text-muted-foreground">
                  {{ option.description }}
                </span>
              </span>
              <SelectItemIndicator class="absolute right-2 flex size-4 items-center justify-center">
                <Check class="size-3.5 text-primary" aria-hidden="true" />
              </SelectItemIndicator>
            </SelectItem>
          </template>
        </SelectViewport>
      </SelectContent>
    </SelectPortal>
  </SelectRoot>
</template>
