<script setup lang="ts">
import { computed, ref } from 'vue';
import { Link, router, useForm } from '@inertiajs/vue3';
import { ArrowLeft, Check, Copy, KeyRound, Save, Trash2 } from 'lucide-vue-next';
import AccountLayout from '@/layouts/AccountLayout.vue';
import { Button, Card, CardContent, CardHeader, CardTitle, Input, Label } from '@/components/ui';
import { useToast } from '@/composables/useToast';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle?: string;
  action?: 'create' | 'edit' | 'delete';
  user: { id: number };
  token?: { id: number; name: string; token_id: string; expires_at?: string };
  secret?: string | null;
  back?: string;
}>();

const toast = useToast();
const copied = ref(false);
const deleting = ref(false);
const backUrl = computed(() => mountUrl(props.back || '/my-account/auth#api-tokens'));

const form = useForm({
  name: props.token?.name ?? '',
  expires_at: props.token?.expires_at ?? '',
});

function submit(): void {
  if (props.action === 'edit' && props.token) {
    form.put(mountUrl(`/api-tokens/${props.user.id}/${props.token.id}`));
  } else {
    form.post(mountUrl(`/api-tokens/${props.user.id}/create`));
  }
}

function confirmDelete(): void {
  if (!props.token) return;
  deleting.value = true;
  router.delete(mountUrl(`/api-tokens/${props.user.id}/${props.token.id}`), {
    onFinish: () => {
      deleting.value = false;
    },
  });
}

async function copySecret(): Promise<void> {
  if (!props.secret) return;
  try {
    await navigator.clipboard.writeText(props.secret);
    copied.value = true;
    toast.success('Token secret copied to clipboard');
    setTimeout(() => {
      copied.value = false;
    }, 2000);
  } catch {
    toast.error('Unable to copy secret.');
  }
}
</script>

<template>
  <AccountLayout
    active="api-tokens"
    :title="props.pageTitle || 'API Token'"
    description="Personal access tokens for programmatic REST API access."
  >
    <div class="flex flex-col gap-5">
      <div>
        <Button variant="ghost" size="sm" as-child>
          <Link :href="backUrl">
            <ArrowLeft class="size-3.5" aria-hidden="true" />
            Back
          </Link>
        </Button>
      </div>

      <!-- Delete confirmation -->
      <Card v-if="props.action === 'delete' && props.token">
        <CardHeader><CardTitle class="text-base">Delete API token “{{ props.token.name }}”?</CardTitle></CardHeader>
        <CardContent class="flex flex-col gap-4">
          <p class="text-sm text-muted-foreground">
            Any integrations using token ID <code class="font-mono text-xs">{{ props.token.token_id }}</code> will immediately stop working.
          </p>
          <div class="flex justify-end gap-2">
            <Button variant="outline" as-child><Link :href="backUrl">Cancel</Link></Button>
            <Button variant="destructive" :loading="deleting" @click="confirmDelete">
              <Trash2 class="size-4" aria-hidden="true" />
              Delete token
            </Button>
          </div>
        </CardContent>
      </Card>

      <!-- Create / Edit form -->
      <template v-else>
        <Card v-if="props.secret" class="border-success/40 bg-success/5">
          <CardHeader>
            <CardTitle class="flex items-center gap-2 text-sm text-success">
              <KeyRound class="size-4" aria-hidden="true" />
              Copy your token secret now — it won’t be shown again
            </CardTitle>
          </CardHeader>
          <CardContent class="flex flex-col gap-3">
            <div class="flex items-center gap-2">
              <code class="flex-1 overflow-x-auto rounded-md border bg-card px-3 py-2 font-mono text-xs text-foreground">
                {{ props.token?.token_id }}:{{ props.secret }}
              </code>
              <Button variant="outline" size="sm" @click="copySecret">
                <Check v-if="copied" class="size-3.5 text-success" aria-hidden="true" />
                <Copy v-else class="size-3.5" aria-hidden="true" />
                {{ copied ? 'Copied' : 'Copy' }}
              </Button>
            </div>
            <p class="text-xs text-muted-foreground">
              Send as <code class="font-mono">Authorization: Token {{ props.token?.token_id }}:&lt;secret&gt;</code>.
            </p>
          </CardContent>
        </Card>

        <Card>
          <CardHeader>
            <CardTitle class="text-base">
              {{ props.action === 'edit' ? 'Edit API token' : 'Create API token' }}
            </CardTitle>
          </CardHeader>
          <CardContent>
            <form class="flex max-w-md flex-col gap-4" @submit.prevent="submit">
              <div class="flex flex-col gap-1.5">
                <Label for="tok-name">Token name</Label>
                <Input id="tok-name" v-model="form.name" required autofocus placeholder="CI Deploy Bot" />
                <p v-if="form.errors.name" class="text-xs text-destructive">{{ form.errors.name }}</p>
              </div>

              <div v-if="props.token?.token_id" class="flex flex-col gap-1.5">
                <Label>Token ID</Label>
                <Input :model-value="props.token.token_id" readonly class="font-mono text-xs" />
              </div>

              <div class="flex flex-col gap-1.5">
                <Label for="tok-exp">Expiry date (optional, YYYY-MM-DD)</Label>
                <Input id="tok-exp" v-model="form.expires_at" type="date" />
                <p v-if="form.errors.expires_at" class="text-xs text-destructive">{{ form.errors.expires_at }}</p>
              </div>

              <div class="flex items-center justify-between gap-2 pt-2">
                <Button
                  v-if="props.action === 'edit' && props.token"
                  variant="ghost"
                  size="sm"
                  class="text-destructive hover:text-destructive"
                  as-child
                >
                  <Link :href="mountUrl(`/api-tokens/${props.user.id}/${props.token.id}/delete`)">
                    <Trash2 class="size-3.5" aria-hidden="true" />
                    Delete
                  </Link>
                </Button>
                <div v-else />
                <Button type="submit" :loading="form.processing">
                  <Save class="size-4" aria-hidden="true" />
                  {{ props.action === 'edit' ? 'Save token' : 'Create token' }}
                </Button>
              </div>
            </form>
          </CardContent>
        </Card>
      </template>
    </div>
  </AccountLayout>
</template>
