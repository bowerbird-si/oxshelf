<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref } from 'vue';
import { Link, router, useForm } from '@inertiajs/vue3';
import { AlertTriangle, Check, Copy, KeyRound, Link2, Plug, Plus, ShieldCheck, Trash2 } from 'lucide-vue-next';
import AccountLayout from '@/layouts/AccountLayout.vue';
import {
  Badge,
  Button,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  Input,
  Label,
  Separator,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
  Tabs,
  TabsContent,
  TabsList,
  TabsTrigger,
} from '@/components/ui';
import { useAuth } from '@/composables/useAuth';
import { useToast } from '@/composables/useToast';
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
  mcp_can_access?: boolean;
  mcp_endpoint?: string;
  mcp_discovery_url?: string;
  mcp_dcr_enabled?: boolean;
  mcp_cimd_enabled?: boolean;
  mcp_connections?: McpConnection[];
}>();

const { app, can, user } = useAuth();
const toast = useToast();
const isStandard = computed(() => (props.auth_method || 'standard') === 'standard');
const tokens = computed(() => props.token_user?.api_tokens ?? []);
const socialEntries = computed(() => Object.entries(props.active_social_drivers ?? {}));
const connectedSocial = computed(
  () => new Set(props.social_accounts ?? props.token_user?.social_accounts ?? []),
);

const mcpCanAccess = computed(() => props.mcp_can_access ?? can('access-mcp'));
const mcpEndpoint = computed(() => {
  if (props.mcp_endpoint) return props.mcp_endpoint;
  if (app.value?.url) return `${app.value.url.replace(/\/+$/, '')}/mcp`;
  const origin = typeof window !== 'undefined' ? window.location.origin.replace(/\/+$/, '') : '';
  const mount = (app.value?.mount || '').replace(/\/+$/, '');
  return `${origin}${mount}/mcp`;
});
const mcpDiscoveryUrl = computed(() => {
  if (props.mcp_discovery_url) return props.mcp_discovery_url;
  try {
    const parsed = new URL(mcpEndpoint.value);
    const mount = (app.value?.mount || '').replace(/\/+$/, '');
    return `${parsed.origin}/.well-known/oauth-protected-resource${mount}/mcp`;
  } catch {
    return '/.well-known/oauth-protected-resource/mcp';
  }
});
const mcpTab = ref('claude-code');
const copiedKey = ref<string | null>(null);
const currentHash = ref(typeof window !== 'undefined' ? window.location.hash : '');

const activeNav = computed(() => {
  if (currentHash.value === '#mcp-connections' && props.mcp_enabled) return 'mcp';
  if (currentHash.value === '#api-tokens' && can('access-api')) return 'api-tokens';
  return 'auth';
});

function syncHashAndScroll(): void {
  if (typeof window === 'undefined') return;
  currentHash.value = window.location.hash;
  if (currentHash.value && /^#[a-z0-9_-]+$/i.test(currentHash.value)) {
    const id = currentHash.value.slice(1);
    void nextTick(() => {
      document.getElementById(id)?.scrollIntoView({ behavior: 'smooth', block: 'start' });
    });
  }
}

const claudeCodeCmd = computed(() => `claude mcp add --transport http oxshelf ${mcpEndpoint.value}`);
const codexCmd = computed(() => `codex mcp add oxshelf --url ${mcpEndpoint.value}`);
const cursorConfig = computed(() =>
  JSON.stringify(
    {
      mcpServers: {
        oxshelf: {
          url: mcpEndpoint.value,
        },
      },
    },
    null,
    2,
  ),
);
const vscodeConfig = computed(() =>
  JSON.stringify(
    {
      servers: {
        oxshelf: {
          type: 'http',
          url: mcpEndpoint.value,
        },
      },
    },
    null,
    2,
  ),
);

async function copyText(key: string, value: string, label: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(value);
    copiedKey.value = key;
    toast.success(`${label} copied to clipboard`);
    setTimeout(() => {
      if (copiedKey.value === key) copiedKey.value = null;
    }, 1800);
  } catch {
    toast.error('Clipboard access denied. Select and copy manually.');
  }
}

let stopNavigate: (() => void) | null = null;

onMounted(() => {
  syncHashAndScroll();
  window.addEventListener('hashchange', syncHashAndScroll);
  stopNavigate = router.on('navigate', () => syncHashAndScroll());
});

