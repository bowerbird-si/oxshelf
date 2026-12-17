<script setup lang="ts">
import { computed, ref } from 'vue';
import { Link, useForm } from '@inertiajs/vue3';
import { Check, Copy, Download, KeyRound, ShieldCheck, Smartphone } from 'lucide-vue-next';
import AuthLayout from '@/layouts/AuthLayout.vue';
import { Badge, Button, Input, Label } from '@/components/ui';
import { useToast } from '@/composables/useToast';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle?: string;
  step?: 'overview' | 'totp' | 'backup-codes';
  user_methods?: Record<string, unknown>;
  totp_url?: string;
  svg?: string;
  codes?: string[];
  download_url?: string;
}>();

const toast = useToast();
const copied = ref(false);
const qrDataUrl = computed(() =>
  props.svg ? `data:image/svg+xml;charset=utf-8,${encodeURIComponent(props.svg)}` : '',
);

const totpForm = useForm({ code: '' });
const backupForm = useForm({});

function confirmTotp(): void {
  totpForm.post(mountUrl('/mfa/totp/confirm'), {
    onFinish: () => totpForm.reset('code'),
  });
}

function confirmBackupCodes(): void {
  backupForm.post(mountUrl('/mfa/backup_codes/confirm'));
}

async function copyCodes(): Promise<void> {
  if (!props.codes?.length) return;
  try {
    await navigator.clipboard.writeText(props.codes.join('\n'));
    copied.value = true;
    toast.success('Backup codes copied to clipboard');
    setTimeout(() => {
      copied.value = false;
    }, 2000);
  } catch {
    toast.error('Clipboard access denied. Download the codes file instead.');
  }
}
</script>

<template>
  <AuthLayout
    :title="props.pageTitle || 'Set up multi-factor authentication'"
    wide
  >
    <!-- TOTP QR Setup Step -->
    <div v-if="props.step === 'totp'" class="flex flex-col gap-5">
      <p class="text-sm text-muted-foreground">
        Scan this QR code with your authenticator app (such as 1Password, Bitwarden, or Google Authenticator), then enter the 6-digit code below.
      </p>

      <div
        v-if="qrDataUrl"
        class="mx-auto flex size-48 items-center justify-center rounded-lg border bg-white p-3"
      >
        <img :src="qrDataUrl" alt="Authenticator QR code" class="size-full object-contain" />
      </div>

      <form class="flex flex-col gap-4" @submit.prevent="confirmTotp">
        <div class="flex flex-col gap-1.5">
          <Label for="totp-code">Verification code</Label>
          <Input
            id="totp-code"
            v-model="totpForm.code"
            name="code"
            type="text"
            inputmode="numeric"
            autocomplete="one-time-code"
            placeholder="123456"
            class="font-mono tracking-widest"
            required
            autofocus
            :invalid="Boolean(totpForm.errors.code)"
          />
          <p v-if="totpForm.errors.code" class="text-xs text-destructive">{{ totpForm.errors.code }}</p>
        </div>

        <div class="flex items-center justify-between gap-2">
          <Button variant="outline" type="button" as-child>
            <Link :href="mountUrl('/mfa/setup')">Back</Link>
          </Button>
          <Button type="submit" :loading="totpForm.processing">
            <ShieldCheck class="size-4" aria-hidden="true" />
            Verify &amp; enable
          </Button>
        </div>
      </form>
    </div>

    <!-- Backup Codes Step -->
    <div v-else-if="props.step === 'backup-codes'" class="flex flex-col gap-5">
      <p class="text-sm text-muted-foreground">
        Store these single-use recovery codes in a safe place. Each code can be used once if you lose access to your authenticator app.
      </p>

      <div class="grid grid-cols-2 gap-2 rounded-lg border bg-muted/40 p-4 font-mono text-sm">
        <div
          v-for="code in props.codes ?? []"
          :key="code"
          class="rounded bg-card px-2.5 py-1.5 text-center font-medium text-foreground border"
        >
          {{ code }}
        </div>
      </div>

      <div class="flex flex-wrap items-center gap-2">
        <Button variant="outline" size="sm" type="button" @click="copyCodes">
          <Check v-if="copied" class="size-3.5 text-success" aria-hidden="true" />
          <Copy v-else class="size-3.5" aria-hidden="true" />
          {{ copied ? 'Copied' : 'Copy all' }}
        </Button>
        <Button v-if="props.download_url" variant="outline" size="sm" as-child>
          <a :href="props.download_url" download="oxshelf-backup-codes.txt">
            <Download class="size-3.5" aria-hidden="true" />
            Download .txt
          </a>
        </Button>
      </div>

      <div class="flex items-center justify-between gap-2 border-t pt-4">
        <Button variant="outline" type="button" as-child>
          <Link :href="mountUrl('/mfa/setup')">Back</Link>
        </Button>
        <Button :loading="backupForm.processing" @click="confirmBackupCodes">
          I’ve saved these codes
        </Button>
      </div>
    </div>

    <!-- Overview Step -->
    <div v-else class="flex flex-col gap-4">
      <p class="text-sm text-muted-foreground">
        Choose a multi-factor authentication method to secure your account.
      </p>

      <div class="flex flex-col gap-3">
        <div class="flex items-center justify-between gap-4 rounded-lg border p-4">
          <div class="flex items-start gap-3">
            <div class="flex size-9 shrink-0 items-center justify-center rounded-md bg-primary/10 text-primary">
              <Smartphone class="size-4" aria-hidden="true" />
            </div>
            <div>
              <div class="flex items-center gap-2 text-sm font-medium">
                Authenticator App (TOTP)
                <Badge v-if="props.user_methods?.totp" variant="success" size="sm">Configured</Badge>
              </div>
              <p class="mt-0.5 text-xs text-muted-foreground">
                Time-based one-time codes from any standard authenticator app.
              </p>
            </div>
          </div>
          <Button variant="outline" size="sm" as-child>
            <Link :href="mountUrl('/mfa/totp/generate')">
              {{ props.user_methods?.totp ? 'Reconfigure' : 'Set up' }}
            </Link>
          </Button>
        </div>

        <div class="flex items-center justify-between gap-4 rounded-lg border p-4">
          <div class="flex items-start gap-3">
            <div class="flex size-9 shrink-0 items-center justify-center rounded-md bg-muted text-foreground">
              <KeyRound class="size-4" aria-hidden="true" />
            </div>
            <div>
              <div class="flex items-center gap-2 text-sm font-medium">
                Backup Codes
                <Badge v-if="props.user_methods?.backup_codes" variant="success" size="sm">Configured</Badge>
              </div>
              <p class="mt-0.5 text-xs text-muted-foreground">
                Single-use recovery codes for emergency sign-in access.
              </p>
            </div>
          </div>
          <Button variant="outline" size="sm" as-child>
            <Link :href="mountUrl('/mfa/backup_codes/generate')">
              {{ props.user_methods?.backup_codes ? 'Regenerate' : 'Generate' }}
            </Link>
          </Button>
        </div>
      </div>
    </div>

    <template #footer>
      <Link :href="mountUrl('/my-account/auth')">Back to Account Security</Link>
    </template>
  </AuthLayout>
</template>
