<script setup lang="ts">
import { ref } from 'vue';
import { router } from '@inertiajs/vue3';
import { AlertTriangle, Trash2 } from 'lucide-vue-next';
import AccountLayout from '@/layouts/AccountLayout.vue';
import { AlertDialog, Button, Card, CardContent } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{ pageTitle?: string }>();
const confirmOpen = ref(false);
const busy = ref(false);

function destroyAccount(): void {
  busy.value = true;
  router.delete(mountUrl('/my-account'), {
    onFinish: () => {
      busy.value = false;
      confirmOpen.value = false;
    },
  });
}
</script>

<template>
  <AccountLayout
    active="delete"
    :title="props.pageTitle || 'Delete Account'"
    description="Permanently remove your account from this workspace."
  >
    <Card class="border-destructive/35">
      <CardContent class="flex flex-col gap-4 p-6">
        <div class="flex items-start gap-3">
          <div class="flex size-10 shrink-0 items-center justify-center rounded-full bg-destructive/10 text-destructive">
            <AlertTriangle class="size-5" aria-hidden="true" />
          </div>
          <div>
            <h2 class="text-base font-semibold text-foreground">Danger zone</h2>
            <p class="mt-1 text-sm leading-relaxed text-muted-foreground">
              Deleting your account permanently signs you out and removes your profile and personal API tokens. Pages and books you created remain in the workspace.
            </p>
          </div>
        </div>
        <div class="flex justify-end">
          <Button variant="destructive" @click="confirmOpen = true">
            <Trash2 class="size-4" aria-hidden="true" />
            Delete my account
          </Button>
        </div>
      </CardContent>
    </Card>

    <AlertDialog
      v-model:open="confirmOpen"
      title="Permanently delete your account?"
      description="This action cannot be undone. You will be signed out immediately."
      confirm-label="Yes, delete my account"
      destructive
      :loading="busy"
      :close-on-confirm="false"
      @confirm="destroyAccount"
    />
  </AccountLayout>
</template>