onUnmounted(() => {
  window.removeEventListener('hashchange', syncHashAndScroll);
  stopNavigate?.();
});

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
    :active="activeNav"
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
      <Card v-if="can('access-api') && user" id="api-tokens" class="scroll-mt-20">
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

      <!-- MCP Server & Connections -->
      <Card v-if="props.mcp_enabled" id="mcp-connections" class="scroll-mt-20">
        <CardHeader class="flex flex-col gap-1.5">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <CardTitle class="flex items-center gap-2 text-base">
              <Plug class="size-4 text-primary" aria-hidden="true" />
              MCP Server &amp; Connections
            </CardTitle>
            <Badge :variant="mcpCanAccess ? 'success' : 'warning'" size="sm">
              {{ mcpCanAccess ? 'Ready' : 'Permission required' }}
            </Badge>
          </div>
          <CardDescription>
            Connect AI assistants and MCP clients directly to your workspace using OAuth 2.1 — no manual API keys required.
          </CardDescription>
        </CardHeader>

        <CardContent class="flex flex-col gap-5">
          <div
            v-if="!mcpCanAccess"
            class="flex flex-wrap items-start justify-between gap-3 rounded-lg border border-warning/35 bg-warning/10 p-3.5 text-xs text-foreground"
          >
            <div class="flex items-start gap-2.5">
              <AlertTriangle class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
              <div class="space-y-0.5">
                <div class="font-medium">Your role does not have MCP access enabled</div>
                <p class="text-muted-foreground">
                  Ask an administrator to grant <span class="font-mono text-foreground">access-mcp</span> (Access MCP server) in Settings → Roles before connecting a client.
                </p>
              </div>
            </div>
            <Button v-if="can('user-roles-manage')" variant="outline" size="xs" as-child>
              <Link :href="mountUrl('/settings/roles')">Manage roles</Link>
            </Button>
          </div>

          <!-- Server URL -->
          <div class="flex flex-col gap-1.5">
            <Label for="mcp-endpoint-url">MCP Server URL</Label>
            <div class="flex items-center gap-2">
              <Input
                id="mcp-endpoint-url"
                :model-value="mcpEndpoint"
                readonly
                class="font-mono text-xs"
                aria-label="MCP Server URL"
              />
              <Button
                type="button"
                variant="outline"
                size="sm"
                class="shrink-0"
                @click="copyText('endpoint', mcpEndpoint, 'MCP Server URL')"
              >
                <Check v-if="copiedKey === 'endpoint'" class="size-3.5 text-success" aria-hidden="true" />
                <Copy v-else class="size-3.5" aria-hidden="true" />
                {{ copiedKey === 'endpoint' ? 'Copied' : 'Copy' }}
              </Button>
            </div>
            <p class="text-xs text-muted-foreground">
              Add this URL in your MCP client. Your browser will open OxShelf to approve requested scopes (default:
              <span class="font-mono">mcp:read</span>).
            </p>
          </div>

          <!-- Client setup tabs -->
          <div class="flex flex-col gap-2">
            <div class="text-xs font-medium text-muted-foreground">Client setup</div>
            <Tabs v-model="mcpTab" class="gap-2.5">
              <TabsList class="flex h-auto flex-wrap">
                <TabsTrigger value="claude-code">Claude Code</TabsTrigger>
                <TabsTrigger value="codex">Codex</TabsTrigger>
                <TabsTrigger value="cursor">Cursor</TabsTrigger>
                <TabsTrigger value="vscode">VS Code</TabsTrigger>
                <TabsTrigger value="oauth">OAuth 2.1</TabsTrigger>
              </TabsList>

              <TabsContent value="claude-code">
                <div class="rounded-lg border bg-muted/35 p-3">
                  <div class="flex items-start justify-between gap-2">
                    <pre class="overflow-x-auto font-mono text-xs leading-relaxed text-foreground"><code>{{ claudeCodeCmd }}</code></pre>
                    <Button
                      type="button"
                      variant="ghost"
                      size="xs"
                      class="shrink-0"
                      @click="copyText('claude-code', claudeCodeCmd, 'Claude Code command')"
                    >
                      <Check v-if="copiedKey === 'claude-code'" class="size-3.5 text-success" aria-hidden="true" />
                      <Copy v-else class="size-3.5" aria-hidden="true" />
                      {{ copiedKey === 'claude-code' ? 'Copied' : 'Copy' }}
                    </Button>
                  </div>
                  <p class="mt-2 text-xs text-muted-foreground">
                    Run in your terminal, then authenticate inside Claude Code with <span class="font-mono">/mcp</span>.
                  </p>
                </div>
              </TabsContent>

              <TabsContent value="codex">
                <div class="rounded-lg border bg-muted/35 p-3">
                  <div class="flex items-start justify-between gap-2">
                    <pre class="overflow-x-auto font-mono text-xs leading-relaxed text-foreground"><code>{{ codexCmd }}</code></pre>
                    <Button
                      type="button"
                      variant="ghost"
                      size="xs"
                      class="shrink-0"
                      @click="copyText('codex', codexCmd, 'Codex command')"
                    >
                      <Check v-if="copiedKey === 'codex'" class="size-3.5 text-success" aria-hidden="true" />
                      <Copy v-else class="size-3.5" aria-hidden="true" />
                      {{ copiedKey === 'codex' ? 'Copied' : 'Copy' }}
                    </Button>
                  </div>
                  <p class="mt-2 text-xs text-muted-foreground">
                    Registers the Streamable HTTP endpoint and completes OAuth 2.1 login automatically.
                  </p>
                </div>
              </TabsContent>

              <TabsContent value="cursor">
                <div class="rounded-lg border bg-muted/35 p-3">
                  <div class="flex items-start justify-between gap-2">
                    <pre class="overflow-x-auto font-mono text-xs leading-relaxed text-foreground"><code>{{ cursorConfig }}</code></pre>
                    <Button
                      type="button"
                      variant="ghost"
                      size="xs"
                      class="shrink-0"
                      @click="copyText('cursor', cursorConfig, 'Cursor MCP config')"
                    >
                      <Check v-if="copiedKey === 'cursor'" class="size-3.5 text-success" aria-hidden="true" />
                      <Copy v-else class="size-3.5" aria-hidden="true" />
                      {{ copiedKey === 'cursor' ? 'Copied' : 'Copy' }}
                    </Button>
                  </div>
                  <p class="mt-2 text-xs text-muted-foreground">
                    Add to <span class="font-mono">.cursor/mcp.json</span> (or <span class="font-mono">.mcp.json</span>) and click Sign in when prompted.
                  </p>
                </div>
              </TabsContent>

              <TabsContent value="vscode">
                <div class="rounded-lg border bg-muted/35 p-3">
                  <div class="flex items-start justify-between gap-2">
                    <pre class="overflow-x-auto font-mono text-xs leading-relaxed text-foreground"><code>{{ vscodeConfig }}</code></pre>
                    <Button
                      type="button"
                      variant="ghost"
                      size="xs"
                      class="shrink-0"
                      @click="copyText('vscode', vscodeConfig, 'VS Code MCP config')"
                    >
                      <Check v-if="copiedKey === 'vscode'" class="size-3.5 text-success" aria-hidden="true" />
                      <Copy v-else class="size-3.5" aria-hidden="true" />
                      {{ copiedKey === 'vscode' ? 'Copied' : 'Copy' }}
                    </Button>
                  </div>
                  <p class="mt-2 text-xs text-muted-foreground">
                    Add to <span class="font-mono">.vscode/mcp.json</span> and start the server to sign in via OAuth 2.1.
                  </p>
                </div>
              </TabsContent>

              <TabsContent value="oauth">
                <div class="flex flex-col gap-3 rounded-lg border bg-muted/35 p-3.5 text-xs">
                  <div class="grid gap-1 sm:grid-cols-[11rem_1fr]">
                    <span class="text-muted-foreground">Transport</span>
                    <span class="font-mono text-foreground">Streamable HTTP (JSON-RPC 2.0)</span>
                  </div>
                  <div class="grid gap-1 sm:grid-cols-[11rem_1fr]">
                    <span class="text-muted-foreground">Protected resource metadata</span>
                    <span class="break-all font-mono text-foreground">{{ mcpDiscoveryUrl }}</span>
                  </div>
                  <div class="grid gap-1 sm:grid-cols-[11rem_1fr]">
                    <span class="text-muted-foreground">Client registration</span>
                    <div class="flex flex-wrap gap-1.5">
                      <Badge variant="secondary" size="sm">PKCE S256</Badge>
                      <Badge v-if="props.mcp_dcr_enabled !== false" variant="secondary" size="sm">Dynamic Registration (RFC 7591)</Badge>
                      <Badge v-if="props.mcp_cimd_enabled !== false" variant="secondary" size="sm">Client ID Metadata (CIMD)</Badge>
                      <Badge
                        v-if="props.mcp_dcr_enabled === false && props.mcp_cimd_enabled === false"
                        variant="outline"
                        size="sm"
                      >
                        Pre-registered clients only
                      </Badge>
                    </div>
                  </div>
                  <div class="grid gap-1 sm:grid-cols-[11rem_1fr]">
                    <span class="text-muted-foreground">Scopes</span>
                    <div class="flex flex-wrap gap-1.5">
                      <Badge variant="outline" size="sm" class="font-mono">mcp:read</Badge>
                      <Badge variant="outline" size="sm" class="font-mono">mcp:write</Badge>
                      <Badge variant="outline" size="sm" class="font-mono">mcp:delete</Badge>
                      <Badge variant="outline" size="sm" class="font-mono">offline_access</Badge>
                    </div>
                  </div>
                </div>
              </TabsContent>
            </Tabs>
          </div>

          <Separator />

          <!-- Connected applications -->
          <div class="flex flex-col gap-2.5">
            <div class="text-xs font-medium text-muted-foreground">Connected applications</div>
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
            <p v-else class="text-sm text-muted-foreground">
              No MCP clients connected yet. Once you approve a client in your browser, it will appear here so you can inspect its scopes or revoke access anytime.
            </p>
          </div>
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
              v-if="connectedSocial.has(driver) && !(driver === 'github' && app?.githubOnly)"
              variant="outline"
              size="xs"
              class="text-destructive hover:text-destructive"
              @click="disconnectSocial(driver)"
            >
              Disconnect
            </Button>
            <Button v-else-if="!connectedSocial.has(driver)" variant="outline" size="xs" as-child>
              <a :href="mountUrl(`/login/service/${driver}`)">Connect</a>
            </Button>
          </div>
        </CardContent>
      </Card>
    </div>
  </AccountLayout>
</template>
