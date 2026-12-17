<script setup lang="ts">
import { computed } from 'vue';
import { Link, router, useForm } from '@inertiajs/vue3';
import { KeyRound, Link2, Plus, ShieldCheck, Trash2 } from 'lucide-vue-next';
import AccountLayout from '@/layouts/AccountLayout.vue';
import {
  Badge,
  Button,
  Card,
  CardContent,
  CardHeader,
  CardTitle,
  Input,
  Label,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui';
import { useAuth } from '@/composables/useAuth';
import { mountUrl } from '@/lib/utils';

interface ApiTokenItem {
  id: number;
  name: string;
  token_id: string;
  expires_at?: string;
}

interface McpConnection {
  client_host: string;
  label: string;
  scopes: string;
  revoked: boolean;
  revoke_url: string;
}

const props = defineProps<{
  pageTitle?: string;
  auth_method?: string;
  mfa_methods?: Record<string, unknown>;
  active_social_drivers?: Record<string, string>;
  social_accounts?: string[];
  token_user?: { id: number; api_tokens?: ApiTokenItem[]; social_accounts?: string[] };
  mcp_enabled?: boolean;
  mcp_connections?: McpConnection[];
}>();

const { can, user } = useAuth();
const isStandard = computed(() => (props.auth_method || 'standard') === 'standard');
const tokens = computed(() => props.token_user?.api_tokens ?? []);
const socialEntries = computed(() => Object.entries(props.active_social_drivers ?? {}));
const connectedSocial = computed(
  () => new Set(props.social_accounts ?? props.token_user?.social_accounts ?? []),
);

const passwordForm = useForm({
  current_password: '',
  password: '',
  password_confirmation: '',
});

function updatePassword(): void {
  passwordForm.put(mountUrl('/my-account/auth/password'), {
    onFinish: () => passwordForm.reset(),
  });
}

function removeMfa(method: string): void {
  router.delete(mountUrl(`/mfa/${method}/remove`));
}

function revokeMcp(url: string): void {
  router.post(url);
}

function disconnectSocial(driver: string): void {
  router.post(mountUrl(`/login/service/${driver}/detach`));
}
</script>

<template>
  <AccountLayout
    active="auth"
    :title="props.pageTitle || 'Access & Security'"
    description="Manage your password, multi-factor authentication, API tokens, and connected apps."
  >
    <div class="flex flex-col gap-6">
      <!-- Password -->
      <Card v-if="isStandard">
        <CardHeader><CardTitle class="text-base">Change password</CardTitle></CardHeader>
        <CardContent>
          <form class="flex max-w-md flex-col gap-4" @submit.prevent="updatePassword">
            <div class="flex flex-col gap-1.5">
              <Label for="cur-pw">Current password</Label>
              <Input
                id="cur-pw"
                v-model="passwordForm.current_password"
                type="password"
                autocomplete="current-password"
                required
                :invalid="Boolean(passwordForm.errors.current_password)"
              />
              <p v-if="passwordForm.errors.current_password" class="text-xs text-destructive">
                {{ passwordForm.errors.current_password }}
              </p>
            </div>
            <div class="flex flex-col gap-1.5">
              <Label for="new-pw">New password</Label>
              <Input
                id="new-pw"
                v-model="passwordForm.password"
                type="password"
                autocomplete="new-password"
                required
                :invalid="Boolean(passwordForm.errors.password)"
              />
              <p v-if="passwordForm.errors.password" class="text-xs text-destructive">
                {{ passwordForm.errors.password }}
              </p>
            </div>
            <div class="flex flex-col gap-1.5">
              <Label for="conf-pw">Confirm new password</Label>
              <Input
                id="conf-pw"
                v-model="passwordForm.password_confirmation"
                type="password"
                autocomplete="new-password"
                required
              />
            </div>
            <div>
              <Button type="submit" :loading="passwordForm.processing">Update password</Button>
            </div>
          </form>
        </CardContent>
      </Card>

      <!-- Multi-Factor Authentication -->
      <Card>
        <CardHeader class="flex flex-row items-center justify-between gap-2">
          <div class="flex items-center gap-2">
            <ShieldCheck class="size-4 text-primary" aria-hidden="true" />
            <CardTitle class="text-base">Multi-factor authentication</CardTitle>
          </div>
          <Button variant="outline" size="sm" as-child>
            <Link :href="mountUrl('/mfa/setup')">Manage MFA</Link>
          </Button>
        </CardHeader>
        <CardContent class="flex flex-col gap-3">
          <div class="flex items-center justify-between rounded-md border px-3.5 py-2.5 text-sm">
            <div class="flex items-center gap-2">
              <span class="font-medium">Authenticator app (TOTP)</span>
              <Badge :variant="props.mfa_methods?.totp ? 'success' : 'outline'" size="sm">
                {{ props.mfa_methods?.totp ? 'Enabled' : 'Not set' }}
              </Badge>
            </div>
            <Button
              v-if="props.mfa_methods?.totp"
              variant="ghost"
              size="xs"
              class="text-destructive hover:text-destructive"
              @click="removeMfa('totp')"
            >
              Remove
            </Button>
          </div>

          <div class="flex items-center justify-between rounded-md border px-3.5 py-2.5 text-sm">
            <div class="flex items-center gap-2">
              <span class="font-medium">Backup recovery codes</span>
              <Badge :variant="props.mfa_methods?.backup_codes ? 'success' : 'outline'" size="sm">
                {{ props.mfa_methods?.backup_codes ? 'Enabled' : 'Not set' }}
              </Badge>
            </div>
            <Button
              v-if="props.mfa_methods?.backup_codes"
              variant="ghost"
              size="xs"
              class="text-destructive hover:text-destructive"
              @click="removeMfa('backup_codes')"
            >
              Remove
            </Button>
          </div>
        </CardContent>
      </Card>

      <!-- API Tokens -->
      <Card v-if="can('access-api') && user" id="api-tokens">
        <CardHeader class="flex flex-row items-center justify-between gap-2">
          <div class="flex items-center gap-2">
            <KeyRound class="size-4 text-muted-foreground" aria-hidden="true" />
            <CardTitle class="text-base">API tokens</CardTitle>
          </div>
          <Button size="sm" as-child>
            <Link :href="mountUrl(`/api-tokens/${user.id}/create?context=my-account`)">
              <Plus class="size-3.5" aria-hidden="true" />
              Create token
            </Link>
          </Button>
        </CardHeader>
        <CardContent class="p-0">
          <Table v-if="tokens.length > 0">
            <TableHeader>
              <TableRow>
                <TableHead>Name</TableHead>
                <TableHead>Token ID</TableHead>
                <TableHead>Expires</TableHead>
                <TableHead class="text-right">Manage</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              <TableRow v-for="tok in tokens" :key="tok.id">
                <TableCell class="font-medium">{{ tok.name }}</TableCell>
                <TableCell class="font-mono text-xs text-muted-foreground">{{ tok.token_id }}</TableCell>
                <TableCell class="text-xs text-muted-foreground">{{ tok.expires_at || 'Never' }}</TableCell>
                <TableCell class="text-right">
                  <Button variant="ghost" size="xs" as-child>
                    <Link :href="mountUrl(`/api-tokens/${user.id}/${tok.id}?context=my-account`)">Edit</Link>
                  </Button>
                </TableCell>
              </TableRow>
            </TableBody>
          </Table>
          <p v-else class="px-6 pb-5 text-sm text-muted-foreground">
            You haven’t created any personal API tokens yet.
          </p>
        </CardContent>
      </Card>

      <!-- MCP Connections -->
      <Card v-if="props.mcp_enabled" id="mcp-connections">
        <CardHeader><CardTitle class="text-base">MCP connections</CardTitle></CardHeader>
        <CardContent>
          <div v-if="props.mcp_connections?.length" class="divide-y rounded-md border">
            <div
              v-for="(conn, idx) in props.mcp_connections"
              :key="idx"
              class="flex items-center justify-between gap-3 px-4 py-3 text-sm"
            >
              <div class="min-w-0">
                <div class="font-medium text-foreground">{{ conn.label }}</div>
                <div class="text-xs text-muted-foreground">
                  {{ conn.client_host }} · <span class="font-mono">{{ conn.scopes }}</span>
                </div>
              </div>
              <Badge v-if="conn.revoked" variant="outline" size="sm">Revoked</Badge>
              <Button
                v-else
                variant="outline"
                size="xs"
                class="text-destructive hover:text-destructive"
                @click="revokeMcp(conn.revoke_url)"
              >
                <Trash2 class="size-3" aria-hidden="true" />
                Revoke
              </Button>
            </div>
          </div>
          <p v-else class="text-sm text-muted-foreground">No active MCP client authorizations.</p>
        </CardContent>
      </Card>

      <!-- Social Accounts -->
      <Card v-if="socialEntries.length > 0" id="social_accounts">
        <CardHeader>
          <CardTitle class="flex items-center gap-2 text-base">
            <Link2 class="size-4 text-muted-foreground" aria-hidden="true" />
            Connected social accounts
          </CardTitle>
        </CardHeader>
        <CardContent class="flex flex-col gap-2.5">
          <div
            v-for="[driver, label] in socialEntries"
            :key="driver"
            class="flex items-center justify-between rounded-md border px-3.5 py-2.5 text-sm"
          >
            <div class="flex items-center gap-2">
              <span class="font-medium">{{ label }}</span>
              <Badge v-if="connectedSocial.has(driver)" variant="secondary" size="sm">Connected</Badge>
            </div>
            <Button
              v-if="connectedSocial.has(driver)"
              variant="outline"
              size="xs"
              class="text-destructive hover:text-destructive"
              @click="disconnectSocial(driver)"
            >
              Disconnect
            </Button>
            <Button v-else variant="outline" size="xs" as-child>
              <a :href="mountUrl(`/login/service/${driver}`)">Connect</a>
            </Button>
          </div>
        </CardContent>
      </Card>
    </div>
  </AccountLayout>
</template>
