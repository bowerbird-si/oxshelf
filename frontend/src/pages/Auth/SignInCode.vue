<script setup lang="ts">
import { ref } from 'vue';
import { router } from '@inertiajs/vue3';
import AuthLayout from '@/layouts/AuthLayout.vue';
import { Button, Input, Label } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle: string;
  label: string;
  help: string;
  submit_label: string;
}>();
const code = ref('');
const submitting = ref(false);

function submit(): void {
  if (submitting.value) return;
  const submittedCode = code.value;
  code.value = '';
  submitting.value = true;
  router.post(mountUrl('/login/code'), { code: submittedCode }, {
    onFinish: () => { submitting.value = false; },
  });
}
</script>

<template>
  <AuthLayout :title="props.pageTitle" :description="props.help">
    <form class="flex flex-col gap-4" @submit.prevent="submit">
      <div class="flex flex-col gap-1.5">
        <Label for="sign-in-code">{{ props.label }}</Label>
        <Input
          id="sign-in-code"
          v-model="code"
          type="password"
          autocomplete="off"
          autocapitalize="none"
          spellcheck="false"
          maxlength="92"
          required
          autofocus
        />
      </div>
      <Button type="submit" class="w-full" :loading="submitting">{{ props.submit_label }}</Button>
    </form>
  </AuthLayout>
</template>
