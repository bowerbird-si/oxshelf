<script setup lang="ts">
import { ref } from 'vue';
import { useForm } from '@inertiajs/vue3';
import { Plus, Save, Trash2 } from 'lucide-vue-next';
import SettingsLayout from '@/layouts/SettingsLayout.vue';
import {
  Button,
  Card,
  CardContent,
  CardHeader,
  CardTitle,
  Checkbox,
  Input,
  Label,
  Select,
  Switch,
  Textarea,
} from '@/components/ui';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle?: string;
  settings?: Record<string, unknown>;
}>();

const s = props.settings ?? {};
const logoFile = ref<File | null>(null);
const logoReset = ref(false);
const footerLinks = ref<Array<{ label: string; url: string }>>(
  Array.isArray(s['app-footer-links'])
    ? (s['app-footer-links'] as Array<{ label?: string; url?: string }>).map((l) => ({
        label: l.label ?? '',
        url: l.url ?? '',
      }))
    : [],
);

const form = useForm({
  'setting-app-name': String(s['app-name'] || 'OxShelf'),
  'setting-app-name-header': s['app-name-header'] !== false,
  'setting-app-homepage-type': String(s['app-homepage-type'] || 'default'),
  'setting-app-editor': String(s['app-editor'] || 'wysiwyg'),
  'setting-app-color': String(s['app-color'] || '#206ea7'),
  'setting-app-color-dark': String(s['app-color-dark'] || '#195785'),
  'setting-app-custom-head': String(s['app-custom-head'] || ''),
});

const editorOptions = [
  { value: 'wysiwyg', label: 'TipTap Visual Block Editor (Recommended)' },
  { value: 'wysiwyg2024', label: 'WYSIWYG Modern' },
  { value: 'markdown', label: 'Markdown (with Visual toggle)' },
];

const homepageOptions = [
  { value: 'default', label: 'Workspace Home Dashboard' },
  { value: 'books', label: 'Books Library' },
  { value: 'bookshelves', label: 'Shelves Library' },
];

function addFooterLink(): void {
  footerLinks.value = [...footerLinks.value, { label: '', url: '' }];
}

function removeFooterLink(idx: number): void {
  footerLinks.value = footerLinks.value.filter((_, i) => i !== idx);
}

function onLogoChange(event: Event): void {
  const input = event.target as HTMLInputElement;
  logoFile.value = input.files?.[0] ?? null;
  if (logoFile.value) logoReset.value = false;
}

function submit(): void {
  const payload = form.transform((d) => {
    const out: Record<string, unknown> = {
      ...d,
      'setting-app-name-header': d['setting-app-name-header'] ? 'true' : 'false',
    };
    footerLinks.value.forEach((link, idx) => {
      if (link.label.trim() && link.url.trim()) {
        out[`setting-app-footer-links[${idx}][label]`] = link.label.trim();
        out[`setting-app-footer-links[${idx}][url]`] = link.url.trim();
      }
    });
    if (logoFile.value) out.app_logo = logoFile.value;
    if (logoReset.value) out.app_logo_reset = '1';
    return out;
  });
  payload.post(mountUrl('/settings/customization'), {
    forceFormData: Boolean(logoFile.value),
  });
}
</script>

