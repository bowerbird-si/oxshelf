<script setup lang="ts">
import { Link, useForm } from '@inertiajs/vue3';
import { CheckCircle2, Clock, MailCheck } from 'lucide-vue-next';
import AuthLayout from '@/layouts/AuthLayout.vue';
import { Button } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle?: string;
  stage?: 'sent' | 'awaiting' | 'accept';
  token?: string;
}>();

const resendForm = useForm({});
const acceptForm = useForm({ token: props.token ?? '' });

function resend(): void {
  resendForm.post(mountUrl('/register/confirm/resend'));
}

function accept(): void {
  acceptForm.post(mountUrl('/register/confirm/accept'));
}
</script>

<template>
  <AuthLayout
    :title="
      props.stage === 'awaiting'
        ? 'Awaiting approval'
        : props.stage === 'accept'
          ? 'Confirm your email'
          : 'Check your email'
    "
  >
    <div v-if="props.stage === 'accept'" class="flex flex-col items-center gap-4 text-center">
      <div class="flex size-11 items-center justify-center rounded-full bg-primary/10 text-primary">
        <CheckCircle2 class="size-5" aria-hidden="true" />
      </div>
      <p class="text-sm text-muted-foreground">
        Click below to confirm your email address and activate your account.
      </p>
      <Button class="w-full" :loading="acceptForm.processing" @click="accept">
        Confirm email address
      </Button>
    </div>

    <div v-else-if="props.stage === 'awaiting'" class="flex flex-col items-center gap-4 text-center">
      <div class="flex size-11 items-center justify-center rounded-full bg-warning/15 text-warning">
        <Clock class="size-5" aria-hidden="true" />
      </div>
      <p class="text-sm text-muted-foreground">
        Your email is confirmed. An administrator needs to approve your account before you can sign in.
      </p>
      <Button variant="outline" class="w-full" as-child>
        <Link :href="mountUrl('/login')">Return to sign in</Link>
      </Button>
    </div>

    <div v-else class="flex flex-col items-center gap-4 text-center">
      <div class="flex size-11 items-center justify-center rounded-full bg-primary/10 text-primary">
        <MailCheck class="size-5" aria-hidden="true" />
      </div>
      <p class="text-sm text-muted-foreground">
        We sent a confirmation link to your email address. Open that link to finish creating your account.
      </p>
      <Button variant="outline" class="w-full" :loading="resendForm.processing" @click="resend">
        Resend confirmation email
      </Button>
    </div>

    <template #footer>
      <Link :href="mountUrl('/login')">Back to sign in</Link>
    </template>
  </AuthLayout>
</template>
