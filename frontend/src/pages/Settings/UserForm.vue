<script setup lang="ts">
import { computed, ref } from 'vue';
import { Link, router, useForm } from '@inertiajs/vue3';
import { ArrowLeft, KeyRound, Plus, Save, Trash2 } from 'lucide-vue-next';
import SettingsLayout from '@/layouts/SettingsLayout.vue';
import {
  Badge,
  Button,
  Card,
  CardContent,
  CardHeader,
  CardTitle,
  Checkbox,
  Input,
  Label,
} from '@/components/ui';
import { useAuth } from '@/composables/useAuth';
import { mountUrl } from '@/lib/utils';

interface RoleOption {
  id: number;
  display_name: string;
}

interface UserModel {
  id: number;
  name: string;
  email: string;
  external_auth_id?: string;
  roles?: Array<{ id: number }>;
  api_tokens?: Array<{ id: number; name: string; token_id: string }>;
}

const props = defineProps<{
  pageTitle?: string;
  action?: 'create' | 'edit' | 'delete';
  user?: UserModel;
  roles?: RoleOption[];
  auth_method?: string;
  can_manage_api_tokens?: boolean;
}>();
const { app } = useAuth();

const isEdit = computed(() => props.action === 'edit' && Boolean(props.user));
const selectedRoles = ref<number[]>((props.user?.roles ?? []).map((r) => r.id));
const deleting = ref(false);

const form = useForm({
  name: props.user?.name ?? '',
  email: props.user?.email ?? '',
  external_auth_id: props.user?.external_auth_id ?? '',
  password: '',
  password_confirmation: '',
  send_invite: false,
});

function toggleRole(id: number, checked: boolean | 'indeterminate'): void {
  if (checked === true) {
    if (!selectedRoles.value.includes(id)) selectedRoles.value = [...selectedRoles.value, id];
  } else {
    selectedRoles.value = selectedRoles.value.filter((x) => x !== id);
  }
}

function submit(): void {
  const payload = form.transform((d) => {
    const out: Record<string, unknown> = {
      name: d.name,
      email: d.email,
      external_auth_id: d.external_auth_id,
    };
    if (d.password) {
      out.password = d.password;
      out.password_confirmation = d.password_confirmation;
    }
    if (!isEdit.value && d.send_invite) out.send_invite = 'true';
    selectedRoles.value.forEach((rid, idx) => {
      out[`roles[${idx}]`] = String(rid);
    });
    return out;
  });

  if (isEdit.value && props.user) {
    payload.put(mountUrl(`/settings/users/${props.user.id}`), {
      onFinish: () => form.reset('password', 'password_confirmation'),
    });
  } else {
    payload.post(mountUrl('/settings/users/create'), {
      onFinish: () => form.reset('password', 'password_confirmation'),
    });
  }
}

function confirmDelete(): void {
  if (!props.user) return;
  deleting.value = true;
  router.delete(mountUrl(`/settings/users/${props.user.id}`), {
    onFinish: () => {
      deleting.value = false;
    },
  });
}
</script>

