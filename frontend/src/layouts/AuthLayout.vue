<script setup lang="ts">
import { computed } from 'vue';
import { Head, Link } from '@inertiajs/vue3';
import { ConfigProvider } from 'reka-ui';
import { Moon, Sun } from 'lucide-vue-next';
import { Button, Card, TooltipProvider, cspNonce } from '@/components/ui';
import BrandMark from '@/components/shell/BrandMark.vue';
import FlashToaster from '@/components/shell/FlashToaster.vue';
import { useBrandColors } from '@/components/shell/brand';
import { useAuth } from '@/composables/useAuth';
import { useTheme } from '@/composables/useTheme';
import { cn, mountUrl } from '@/lib/utils';

/**
 * Centred shell for sign-in, registration, password reset and MFA.
 *
 *   <AuthLayout title="Sign in" description="Welcome back.">
 *     <form>…</form>
 *     <template #footer>No account? <Link …>Sign up</Link></template>
 *   </AuthLayout>
 */
const props = withDefaults(
  defineProps<{
    /** Heading above the card; also the document title. */
    title?: string;
    description?: string;
    /** Wider card for longer forms. */
    wide?: boolean;
    /** Render the default slot without the card frame. */
    bare?: boolean;
  }>(),
  { title: undefined, description: undefined },
);

const { app } = useAuth();
const { isDark, toggleTheme } = useTheme();
const nonce = cspNonce();

useBrandColors(app, isDark);

const appName = computed(() => app.value?.name ?? 'OxShelf');
const footerLinks = computed(() => app.value?.footerLinks ?? []);
const themeLabel = computed(() => (isDark.value ? 'Switch to light theme' : 'Switch to dark theme'));
</script>

<template>
  <Head v-if="props.title" :title="props.title" />

  <ConfigProvider :nonce="nonce">
    <TooltipProvider>
      <div class="relative isolate flex min-h-dvh flex-col overflow-hidden bg-background text-foreground">
        <!-- Backdrop: a faint drafting grid under a soft bloom of the accent. -->
        <div class="pointer-events-none absolute inset-0 -z-10 bg-grid" aria-hidden="true" />
        <div class="pointer-events-none absolute inset-x-0 top-0 -z-10 h-[28rem] bg-bloom" aria-hidden="true" />

        <header class="flex h-14 shrink-0 items-center justify-between px-4 sm:px-6">
          <Link
            :href="mountUrl('/')"
            class="-ml-1 flex items-center gap-2.5 rounded-md px-1 py-1 outline-none focus-visible:ring-[3px] focus-visible:ring-ring/40"
          >
            <BrandMark :logo="app?.logo" :name="appName" />
            <span class="text-[0.9375rem] font-semibold tracking-[-0.015em]">{{ appName }}</span>
          </Link>
          <Button
            variant="ghost"
            size="icon-sm"
            :aria-label="themeLabel"
            :title="themeLabel"
            :aria-pressed="isDark"
            @click="toggleTheme()"
          >
            <Sun v-if="isDark" aria-hidden="true" />
            <Moon v-else aria-hidden="true" />
          </Button>
        </header>

        <main class="flex flex-1 items-center justify-center px-4 pt-6 pb-16">
          <div :class="cn('flex w-full flex-col', props.wide ? 'max-w-[30rem]' : 'max-w-[23.5rem]')">
            <div v-if="props.title || props.description" class="mb-6 flex flex-col gap-1.5 text-center">
              <h1 v-if="props.title" class="text-[1.375rem] leading-tight font-semibold tracking-[-0.022em] text-balance">
                {{ props.title }}
              </h1>
              <p v-if="props.description" class="text-sm leading-relaxed text-pretty text-muted-foreground">
                {{ props.description }}
              </p>
            </div>

            <slot v-if="props.bare" />
            <Card v-else class="p-6 shadow-overlay">
              <slot />
            </Card>

            <div
              v-if="$slots.footer"
              class="mt-5 text-center text-[0.8125rem] leading-relaxed text-muted-foreground [&_a]:font-medium [&_a]:text-link [&_a]:underline-offset-4 [&_a:hover]:underline"
            >
              <slot name="footer" />
            </div>
          </div>
        </main>

        <footer
          v-if="footerLinks.length"
          class="flex shrink-0 flex-wrap items-center justify-center gap-x-5 gap-y-1 px-4 pb-6 text-xs text-muted-foreground"
        >
          <a
            v-for="link in footerLinks"
            :key="`${link.label}-${link.url}`"
            :href="mountUrl(link.url)"
            class="rounded-sm outline-none transition-colors hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40"
          >
            {{ link.label }}
          </a>
        </footer>
      </div>

      <FlashToaster />
    </TooltipProvider>
  </ConfigProvider>
</template>
