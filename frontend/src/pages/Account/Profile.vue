<script setup lang="ts">
import { ref } from 'vue';
import { useForm } from '@inertiajs/vue3';
import { Save } from 'lucide-vue-next';
import AccountLayout from '@/layouts/AccountLayout.vue';
import {
  Avatar,
  Button,
  Card,
  CardContent,
  CardHeader,
  CardTitle,
  Checkbox,
  Input,
  Label,
  Select,
} from '@/components/ui';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle?: string;
  model: {
    id: number;
    name: string;
    email: string;
    locale?: string;
    avatar_url?: string | null;
  };
}>();

const avatarFile = ref<File | null>(null);
const avatarReset = ref(false);

const form = useForm({
  name: props.model.name ?? '',
  email: props.model.email ?? '',
  language: props.model.locale || 'en',
  profile_image: null as File | null,
});

const languageOptions = [
  { value: 'en', label: 'English' },
  { value: 'nl', label: 'Nederlands' },
  { value: 'de', label: 'Deutsch' },
  { value: 'fr', label: 'Français' },
  { value: 'es', label: 'Español' },
  { value: 'it', label: 'Italiano' },
  { value: 'pt_BR', label: 'Português (Brasil)' },
  { value: 'ja', label: '日本語' },
  { value: 'zh_CN', label: '简体中文' },
];

function onAvatarChange(event: Event): void {
  const input = event.target as HTMLInputElement;
  avatarFile.value = input.files?.[0] ?? null;
  if (avatarFile.value) avatarReset.value = false;
}

function submit(): void {
  const payload = form.transform((data) => {
    const out: Record<string, unknown> = {
      name: data.name,
      email: data.email,
      language: data.language,
      _method: 'PUT',
    };
    if (avatarFile.value) out.profile_image = avatarFile.value;
    if (avatarReset.value) out.profile_image_reset = '1';
    return out;
  });
  payload.post(mountUrl('/my-account/profile'), {
    forceFormData: true,
  });
}
</script>

<template>
  <AccountLayout
    active="profile"
    :title="props.pageTitle || 'Profile Details'"
    description="Update how your name, email, avatar, and language appear across the workspace."
  >
    <form class="flex flex-col gap-6" @submit.prevent="submit">
      <Card>
        <CardHeader><CardTitle class="text-base">Identity</CardTitle></CardHeader>
        <CardContent class="flex flex-col gap-5">
          <div class="flex items-center gap-4">
            <Avatar :src="props.model.avatar_url" :name="form.name || props.model.name" :hue="props.model.id % 6" size="xl" />
            <div class="flex flex-col gap-2">
              <Label for="avatar-file">Profile picture</Label>
              <input
                id="avatar-file"
                type="file"
                accept="image/*"
                class="block text-xs text-muted-foreground file:mr-3 file:rounded-md file:border file:border-input file:bg-card file:px-3 file:py-1.5 file:text-xs file:font-medium file:text-foreground hover:file:bg-accent"
                @change="onAvatarChange"
              />
              <label v-if="props.model.avatar_url" class="inline-flex items-center gap-2 text-xs text-muted-foreground">
                <Checkbox v-model="avatarReset" />
                Reset to initials avatar
              </label>
              <p v-if="form.errors.profile_image" class="text-xs text-destructive">
                {{ form.errors.profile_image }}
              </p>
            </div>
          </div>

          <div class="grid grid-cols-1 gap-4 sm:grid-cols-2">
            <div class="flex flex-col gap-1.5">
              <Label for="acc-name">Display name</Label>
              <Input id="acc-name" v-model="form.name" required :invalid="Boolean(form.errors.name)" />
              <p v-if="form.errors.name" class="text-xs text-destructive">{{ form.errors.name }}</p>
            </div>

            <div class="flex flex-col gap-1.5">
              <Label for="acc-email">Email</Label>
              <Input id="acc-email" v-model="form.email" type="email" required :invalid="Boolean(form.errors.email)" />
              <p v-if="form.errors.email" class="text-xs text-destructive">{{ form.errors.email }}</p>
            </div>
          </div>

          <div class="flex max-w-xs flex-col gap-1.5">
            <Label for="acc-lang">Preferred language</Label>
            <Select id="acc-lang" v-model="form.language" :options="languageOptions" />
            <p v-if="form.errors.language" class="text-xs text-destructive">{{ form.errors.language }}</p>
          </div>
        </CardContent>
      </Card>

      <div class="flex justify-end">
        <Button type="submit" :loading="form.processing">
          <Save class="size-4" aria-hidden="true" />
          Save profile
        </Button>
      </div>
    </form>
  </AccountLayout>
</template>
