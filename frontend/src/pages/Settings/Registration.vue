<script setup lang="ts">
import { computed } from 'vue';
import { useForm } from '@inertiajs/vue3';
import { Save } from 'lucide-vue-next';
import SettingsLayout from '@/layouts/SettingsLayout.vue';
import { Button, Card, CardContent, CardHeader, CardTitle, Input, Label, Select, Switch } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle?: string;
  settings?: Record<string, unknown>;
  roles?: Array<{ id: number; display_name: string }>;
}>();

const s = props.settings ?? {};
const roleOptions = computed(() =>
  (props.roles ?? []).map((r) => ({ value: String(r.id), label: r.display_name })),
);

const form = useForm({
  'setting-registration-enabled': Boolean(s['registration-enabled']),
  'setting-registration-confirmation': Boolean(s['registration-confirmation']),
  'setting-registration-restrict': String(s['registration-restrict'] || ''),
  'setting-registration-role': String(s['registration-role'] || (props.roles?.[0]?.id ?? '')),
});

function submit(): void {
  const payload = form.transform((d) => ({
    'setting-registration-enabled': d['setting-registration-enabled'] ? 'true' : 'false',
    'setting-registration-confirmation': d['setting-registration-confirmation'] ? 'true' : 'false',
    'setting-registration-restrict': d['setting-registration-restrict'],
    'setting-registration-role': d['setting-registration-role'],
  }));
  payload.post(mountUrl('/settings/registration'));
}
</script>

<template>
  <SettingsLayout
    active="registration"
    :title="props.pageTitle || 'Registration'"
    description="Configure self-service sign-ups, default member role, email verification, and domain rules."
  >
    <form class="flex flex-col gap-6" @submit.prevent="submit">
      <Card>
        <CardHeader><CardTitle class="text-base">Sign-up policy</CardTitle></CardHeader>
        <CardContent class="flex flex-col gap-5">
          <div class="flex items-start justify-between gap-4">
            <div>
              <div class="text-sm font-medium">Allow self-registration</div>
              <p class="mt-0.5 text-xs text-muted-foreground">
                Let new users create accounts directly from the sign-up page.
              </p>
            </div>
            <Switch v-model="form['setting-registration-enabled']" />
          </div>

          <div class="flex items-start justify-between gap-4 border-t pt-4">
            <div>
              <div class="text-sm font-medium">Require email confirmation</div>
              <p class="mt-0.5 text-xs text-muted-foreground">
                Send a verification link before newly registered users can sign in.
              </p>
            </div>
            <Switch v-model="form['setting-registration-confirmation']" />
          </div>

          <div v-if="roleOptions.length > 0" class="flex max-w-sm flex-col gap-1.5 border-t pt-4">
            <Label for="reg-role">Default role after registration</Label>
            <Select id="reg-role" v-model="form['setting-registration-role']" :options="roleOptions" />
          </div>

          <div class="flex max-w-md flex-col gap-1.5 border-t pt-4">
            <Label for="reg-domain">Restrict registration by domain (optional)</Label>
            <Input
              id="reg-domain"
              v-model="form['setting-registration-restrict']"
              placeholder="example.com, company.org"
            />
            <p class="text-xs text-muted-foreground">
              Comma-separated email domains permitted to register. Leave blank to allow any domain.
            </p>
          </div>
        </CardContent>
      </Card>

      <div class="flex justify-end">
        <Button type="submit" :loading="form.processing">
          <Save class="size-4" aria-hidden="true" />
          Save registration settings
        </Button>
      </div>
    </form>
  </SettingsLayout>
</template>
