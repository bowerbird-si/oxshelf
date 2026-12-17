<script setup lang="ts">
import { computed, type Component } from 'vue';
import { Link, usePage } from '@inertiajs/vue3';
import { cn, mountUrl } from '@/lib/utils';
import type { BreadcrumbItem } from '@/types/inertia';
import AppLayout from './AppLayout.vue';

/**
 * Shared frame for the Settings and Account areas: a grouped sub-navigation
 * beside the page (a scrollable tab strip below `lg`) and a page header.
 */

export interface SectionNavItem {
  key: string;
  label: string;
  href: string;
  icon?: Component;
  tone?: 'default' | 'destructive';
}

export interface SectionNavGroup {
  label?: string;
  items: SectionNavItem[];
}

const props = withDefaults(
  defineProps<{
    /** Name of the area: "Settings", "My Account". */
    section: string;
    sectionHref: string;
    groups: SectionNavGroup[];
    /** Key of the current item; inferred from the URL when omitted. */
    active?: string;
    activeNav?: string;
    title?: string;
    description?: string;
    breadcrumbs?: BreadcrumbItem[];
    /** Let the page span the full content width (wide tables). */
    wide?: boolean;
  }>(),
  {
    active: undefined,
    activeNav: undefined,
    title: undefined,
    description: undefined,
    breadcrumbs: undefined,
  },
);

const page = usePage();

const items = computed(() => props.groups.flatMap((group) => group.items));

const activeKey = computed(() => {
  if (props.active) return props.active;
  const [pathAndQuery, hash = ''] = page.url.split('#');
  const path = pathAndQuery.split('?')[0].replace(/\/+$/, '');
  let best: SectionNavItem | null = null;
  let bestLength = -1;
  for (const item of items.value) {
    const [target, targetHash] = mountUrl(item.href).split('#');
    if (targetHash !== undefined && targetHash !== hash) continue;
    const base = target.replace(/\/+$/, '');
    const matches = path === base || path.startsWith(`${base}/`);
    const weight = base.length + (targetHash ? 1 : 0);
    if (matches && weight > bestLength) {
      best = item;
      bestLength = weight;
    }
  }
  return best?.key ?? null;
});

const current = computed(() => items.value.find((item) => item.key === activeKey.value) ?? null);
const heading = computed(() => props.title ?? current.value?.label ?? props.section);

const crumbs = computed<BreadcrumbItem[]>(() => {
  if (props.breadcrumbs) return props.breadcrumbs;
  const trail: BreadcrumbItem[] = [{ label: props.section, url: props.sectionHref }];
  if (heading.value !== props.section) trail.push({ label: heading.value, current: true });
  return trail;
});
</script>

<template>
  <AppLayout :title="heading" :breadcrumbs="crumbs" :active-nav="props.activeNav">
    <template v-if="$slots.actions" #actions>
      <slot name="actions" />
    </template>

    <!-- Below lg: a scrollable tab strip. -->
    <nav
      :aria-label="props.section"
      class="scrollbar-none -mx-4 mb-6 overflow-x-auto border-b px-4 sm:-mx-6 sm:px-6 lg:hidden"
    >
      <ul class="flex w-max items-center gap-5">
        <li v-for="item in items" :key="item.key">
          <Link
            :href="mountUrl(item.href)"
            :aria-current="item.key === activeKey ? 'page' : undefined"
            :class="
              cn(
                '-mb-px flex h-10 items-center gap-1.5 border-b-2 border-transparent text-[0.8125rem] font-medium whitespace-nowrap text-muted-foreground outline-none transition-colors hover:text-foreground focus-visible:text-foreground aria-[current=page]:border-primary aria-[current=page]:text-foreground',
                item.tone === 'destructive' && 'hover:text-destructive aria-[current=page]:border-destructive aria-[current=page]:text-destructive',
              )
            "
          >
            {{ item.label }}
          </Link>
        </li>
      </ul>
    </nav>

    <div class="flex gap-10 xl:gap-14">
      <!-- lg and up: grouped side navigation. -->
      <nav :aria-label="props.section" class="hidden w-52 shrink-0 lg:block">
        <div class="sticky top-[5.25rem] flex flex-col gap-5">
          <div v-for="(group, index) in props.groups" :key="group.label ?? index" class="flex flex-col gap-px">
            <p
              v-if="group.label"
              class="mb-1 px-2 text-[0.6875rem] font-medium tracking-wide text-muted-foreground/90 uppercase"
            >
              {{ group.label }}
            </p>
            <Link
              v-for="item in group.items"
              :key="item.key"
              :href="mountUrl(item.href)"
              :aria-current="item.key === activeKey ? 'page' : undefined"
              :class="
                cn(
                  'group/item flex h-8 items-center gap-2.5 rounded-md px-2 text-[0.8125rem] text-muted-foreground outline-none transition-colors hover:bg-accent/70 hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40 aria-[current=page]:bg-accent aria-[current=page]:font-medium aria-[current=page]:text-foreground',
                  item.tone === 'destructive' && 'hover:bg-destructive/8 hover:text-destructive aria-[current=page]:bg-destructive/10 aria-[current=page]:text-destructive',
                )
              "
            >
              <component
                :is="item.icon"
                v-if="item.icon"
                :class="
                  cn(
                    'size-4 shrink-0',
                    item.tone === 'destructive'
                      ? 'text-current'
                      : 'text-muted-foreground group-hover/item:text-foreground group-aria-[current=page]/item:text-primary',
                  )
                "
                :stroke-width="1.75"
                aria-hidden="true"
              />
              <span class="truncate">{{ item.label }}</span>
            </Link>
          </div>
        </div>
      </nav>

      <section :class="cn('flex min-w-0 flex-1 flex-col gap-6', !props.wide && 'max-w-3xl')">
        <header class="flex flex-wrap items-start justify-between gap-x-6 gap-y-3 border-b pb-5">
          <div class="flex min-w-0 flex-col gap-1">
            <h1 class="text-xl leading-tight font-semibold tracking-[-0.02em] text-balance text-foreground">
              {{ heading }}
            </h1>
            <p
              v-if="props.description || $slots.description"
              class="max-w-prose text-sm leading-relaxed text-pretty text-muted-foreground"
            >
              <slot name="description">{{ props.description }}</slot>
            </p>
          </div>
          <div v-if="$slots.toolbar" class="flex shrink-0 items-center gap-2">
            <slot name="toolbar" />
          </div>
        </header>
        <slot />
      </section>
    </div>
  </AppLayout>
</template>
