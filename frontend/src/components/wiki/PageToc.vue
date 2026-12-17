<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { useEventListener } from '@vueuse/core';
import { cn } from '@/lib/utils';
import type { HeadingItem } from './types';

/**
 * "On this page": the outline of the article with the section in view marked.
 */
const props = withDefaults(
  defineProps<{
    headings: HeadingItem[];
    /** Unique prefix for the ids of the outline's own elements. */
    idPrefix?: string;
    /** Space the sticky top bar takes, in pixels. */
    offset?: number;
    label?: string;
  }>(),
  { idPrefix: 'ox-toc-', offset: 88, label: 'On this page' },
);

const emit = defineEmits<{ navigate: [id: string] }>();

const active = ref('');
const list = ref<HTMLElement | null>(null);
let frame = 0;
/** While a click-scroll settles, the clicked heading stays marked. */
let pinnedUntil = 0;

const minLevel = computed(() => props.headings.reduce((min, heading) => Math.min(min, heading.level), 6));
const INDENT = ['pl-3', 'pl-6', 'pl-9', 'pl-12'];
const indent = (level: number) => INDENT[Math.max(0, Math.min(INDENT.length - 1, level - minLevel.value))];

function measure(): void {
  if (performance.now() < pinnedUntil) return;
  let current = '';
  for (const heading of props.headings) {
    const element = document.getElementById(heading.id);
    if (!element) continue;
    if (element.getBoundingClientRect().top - props.offset <= 8) current = heading.id;
    else break;
  }
  // At the very end of the page the last section counts as reached.
  const page = document.documentElement;
  if (props.headings.length && window.innerHeight + window.scrollY >= page.scrollHeight - 4 && window.scrollY > 0) {
    const last = [...props.headings].reverse().find((heading) => document.getElementById(heading.id));
    const lastElement = last && document.getElementById(last.id);
    if (last && lastElement && lastElement.getBoundingClientRect().top < window.innerHeight) current = last.id;
  }
  active.value = current;
}

function schedule(): void {
  cancelAnimationFrame(frame);
  frame = requestAnimationFrame(measure);
}

useEventListener(window, 'scroll', schedule, { passive: true });
useEventListener(window, 'resize', schedule, { passive: true });
onMounted(() => void nextTick(measure));
onBeforeUnmount(() => cancelAnimationFrame(frame));
watch(
  () => props.headings,
  () => void nextTick(measure),
);

// Keep the marked entry visible when the outline itself scrolls.
watch(active, (id) => {
  if (!id) return;
  void nextTick(() => {
    const entry = list.value?.querySelector<HTMLElement>('[aria-current="location"]');
    const container = list.value;
    if (!entry || !container || container.scrollHeight <= container.clientHeight) return;
    const top = entry.offsetTop;
    if (top < container.scrollTop + 24 || top + entry.offsetHeight > container.scrollTop + container.clientHeight - 24) {
      container.scrollTo({ top: top - container.clientHeight / 2, behavior: 'auto' });
    }
  });
});

function go(event: MouseEvent, heading: HeadingItem): void {
  if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button !== 0) return;
  const element = document.getElementById(heading.id);
  if (!element) return;
  event.preventDefault();
  const calm = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  active.value = heading.id;
  pinnedUntil = performance.now() + (calm ? 0 : 700);
  element.scrollIntoView({ behavior: calm ? 'auto' : 'smooth', block: 'start' });
  history.replaceState(history.state, '', `#${encodeURIComponent(heading.id)}`);
  emit('navigate', heading.id);
  if (!calm) setTimeout(schedule, 720);
}
</script>

<template>
  <nav v-if="props.headings.length" :aria-labelledby="`${props.idPrefix}label`">
    <p
      :id="`${props.idPrefix}label`"
      class="mb-2 text-[0.6875rem] font-medium tracking-wide text-muted-foreground uppercase"
    >
      {{ props.label }}
    </p>
    <ul ref="list" class="scrollbar-none relative max-h-[calc(100dvh-16rem)] overflow-y-auto border-l">
      <li v-for="heading in props.headings" :key="heading.id">
        <a
          :id="`${props.idPrefix}${heading.id}`"
          :href="`#${heading.id}`"
          :aria-current="active === heading.id ? 'location' : undefined"
          :class="
            cn(
              '-ml-px block border-l py-1 pr-2 text-[0.8125rem] leading-snug outline-none transition-colors',
              'focus-visible:rounded-r-sm focus-visible:ring-[3px] focus-visible:ring-ring/40',
              indent(heading.level),
              active === heading.id
                ? 'border-primary font-medium text-foreground'
                : 'border-transparent text-muted-foreground hover:border-border-strong hover:text-foreground',
            )
          "
          @click="go($event, heading)"
        >
          <span class="line-clamp-2">{{ heading.text }}</span>
        </a>
      </li>
    </ul>
  </nav>
</template>