<template>
  <SettingsLayout
    active="customization"
    :title="props.pageTitle || 'Customization'"
    description="Customize workspace name, branding logo, accent colors, homepage, and footer links."
  >
    <form class="flex flex-col gap-6" @submit.prevent="submit">
      <Card>
        <CardHeader><CardTitle class="text-base">Branding</CardTitle></CardHeader>
        <CardContent class="flex flex-col gap-4">
          <div class="grid grid-cols-1 gap-4 sm:grid-cols-2">
            <div class="flex flex-col gap-1.5">
              <Label for="app-name">Workspace name</Label>
              <Input id="app-name" v-model="form['setting-app-name']" required />
            </div>

            <div class="flex flex-col gap-1.5">
              <Label for="app-homepage">Homepage view</Label>
              <Select id="app-homepage" v-model="form['setting-app-homepage-type']" :options="homepageOptions" />
            </div>
          </div>

          <div class="flex items-center justify-between border-t pt-4">
            <div>
              <div class="text-sm font-medium">Show application name in header</div>
              <p class="text-xs text-muted-foreground">Display text next to the workspace mark in the sidebar.</p>
            </div>
            <Switch v-model="form['setting-app-name-header']" />
          </div>

          <div class="flex max-w-md flex-col gap-1.5 border-t pt-4">
            <Label for="default-editor">Default page editor</Label>
            <Select id="default-editor" v-model="form['setting-app-editor']" :options="editorOptions" />
            <p class="text-xs text-muted-foreground">
              Pages open in the visual TipTap block editor by default with an inline Visual / Markdown switcher.
            </p>
          </div>

          <div class="flex flex-col gap-1.5 border-t pt-4">
            <Label for="app-logo">Workspace logo (optional)</Label>
            <input
              id="app-logo"
              type="file"
              accept="image/*"
              class="block w-full rounded-md border border-input bg-card px-3 py-2 text-sm file:mr-3 file:rounded file:border-0 file:bg-secondary file:px-2.5 file:py-1 file:text-xs file:font-medium"
              @change="onLogoChange"
            />
            <label class="mt-1 inline-flex items-center gap-2 text-xs text-muted-foreground">
              <Checkbox v-model="logoReset" />
              Reset logo to default OxShelf mark
            </label>
          </div>
        </CardContent>
      </Card>

      <Card>
        <CardHeader><CardTitle class="text-base">Accent Colors</CardTitle></CardHeader>
        <CardContent class="grid grid-cols-1 gap-4 sm:grid-cols-2">
          <div class="flex flex-col gap-1.5">
            <Label for="color-light">Primary accent (Light mode)</Label>
            <div class="flex items-center gap-2">
              <input
                v-model="form['setting-app-color']"
                type="color"
                class="h-9 w-11 cursor-pointer rounded-md border border-input bg-card p-1"
              />
              <Input id="color-light" v-model="form['setting-app-color']" class="font-mono text-xs" />
            </div>
          </div>
          <div class="flex flex-col gap-1.5">
            <Label for="color-dark">Primary accent (Dark mode)</Label>
            <div class="flex items-center gap-2">
              <input
                v-model="form['setting-app-color-dark']"
                type="color"
                class="h-9 w-11 cursor-pointer rounded-md border border-input bg-card p-1"
              />
              <Input id="color-dark" v-model="form['setting-app-color-dark']" class="font-mono text-xs" />
            </div>
          </div>
        </CardContent>
      </Card>

      <Card>
        <CardHeader class="flex flex-row items-center justify-between">
          <CardTitle class="text-base">Footer links</CardTitle>
          <Button type="button" variant="outline" size="xs" @click="addFooterLink">
            <Plus class="size-3.5" aria-hidden="true" />
            Add link
          </Button>
        </CardHeader>
        <CardContent class="flex flex-col gap-2.5">
          <div v-for="(link, idx) in footerLinks" :key="idx" class="flex items-center gap-2">
            <Input v-model="link.label" placeholder="Label" class="h-8 text-xs" />
            <Input v-model="link.url" placeholder="https://… or /path" class="h-8 text-xs" />
            <Button type="button" variant="ghost" size="icon-xs" aria-label="Remove link" @click="removeFooterLink(idx)">
              <Trash2 class="size-3.5 text-muted-foreground" aria-hidden="true" />
            </Button>
          </div>
          <p v-if="footerLinks.length === 0" class="text-xs text-muted-foreground">No custom footer links.</p>
        </CardContent>
      </Card>

      <Card>
        <CardHeader><CardTitle class="text-base">Custom HTML Head</CardTitle></CardHeader>
        <CardContent>
          <Textarea
            v-model="form['setting-app-custom-head']"
            class="min-h-28 font-mono text-xs"
            placeholder="Optional custom meta or CSS links…"
          />
        </CardContent>
      </Card>

      <div class="flex justify-end">
        <Button type="submit" :loading="form.processing">
          <Save class="size-4" aria-hidden="true" />
          Save customization
        </Button>
      </div>
    </form>
  </SettingsLayout>
</template>
