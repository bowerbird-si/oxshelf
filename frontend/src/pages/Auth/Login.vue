<script setup lang="ts">
import { computed, onMounted } from 'vue';
import { Link, router, useForm } from '@inertiajs/vue3';
import { KeyRound, LogIn } from 'lucide-vue-next';
import AuthLayout from '@/layouts/AuthLayout.vue';
import { Button, Input, Label, Separator } from '@/components/ui';
import { useAuth } from '@/composables/useAuth';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle?: string;
  mode?: string;
  auth_method?: string;
  github_only?: boolean;
  request_email?: boolean;
  social_drivers?: Record<string, string>;
  old?: Record<string, string>;
}>();

const { app } = useAuth();
const method = computed(() => props.auth_method || app.value?.authMethod || 'standard');
const isLdap = computed(() => method.value === 'ldap');
const isOidc = computed(() => method.value === 'oidc');
const isSaml2 = computed(() => method.value === 'saml2');
const showLocalForm = computed(
  () => !props.github_only && props.mode !== 'initiate' && (!isOidc.value && !isSaml2.value),
);

const socialEntries = computed(() => Object.entries(props.social_drivers ?? {}));

const form = useForm({
  email: props.old?.email ?? '',
  username: props.old?.username ?? '',
  password: '',
});

function initiateSso(): void {
  const target = isOidc.value ? '/oidc/login' : '/saml2/login';
  router.post(mountUrl(target));
}

onMounted(() => {
  if (props.mode === 'initiate' && (isOidc.value || isSaml2.value)) {
    initiateSso();
  }
});

function submit(): void {
  form.post(mountUrl('/login'), {
    onFinish: () => form.reset('password'),
  });
}
</script>

<template>
  <AuthLayout
    :title="props.pageTitle || 'Sign in'"
    :description="`Sign in to ${app?.name || 'OxShelf'}`"
  >
    <div class="flex flex-col gap-5">
      <!-- OIDC / SAML2 primary SSO initiation -->
      <div v-if="isOidc || isSaml2" class="flex flex-col gap-3">
        <Button v-if="isOidc" type="button" class="w-full" @click="initiateSso">
          <KeyRound class="size-4" aria-hidden="true" />
          Sign in with {{ app?.oidcName || 'SSO' }}
        </Button>
        <Button v-if="isSaml2" type="button" class="w-full" @click="initiateSso">
          <KeyRound class="size-4" aria-hidden="true" />
          Sign in with {{ app?.saml2Name || 'SAML2' }}
        </Button>
      </div>

      <!-- Standard / LDAP form -->
      <form v-if="showLocalForm" class="flex flex-col gap-4" @submit.prevent="submit">
        <template v-if="isLdap">
          <div class="flex flex-col gap-1.5">
            <Label for="username">Username</Label>
            <Input
              id="username"
              v-model="form.username"
              name="username"
              type="text"
              autocomplete="username"
              required
              autofocus
              :invalid="Boolean(form.errors.username)"
            />
            <p v-if="form.errors.username" class="text-xs text-destructive">{{ form.errors.username }}</p>
          </div>

          <div v-if="props.request_email" class="flex flex-col gap-1.5">
            <Label for="ldap-email">Email</Label>
            <Input
              id="ldap-email"
              v-model="form.email"
              name="email"
              type="email"
              autocomplete="email"
              placeholder="you@example.com"
              required
              :invalid="Boolean(form.errors.email)"
            />
            <p v-if="form.errors.email" class="text-xs text-destructive">{{ form.errors.email }}</p>
          </div>
        </template>

        <div v-else class="flex flex-col gap-1.5">
          <Label for="email">Email or username</Label>
          <Input
            id="email"
            v-model="form.email"
            name="email"
            type="text"
            inputmode="email"
            autocapitalize="none"
            spellcheck="false"
            autocomplete="username"
            placeholder="you@example.com"
            required
            autofocus
            :invalid="Boolean(form.errors.email)"
          />
          <p v-if="form.errors.email" class="text-xs text-destructive">{{ form.errors.email }}</p>
        </div>

        <div class="flex flex-col gap-1.5">
          <div class="flex items-center justify-between">
            <Label for="password">Password</Label>
            <Link
              v-if="method === 'standard'"
              :href="mountUrl('/password/email')"
              class="text-xs font-medium text-link hover:underline"
            >
              Forgot password?
            </Link>
          </div>
          <Input
            id="password"
            v-model="form.password"
            name="password"
            type="password"
            autocomplete="current-password"
            required
            :invalid="Boolean(form.errors.password)"
          />
          <p v-if="form.errors.password" class="text-xs text-destructive">{{ form.errors.password }}</p>
        </div>

        <Button type="submit" class="w-full" :loading="form.processing">
          <LogIn class="size-4" aria-hidden="true" />
          Sign in
        </Button>
      </form>

      <!-- Social drivers -->
      <template v-if="socialEntries.length > 0">
        <div v-if="showLocalForm" class="relative flex items-center justify-center">
          <Separator />
          <span class="bg-card px-2.5 text-xs text-muted-foreground">or continue with</span>
          <Separator />
        </div>
        <div class="grid grid-cols-1 gap-2">
          <Button
            v-for="[driver, label] in socialEntries"
            :key="driver"
            variant="outline"
            class="w-full"
            as-child
          >
            <a :href="mountUrl(`/login/service/${driver}`)">
              Continue with {{ label }}
            </a>
          </Button>
        </div>
      </template>
    </div>

    <template v-if="!props.github_only && app?.registrationEnabled && method === 'standard'" #footer>
      Don’t have an account?
      <Link :href="mountUrl('/register')">Create one</Link>
    </template>
  </AuthLayout>
</template>
