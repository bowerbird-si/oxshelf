<script setup lang="ts">
import { computed, type HTMLAttributes } from 'vue';
import { cn, mountUrl } from '@/lib/utils';

const props = defineProps<{
  /** Custom workspace logo; falls back to the OxShelf mark. */
  logo?: string | null;
  name?: string;
  size?: 'sm' | 'default' | 'lg';
  class?: HTMLAttributes['class'];
}>();

const safeLogo = computed(() => {
  const value = (props.logo ?? '').trim();
  if (!value) return null;
  if (/^https?:\/\//i.test(value)) return value;
  if (value.startsWith('/') && !value.startsWith('//')) return mountUrl(value);
  return null;
});

const box = computed(() =>
  props.size === 'lg' ? 'size-10 rounded-[10px]' : props.size === 'sm' ? 'size-6 rounded-md' : 'size-7 rounded-[7px]',
);
</script>

<template>
  <img
    v-if="safeLogo"
    :src="safeLogo"
    :alt="props.name ? `${props.name} logo` : ''"
    :class="cn('shrink-0 object-contain', box, props.class)"
  />
  <span
    v-else
    aria-hidden="true"
    :class="
      cn(
        'inline-flex shrink-0 items-center justify-center bg-primary text-primary-foreground inset-shadow-[0_1px_0_0_rgb(255_255_255/0.2)]',
        box,
        props.class,
      )
    "
  >
    <!-- Three spines on a shelf. -->
    <svg viewBox="0 0 24 24" fill="none" class="size-[62%]">
      <rect x="4.25" y="4.5" width="3.5" height="13" rx="1" fill="currentColor" />
      <rect x="9.25" y="7" width="3.5" height="10.5" rx="1" fill="currentColor" fill-opacity="0.72" />
      <rect
        x="14.6"
        y="5.6"
        width="3.5"
        height="12.2"
        rx="1"
        transform="rotate(-14 16.35 11.7)"
        fill="currentColor"
        fill-opacity="0.88"
      />
      <rect x="3" y="19" width="18" height="1.6" rx="0.8" fill="currentColor" />
    </svg>
  </span>
</template>