<template>
  <SettingsLayout
    active="users"
    :title="props.pageTitle || (isEdit ? 'Edit User' : 'Create User')"
    description="Configure user profile, credentials, and assigned roles."
  >
    <div class="flex flex-col gap-5">
      <div>
        <Button variant="ghost" size="sm" as-child>
          <Link :href="mountUrl('/settings/users')">
            <ArrowLeft class="size-3.5" aria-hidden="true" />
            All users
          </Link>
        </Button>
      </div>

      <!-- Delete confirm -->
      <Card v-if="props.action === 'delete' && props.user" class="border-destructive/35">
        <CardHeader><CardTitle class="text-base">Delete user “{{ props.user.name }}”?</CardTitle></CardHeader>
        <CardContent class="flex flex-col gap-4">
          <p class="text-sm text-muted-foreground">
            Permanently remove {{ props.user.name }} ({{ props.user.email }}) from this workspace?
          </p>
          <div class="flex justify-end gap-2">
            <Button variant="outline" as-child>
              <Link :href="mountUrl(`/settings/users/${props.user.id}`)">Cancel</Link>
            </Button>
            <Button variant="destructive" :loading="deleting" @click="confirmDelete">
              <Trash2 class="size-4" aria-hidden="true" />
              Delete user
            </Button>
          </div>
        </CardContent>
      </Card>

      <!-- Create / Edit -->
      <form v-else class="flex flex-col gap-6" @submit.prevent="submit">
        <Card>
          <CardHeader><CardTitle class="text-base">User details</CardTitle></CardHeader>
          <CardContent class="flex flex-col gap-4">
            <div class="grid grid-cols-1 gap-4 sm:grid-cols-2">
              <div class="flex flex-col gap-1.5">
                <Label for="u-name">Name</Label>
                <Input id="u-name" v-model="form.name" required autofocus :invalid="Boolean(form.errors.name)" />
                <p v-if="form.errors.name" class="text-xs text-destructive">{{ form.errors.name }}</p>
              </div>
              <div class="flex flex-col gap-1.5">
                <Label for="u-email">Email</Label>
                <Input id="u-email" v-model="form.email" type="email" required :invalid="Boolean(form.errors.email)" />
                <p v-if="form.errors.email" class="text-xs text-destructive">{{ form.errors.email }}</p>
              </div>
            </div>

            <div v-if="props.auth_method !== 'system'" class="grid grid-cols-1 gap-4 border-t pt-4 sm:grid-cols-2">
              <div class="flex flex-col gap-1.5">
                <Label for="u-pw">{{ isEdit ? 'New password (leave blank to keep)' : 'Password' }}</Label>
                <Input
                  id="u-pw"
                  v-model="form.password"
                  type="password"
                  autocomplete="new-password"
                  :required="!isEdit && !form.send_invite"
                  :invalid="Boolean(form.errors.password)"
                />
                <p v-if="form.errors.password" class="text-xs text-destructive">{{ form.errors.password }}</p>
              </div>
              <div class="flex flex-col gap-1.5">
                <Label for="u-pw2">Confirm password</Label>
                <Input id="u-pw2" v-model="form.password_confirmation" type="password" autocomplete="new-password" />
              </div>
            </div>

            <label
              v-if="!isEdit && props.auth_method === 'standard' && !app?.githubOnly"
              class="inline-flex items-center gap-2 text-sm"
            >
              <Checkbox v-model="form.send_invite" />
              Send an email invitation link instead of setting a password now
            </label>
          </CardContent>
        </Card>

        <Card v-if="props.roles?.length">
          <CardHeader><CardTitle class="text-base">Assigned roles</CardTitle></CardHeader>
          <CardContent class="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
            <label
              v-for="role in props.roles"
              :key="role.id"
              class="flex cursor-pointer items-center gap-2.5 rounded-md border px-3 py-2 text-sm hover:bg-muted/40"
            >
              <Checkbox
                :model-value="selectedRoles.includes(role.id)"
                @update:model-value="(val) => toggleRole(role.id, val)"
              />
              <span>{{ role.display_name }}</span>
            </label>
          </CardContent>
        </Card>

        <Card v-if="isEdit && props.can_manage_api_tokens && props.user" id="api_tokens">
          <CardHeader class="flex flex-row items-center justify-between">
            <CardTitle class="flex items-center gap-2 text-base">
              <KeyRound class="size-4 text-muted-foreground" aria-hidden="true" />
              API tokens
            </CardTitle>
            <Button variant="outline" size="xs" as-child>
              <Link :href="mountUrl(`/api-tokens/${props.user.id}/create?context=settings`)">
                <Plus class="size-3.5" aria-hidden="true" />
                Create token
              </Link>
            </Button>
          </CardHeader>
          <CardContent class="flex flex-col gap-2">
            <div
              v-for="tok in props.user.api_tokens ?? []"
              :key="tok.id"
              class="flex items-center justify-between rounded-md border px-3 py-2 text-xs"
            >
              <div>
                <span class="font-medium text-foreground">{{ tok.name }}</span>
                <Badge variant="outline" size="sm" class="ml-2 font-mono">{{ tok.token_id }}</Badge>
              </div>
              <Button variant="ghost" size="xs" as-child>
                <Link :href="mountUrl(`/api-tokens/${props.user.id}/${tok.id}?context=settings`)">Edit</Link>
              </Button>
            </div>
            <p v-if="!(props.user.api_tokens?.length)" class="text-xs text-muted-foreground">No API tokens.</p>
          </CardContent>
        </Card>

        <div class="flex items-center justify-between">
          <Button
            v-if="isEdit && props.user"
            variant="ghost"
            size="sm"
            class="text-destructive hover:text-destructive"
            as-child
          >
            <Link :href="mountUrl(`/settings/users/${props.user.id}/delete`)">
              <Trash2 class="size-3.5" aria-hidden="true" />
              Delete user
            </Link>
          </Button>
          <div v-else />
          <Button type="submit" :loading="form.processing">
            <Save class="size-4" aria-hidden="true" />
            {{ isEdit ? 'Save user' : 'Create user' }}
          </Button>
        </div>
      </form>
    </div>
  </SettingsLayout>
</template>
