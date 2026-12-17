<script setup lang="ts">
import { computed, type HTMLAttributes } from 'vue';
import { AvatarFallback, AvatarImage, AvatarRoot } from 'reka-ui';
import { avatarHueClass, cn } from '@/lib/utils';
import { avatarVariants, type AvatarVariants } from './variants';

const props = withDefaults(
  defineProps<{
    src?: string | null;
    name?: string | null;
    /** Server-computed initials; derived from `name` when absent. */
    initials?: string | null;
    hue?: number | null;
    size?: NonNullable<AvatarVariants['size']>;
    class?: HTMLAttributes['class'];
  }>(),
  { size: 'default' },
);

/** Only same-origin paths, http(s), blob and raster data URLs are loaded; legacy placeholder images fall back to initials. */
const safeSrc = computed(() => {
  const value = (props.src ?? '').trim();
  if (!value) return null;
  if (/(?:^|\/)user_avatar\.png(?:[?#]|$)/i.test(value)) return null;
  if (value.startsWith('/') && !value.startsWith('//')) return value;
  if (/^https?:\/\//i.test(value)) return value;
  if (/^blob:/i.test(value)) return value;
  if (/^data:image\/(png|jpe?g|gif|webp|avif);/i.test(value)) return value;
  return null;
});

const label = computed(() => {
  const given = (props.initials ?? '').trim();
  if (given) return Array.from(given).slice(0, 2).join('').toUpperCase();
  const words = (props.name ?? '').trim().split(/\s+/).filter(Boolean);
  if (words.length === 0) return '?';
  const first = Array.from(words[0])[0] ?? '';
  const last = words.length > 1 ? (Array.from(words[words.length - 1])[0] ?? '') : '';
  return `${first}${last}`.toUpperCase();
});

const hueClass = computed(() => {
  if (typeof props.hue === 'number' && Number.isFinite(props.hue)) return avatarHueClass(props.hue);
  let hash = 0;
  for (const ch of props.name ?? '') hash = (hash * 31 + (ch.codePointAt(0) ?? 0)) | 0;
  return avatarHueClass(hash);
});
</script>

<template>
  <AvatarRoot
    data-slot="avatar"
    :class="cn(avatarVariants({ size: props.size }), 'ring-1 ring-foreground/8', props.class)"
  >
    <AvatarImage
      v-if="safeSrc"
      :src="safeSrc"
      :alt="props.name ?? ''"
      class="aspect-square size-full object-cover"
      referrerpolicy="no-referrer"
    />
    <AvatarFallback
      :delay-ms="safeSrc ? 400 : undefined"
      :class="cn('flex size-full items-center justify-center tracking-wide', hueClass)"
      :aria-label="props.name ?? undefined"
    >
      {{ label }}
    </AvatarFallback>
  </AvatarRoot>
</template>
