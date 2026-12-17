<script setup lang="ts">
import { computed, type Component, type HTMLAttributes } from 'vue';
import { Link } from '@inertiajs/vue3';
import { Primitive } from 'reka-ui';
import { LoaderCircle } from 'lucide-vue-next';
import { cn, mountUrl } from '@/lib/utils';
import { buttonVariants, type ButtonVariants } from './variants';

const props = withDefaults(
  defineProps<{
    variant?: NonNullable<ButtonVariants['variant']>;
    size?: NonNullable<ButtonVariants['size']>;
    /** Element or component to render. Ignored when `href` is set. */
    as?: string | Component;
    asChild?: boolean;
    /** Renders an Inertia `<Link>`; the path is passed through `mountUrl`. */
    href?: string;
    /** With `href`: render a plain anchor (new origin, download, full reload). */
    external?: boolean;
    type?: 'button' | 'submit' | 'reset';
    disabled?: boolean;
    loading?: boolean;
    class?: HTMLAttributes['class'];
  }>(),
  {
    variant: 'default',
    size: 'default',
    as: 'button',
    type: 'button',
  },
);

const inactive = computed(() => props.disabled || props.loading);
const isExternal = computed(
  () => props.external || (props.href !== undefined && /^(https?:)?\/\//i.test(props.href)),
);
const classes = computed(() =>
  cn(buttonVariants({ variant: props.variant, size: props.size }), props.class),
);
</script>

<template>
  <a
    v-if="href !== undefined && isExternal"
    :href="inactive ? undefined : mountUrl(href)"
    :aria-disabled="inactive || undefined"
    :class="classes"
    data-slot="button"
  >
    <LoaderCircle v-if="loading" class="animate-spin" aria-hidden="true" />
    <slot />
  </a>
  <Link
    v-else-if="href !== undefined"
    :href="mountUrl(href)"
    :aria-disabled="inactive || undefined"
    :tabindex="inactive ? -1 : undefined"
    :class="classes"
    data-slot="button"
  >
    <LoaderCircle v-if="loading" class="animate-spin" aria-hidden="true" />
    <slot />
  </Link>
  <Primitive
    v-else
    :as="as"
    :as-child="asChild"
    :type="as === 'button' && !asChild ? type : undefined"
    :disabled="as === 'button' && !asChild ? inactive : undefined"
    :aria-disabled="as !== 'button' && inactive ? true : undefined"
    :aria-busy="loading || undefined"
    :class="classes"
    data-slot="button"
  >
    <LoaderCircle v-if="loading" class="animate-spin" aria-hidden="true" />
    <slot />
  </Primitive>
</template>
