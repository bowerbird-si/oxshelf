<script setup lang="ts">
import { computed } from 'vue';
import { Link, useForm } from '@inertiajs/vue3';
import { KeyRound } from 'lucide-vue-next';
import AuthLayout from '@/layouts/AuthLayout.vue';
import { Button, Input, Label } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle?: string;
  mode?: 'reset' | 'invite';
  token?: string;
  model?: { email?: string };
}>();

const isInvite = computed(() => props.mode === 'invite');

const form = useForm({
  token: props.token ?? '',
  email: props.model?.email ?? '',
  password: '',
  password_confirmation: '',
});

function submit(): void {
  const target = isInvite.value
    ? mountUrl(`/register/invite/${props.token ?? ''}`)
    : mountUrl('/password/reset');
  form.post(target, {
    onFinish: () => form.reset('password', 'password_confirmation'),
  });
}
</script>

<template>
  <AuthLayout
    :title="props.pageTitle || (isInvite ? 'Set your password' : 'Reset password')"
    :description="
      isInvite
        ? 'Choose a strong password to activate your invited account.'
        : 'Enter a new password for your account.'
    "
  >
    <form class="flex flex-col gap-4" @submit.prevent="submit">
      <div v-if="!isInvite" class="flex flex-col gap-1.5">
        <Label for="email">Email</Label>
        <Input
          id="email"
          v-model="form.email"
          name="email"
          type="email"
          autocomplete="email"
          required
          :invalid="Boolean(form.errors.email)"
        />
        <p v-if="form.errors.email" class="text-xs text-destructive">{{ form.errors.email }}</p>
      </div>

      <div class="flex flex-col gap-1.5">
        <Label for="password">New password</Label>
        <Input
          id="password"
          v-model="form.password"
          name="password"
          type="password"
          autocomplete="new-password"
          required
          autofocus
          :invalid="Boolean(form.errors.password)"
        />
        <p v-if="form.errors.password" class="text-xs text-destructive">{{ form.errors.password }}</p>
      </div>

      <div class="flex flex-col gap-1.5">
        <Label for="password_confirmation">Confirm password</Label>
        <Input
          id="password_confirmation"
          v-model="form.password_confirmation"
          name="password_confirmation"
          type="password"
          autocomplete="new-password"
          required
          :invalid="Boolean(form.errors.password_confirmation)"
        />
        <p v-if="form.errors.password_confirmation" class="text-xs text-destructive">
          {{ form.errors.password_confirmation }}
        </p>
      </div>

      <Button type="submit" class="w-full" :loading="form.processing">
        <KeyRound class="size-4" aria-hidden="true" />
        {{ isInvite ? 'Set password & sign in' : 'Update password' }}
      </Button>
    </form>

    <template #footer>
      <Link :href="mountUrl('/login')">Back to sign in</Link>
    </template>
  </AuthLayout>
</template>
