<script setup lang="ts">
import { computed } from 'vue';
import { Link, useForm } from '@inertiajs/vue3';
import { KeyRound, ShieldCheck } from 'lucide-vue-next';
import AuthLayout from '@/layouts/AuthLayout.vue';
import { Button, Input, Label } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle?: string;
  method?: string | null;
  other_methods?: string[];
}>();

const activeMethod = computed(() => props.method || 'totp');
const isBackup = computed(() => activeMethod.value === 'backup_codes');

const form = useForm({ code: '' });

function submit(): void {
  const endpoint = isBackup.value ? '/mfa/backup_codes/verify' : '/mfa/totp/verify';
  form.post(mountUrl(endpoint), {
    onFinish: () => form.reset('code'),
  });
}
</script>

<template>
  <AuthLayout
    :title="props.pageTitle || 'Two-factor verification'"
    :description="
      isBackup
        ? 'Enter one of your single-use backup recovery codes.'
        : 'Enter the 6-digit verification code from your authenticator app.'
    "
  >
    <form class="flex flex-col gap-4" @submit.prevent="submit">
      <div class="flex flex-col gap-1.5">
        <Label for="mfa-code">{{ isBackup ? 'Backup code' : 'Authentication code' }}</Label>
        <Input
          id="mfa-code"
          v-model="form.code"
          name="code"
          type="text"
          :inputmode="isBackup ? 'text' : 'numeric'"
          autocomplete="one-time-code"
          :placeholder="isBackup ? 'xxxx-xxxx' : '123456'"
          class="font-mono tracking-widest"
          required
          autofocus
          :invalid="Boolean(form.errors.code)"
        />
        <p v-if="form.errors.code" class="text-xs text-destructive">{{ form.errors.code }}</p>
      </div>

      <Button type="submit" class="w-full" :loading="form.processing">
        <ShieldCheck class="size-4" aria-hidden="true" />
        Verify &amp; continue
      </Button>
    </form>

    <div v-if="props.other_methods?.length" class="mt-4 border-t pt-4 text-center">
      <div v-for="other in props.other_methods" :key="other">
        <Link
          :href="mountUrl(`/mfa/verify?method=${encodeURIComponent(other)}`)"
          class="inline-flex items-center gap-1.5 text-xs font-medium text-link hover:underline"
        >
          <KeyRound class="size-3.5" aria-hidden="true" />
          {{ other === 'backup_codes' ? 'Use a backup recovery code instead' : 'Use authenticator app instead' }}
        </Link>
      </div>
    </div>

    <template #footer>
      <Link :href="mountUrl('/login')">Cancel and return to sign in</Link>
    </template>
  </AuthLayout>
</template>
