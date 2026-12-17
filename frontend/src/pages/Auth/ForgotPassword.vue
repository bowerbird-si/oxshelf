<script setup lang="ts">
import { Link, useForm } from '@inertiajs/vue3';
import { Mail } from 'lucide-vue-next';
import AuthLayout from '@/layouts/AuthLayout.vue';
import { Button, Input, Label } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle?: string;
  old?: Record<string, string>;
}>();

const form = useForm({
  email: props.old?.email ?? '',
});

function submit(): void {
  form.post(mountUrl('/password/email'));
}
</script>

<template>
  <AuthLayout
    :title="props.pageTitle || 'Reset password'"
    description="Enter your email address and we’ll send you a reset link."
  >
    <form class="flex flex-col gap-4" @submit.prevent="submit">
      <div class="flex flex-col gap-1.5">
        <Label for="email">Email</Label>
        <Input
          id="email"
          v-model="form.email"
          name="email"
          type="email"
          autocomplete="email"
          placeholder="you@example.com"
          required
          autofocus
          :invalid="Boolean(form.errors.email)"
        />
        <p v-if="form.errors.email" class="text-xs text-destructive">{{ form.errors.email }}</p>
      </div>

      <Button type="submit" class="w-full" :loading="form.processing">
        <Mail class="size-4" aria-hidden="true" />
        Send reset link
      </Button>
    </form>

    <template #footer>
      Remembered your password?
      <Link :href="mountUrl('/login')">Sign in</Link>
    </template>
  </AuthLayout>
</template>
