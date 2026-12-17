<script setup lang="ts">
import { useForm } from '@inertiajs/vue3';
import { AlertTriangle, Check, LogIn, RefreshCw, ShieldCheck, X } from 'lucide-vue-next';
import AuthLayout from '@/layouts/AuthLayout.vue';
import { Badge, Button } from '@/components/ui';

const props = defineProps<{
  pageTitle?: string;
  mcpApp?: {
    name?: string;
    host?: string;
    verdict?: string;
    redirect_uri?: string;
  };
  scopes: Array<{ name: string; description: string }>;
  can_approve: boolean;
  changed?: boolean;
  consent_nonce: string;
  action: string;
  account?: string | null;
}>();

const form = useForm({
  decision: '',
  consent_nonce: props.consent_nonce,
});

function decide(decision: 'approve' | 'deny' | 'sign_in' | 'switch'): void {
  form.consent_nonce = props.consent_nonce;
  form.decision = decision;
  form.post(props.action);
}
</script>

<template>
  <AuthLayout
    :title="props.pageTitle || 'Authorize MCP connection'"
    :description="
      props.mcpApp?.name
        ? `${props.mcpApp.name} is requesting access to your workspace.`
        : 'An external MCP client is requesting access to your workspace.'
    "
    wide
  >
    <div class="flex flex-col gap-5">
      <div v-if="props.changed" class="flex items-start gap-2.5 rounded-lg border border-warning/35 bg-warning/10 p-3 text-xs text-warning">
        <AlertTriangle class="mt-0.5 size-4 shrink-0" aria-hidden="true" />
        <span>The requested scopes or client details changed since your last approval. Review carefully before approving.</span>
      </div>

      <div class="rounded-lg border bg-muted/30 p-3.5 text-xs">
        <div class="flex items-center justify-between gap-2">
          <span class="font-medium text-foreground">{{ props.mcpApp?.name || 'MCP Client' }}</span>
          <Badge v-if="props.mcpApp?.verdict" variant="outline" size="sm">{{ props.mcpApp.verdict }}</Badge>
        </div>
        <div v-if="props.mcpApp?.host" class="mt-1 font-mono text-muted-foreground">
          {{ props.mcpApp.host }}
        </div>
        <div v-if="props.account" class="mt-2 border-t pt-2 text-muted-foreground">
          Signed in as <strong class="text-foreground">{{ props.account }}</strong>
        </div>
      </div>

      <div class="flex flex-col gap-2">
        <div class="text-xs font-medium uppercase tracking-wide text-muted-foreground">
          Requested permissions
        </div>
        <div class="divide-y rounded-lg border">
          <div
            v-for="scope in props.scopes"
            :key="scope.name"
            class="flex items-start gap-2.5 px-3.5 py-2.5 text-sm"
          >
            <ShieldCheck class="mt-0.5 size-4 shrink-0 text-primary" aria-hidden="true" />
            <div>
              <div class="font-mono text-xs font-medium text-foreground">{{ scope.name }}</div>
              <p v-if="scope.description" class="text-xs text-muted-foreground">{{ scope.description }}</p>
            </div>
          </div>
        </div>
      </div>

      <div class="flex flex-wrap items-center justify-end gap-2 pt-2">
        <template v-if="!props.account">
          <Button
            type="button"
            :loading="form.processing"
            @click="decide('sign_in')"
          >
            <LogIn class="size-4" aria-hidden="true" />
            Sign in to continue
          </Button>
        </template>
        <template v-else>
          <Button
            variant="ghost"
            type="button"
            class="mr-auto"
            :disabled="form.processing"
            @click="decide('switch')"
          >
            <RefreshCw class="size-3.5" aria-hidden="true" />
            Switch account
          </Button>
          <Button
            variant="outline"
            type="button"
            :disabled="form.processing"
            @click="decide('deny')"
          >
            <X class="size-4" aria-hidden="true" />
            Deny
          </Button>
          <Button
            v-if="props.can_approve"
            type="button"
            :loading="form.processing"
            @click="decide('approve')"
          >
            <Check class="size-4" aria-hidden="true" />
            Approve access
          </Button>
        </template>
      </div>
    </div>
  </AuthLayout>
</template>
