<script setup lang="ts">
import { computed, type HTMLAttributes } from 'vue';
import { Link } from '@inertiajs/vue3';
import { DropdownMenuItem } from 'reka-ui';
import { cn, mountUrl } from '@/lib/utils';

const props = defineProps<{
  /** Navigates with an Inertia `<Link>`; the path is passed through `mountUrl`. */
  href?: string;
  /** With `href`: plain anchor in a new tab. */
  external?: boolean;
  variant?: 'default' | 'destructive';
  inset?: boolean;
  disabled?: boolean;
  textValue?: string;
  class?: HTMLAttributes['class'];
}>();

const emit = defineEmits<{ select: [event: Event] }>();

const classes = computed(() =>
  cn(
    'relative flex min-h-8 cursor-default items-center gap-2 rounded-md px-2 py-1.5 text-[0.8125rem] text-popover-foreground outline-none select-none',
    'data-[highlighted]:bg-accent data-[highlighted]:text-accent-foreground data-[disabled]:pointer-events-none data-[disabled]:opacity-50',
    'data-[variant=destructive]:text-destructive data-[variant=destructive]:data-[highlighted]:bg-destructive/10 data-[variant=destructive]:data-[highlighted]:text-destructive',
    '[&_svg]:pointer-events-none [&_svg]:size-4 [&_svg]:shrink-0 [&_svg]:text-muted-foreground data-[variant=destructive]:[&_svg]:text-destructive',
    props.inset && 'pl-8',
    props.class,
  ),
);
</script>

<template>
  <DropdownMenuItem
    data-slot="dropdown-menu-item"
    :data-variant="props.variant ?? 'default'"
    :disabled="props.disabled"
    :text-value="props.textValue"
    :as-child="props.href !== undefined"
    :class="classes"
    @select="emit('select', $event)"
  >
    <a
      v-if="props.href !== undefined && props.external"
      :href="mountUrl(props.href)"
      target="_blank"
      rel="noopener noreferrer"
    >
      <slot />
    </a>
    <Link v-else-if="props.href !== undefined" :href="mountUrl(props.href)">
      <slot />
    </Link>
    <slot v-else />
  </DropdownMenuItem>
</template>
